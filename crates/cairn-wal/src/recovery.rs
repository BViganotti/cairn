//! Redo/undo recovery.
//!
//! Recovery reads the WAL from the last checkpoint, replays committed logical
//! page operations (idempotently), undoes loser transactions in reverse order,
//! then rebuilds the catalog page and flushes the buffer pool. Indexes are
//! derived structures and are rebuilt by the engine after recovery.

use crate::record::Record;
use crate::wal::Wal;
use cairn_pager::buffer::BufferPool;
use cairn_pager::catalog::Catalog;
use cairn_pager::error::{Error, Result};
use cairn_pager::fsm::FreeSpaceMap;
use cairn_pager::heap;
use cairn_pager::tuple::{tuple_row_id, tuple_xmin, Tuple};
use std::collections::{BTreeSet, HashSet};
use std::time::Instant;

#[derive(Debug, Clone, Default)]
pub struct RecoveryReport {
    pub recovered: bool,
    pub records: usize,
    pub redone_inserts: usize,
    pub redone_marks: usize,
    pub undone_inserts: usize,
    pub undone_marks: usize,
    pub committed_txns: usize,
    pub losers: usize,
    pub start_lsn: u64,
    pub checkpoint_lsn: Option<u64>,
    pub duration_ms: u128,
    pub catalog_tables: usize,
    pub max_txn: u64,
}

impl RecoveryReport {
    pub fn summary(&self) -> String {
        if !self.recovered {
            return "clean start: no WAL replay needed".to_string();
        }
        format!(
            "replayed {} records from LSN {}: {} inserts, {} deletes, {} loser txns undone ({} inserts, {} deletes) in {} ms",
            self.records,
            self.start_lsn,
            self.redone_inserts,
            self.redone_marks,
            self.losers,
            self.undone_inserts,
            self.undone_marks,
            self.duration_ms
        )
    }
}

/// Recover the page file in place. Returns the reconstructed catalog and a
/// report suitable for the Studio's recovery panel.
pub fn recover(bp: &mut BufferPool, wal: &Wal) -> Result<(Catalog, RecoveryReport)> {
    let started = Instant::now();
    let entries = wal.read_all()?;
    if entries.is_empty() {
        let mut catalog = Catalog::load(bp)?;
        for t in &mut catalog.tables {
            heap::refresh_metadata(bp, t)?;
        }
        let mut report = RecoveryReport::default();
        report.catalog_tables = catalog.tables.len();
        let max_txn = wal
            .read_all()?
            .iter()
            .filter_map(|e| e.record.txn())
            .max()
            .unwrap_or(0);
        report.max_txn = max_txn;
        report.duration_ms = started.elapsed().as_millis();
        return Ok((catalog, report));
    }

    // Base state at the last checkpoint (or the beginning of the WAL).
    let mut checkpoint_idx: Option<usize> = None;
    for (i, e) in entries.iter().enumerate() {
        if matches!(e.record, Record::Checkpoint { .. }) {
            checkpoint_idx = Some(i);
        }
    }
    let (mut catalog, start_idx, start_lsn, checkpoint_lsn) = match checkpoint_idx {
        Some(i) => {
            let (image, active) = match &entries[i].record {
                Record::Checkpoint { catalog, active } => (catalog, active),
                _ => unreachable!(),
            };
            if !active.is_empty() {
                return Err(Error::corrupt(
                    "checkpoint contains active transactions; cannot recover safely",
                ));
            }
            (
                Catalog::decode(image)?,
                i + 1,
                entries[i].lsn,
                Some(entries[i].lsn),
            )
        }
        None => (Catalog::default(), 0, entries[0].lsn, None),
    };

    // Pass 1: classify transactions.
    let mut seen: BTreeSet<u64> = BTreeSet::new();
    let mut committed: HashSet<u64> = HashSet::new();
    let mut aborted: HashSet<u64> = HashSet::new();
    for e in &entries[start_idx..] {
        match &e.record {
            Record::Begin { txn }
            | Record::Insert { txn, .. }
            | Record::Mark { txn, .. }
            | Record::Catalog { txn, .. } => {
                seen.insert(*txn);
                aborted.remove(txn);
            }
            Record::Commit { txn } => {
                seen.insert(*txn);
                committed.insert(*txn);
                aborted.remove(txn);
            }
            Record::Abort { txn } => {
                seen.insert(*txn);
                aborted.insert(*txn);
                committed.remove(txn);
            }
            Record::Checkpoint { .. } => {}
        }
    }
    let losers: HashSet<u64> = seen
        .iter()
        .copied()
        .filter(|t| !committed.contains(t) && !aborted.contains(t))
        .collect();

    let mut fsm = FreeSpaceMap::rebuild(bp, &catalog)?;
    let mut existing: HashSet<(u64, u64, u64)> = HashSet::new();
    for t in &catalog.tables {
        for (_, bytes) in heap::scan_tuples(bp, t)? {
            existing.insert((t.id, tuple_row_id(&bytes)?, tuple_xmin(&bytes)?));
        }
    }

    let max_txn = seen.iter().copied().max().unwrap_or(0);
    let mut report = RecoveryReport {
        recovered: true,
        records: entries.len() - start_idx,
        committed_txns: committed.len(),
        losers: losers.len(),
        start_lsn,
        checkpoint_lsn,
        max_txn,
        ..Default::default()
    };

    // Pass 2: redo committed operations in order.
    for e in &entries[start_idx..] {
        match &e.record {
            Record::Catalog { txn, image } if committed.contains(txn) => {
                let new_catalog = Catalog::decode(image)?;
                // Scan any tables that did not exist in the previous image.
                for t in &new_catalog.tables {
                    if catalog.table_by_id(t.id).is_none() {
                        for (_, bytes) in heap::scan_tuples(bp, t)? {
                            existing.insert((t.id, tuple_row_id(&bytes)?, tuple_xmin(&bytes)?));
                        }
                    }
                }
                catalog = new_catalog;
                fsm = FreeSpaceMap::rebuild(bp, &catalog)?;
            }
            Record::Insert { txn, table, tuple } if committed.contains(txn) => {
                let t = Tuple::decode(tuple)?;
                let key = (*table, t.row_id, t.xmin);
                if existing.contains(&key) {
                    continue;
                }
                let mut meta = match catalog.table_by_id(*table) {
                    Some(m) => m.clone(),
                    None => continue,
                };
                heap::insert_tuple(bp, &mut meta, tuple, &mut fsm)?;
                if let Some(slot) = catalog.table_by_id_mut(*table) {
                    slot.root = meta.root;
                    slot.last_page = meta.last_page;
                    slot.observe_row_id(t.row_id);
                }
                existing.insert(key);
                report.redone_inserts += 1;
            }
            Record::Mark {
                txn,
                table,
                row_id,
                xmin,
                xmax,
            } if committed.contains(txn) => {
                if catalog.table_by_id(*table).is_none() {
                    continue;
                }
                let meta = catalog.table_by_id(*table).expect("checked");
                if heap::mark_xmax(bp, meta, *row_id, *xmin, *xmax)? {
                    report.redone_marks += 1;
                }
            }
            _ => {}
        }
    }

    // Pass 3: undo losers in reverse order.
    for e in entries[start_idx..].iter().rev() {
        match &e.record {
            Record::Insert { txn, table, tuple } if losers.contains(txn) => {
                let t = Tuple::decode(tuple)?;
                if let Some(meta) = catalog.table_by_id(*table) {
                    if heap::remove_version(bp, meta, t.row_id, t.xmin)? {
                        report.undone_inserts += 1;
                    }
                }
            }
            Record::Mark {
                txn,
                table,
                row_id,
                xmin,
                ..
            } if losers.contains(txn) => {
                if let Some(meta) = catalog.table_by_id(*table) {
                    if heap::mark_xmax(bp, meta, *row_id, *xmin, 0)? {
                        report.undone_marks += 1;
                    }
                }
            }
            _ => {}
        }
    }

    // Recompute row-id high-water marks and page links.
    for t in &mut catalog.tables {
        heap::refresh_metadata(bp, t)?;
    }
    let lsn = wal.stats().last_lsn;
    Catalog::store(bp, &catalog, lsn)?;
    bp.flush_all()?;
    report.catalog_tables = catalog.tables.len();
    report.duration_ms = started.elapsed().as_millis();
    Ok((catalog, report))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::Record;
    use crate::wal::Wal;
    use cairn_pager::catalog::Catalog;
    use cairn_pager::page::{Page, PAGE_HEAP};
    use cairn_pager::types::{Column, DataType, Row, Schema, Value};

    fn temp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!(
            "cairn-recovery-{}-{}-{}",
            name,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn schema() -> Schema {
        Schema::new(vec![Column::new("id", DataType::Int, false)]).unwrap()
    }

    fn setup(dir: &std::path::Path) -> (BufferPool, Wal, Catalog) {
        let mut bp = BufferPool::open(dir.join("db"), 64).unwrap();
        let mut wal = Wal::open(dir.join("wal")).unwrap();
        let root = bp.allocate(PAGE_HEAP).unwrap();
        let mut cat = Catalog::default();
        cat.create_table("t", schema(), root).unwrap();
        Catalog::store(&mut bp, &cat, 0).unwrap();
        wal.append(&Record::Begin { txn: 1 }).unwrap();
        wal.append(&Record::Catalog {
            txn: 1,
            image: cat.encode().unwrap(),
        })
        .unwrap();
        wal.commit(1).unwrap();
        (bp, wal, cat)
    }

    #[test]
    fn redoes_committed_and_undoes_losers() {
        let dir = temp("basic");
        let (mut bp, mut wal, cat) = setup(&dir);
        let mut table = cat.tables[0].clone();
        let mut fsm = FreeSpaceMap::new();
        let committed_tuple = {
            let row = Row::new(vec![Value::Int(1)]).encode(&table.schema).unwrap();
            Tuple::new(1, 10, row).encode().unwrap()
        };
        let loser_tuple = {
            let row = Row::new(vec![Value::Int(2)]).encode(&table.schema).unwrap();
            Tuple::new(2, 11, row).encode().unwrap()
        };
        wal.append(&Record::Begin { txn: 10 }).unwrap();
        wal.append(&Record::Insert {
            txn: 10,
            table: cat.tables[0].id,
            tuple: committed_tuple.clone(),
        })
        .unwrap();
        wal.commit(10).unwrap();
        wal.append(&Record::Begin { txn: 11 }).unwrap();
        wal.append(&Record::Insert {
            txn: 11,
            table: cat.tables[0].id,
            tuple: loser_tuple.clone(),
        })
        .unwrap();
        // Loser insert reached a data page (steal), but never committed.
        heap::insert_tuple(&mut bp, &mut table, &loser_tuple, &mut fsm).unwrap();
        bp.flush_all().unwrap();
        // The committed insert never reached the heap at all.
        let (catalog, report) = recover(&mut bp, &wal).unwrap();
        assert_eq!(report.redone_inserts, 1);
        assert_eq!(report.losers, 1);
        let t = catalog.table_by_name("t").unwrap();
        let tuples = heap::scan_tuples(&mut bp, t).unwrap();
        assert_eq!(tuples.len(), 1);
        assert_eq!(tuple_row_id(&tuples[0].1).unwrap(), 1);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn undo_restores_deleted_mark() {
        let dir = temp("undo-mark");
        let (mut bp, mut wal, cat) = setup(&dir);
        let mut table = cat.tables[0].clone();
        let mut fsm = FreeSpaceMap::new();
        let row = Row::new(vec![Value::Int(7)]).encode(&table.schema).unwrap();
        let tuple = Tuple::new(1, 20, row).encode().unwrap();
        let pos = heap::insert_tuple(&mut bp, &mut table, &tuple, &mut fsm).unwrap();
        let _ = pos;
        wal.append(&Record::Begin { txn: 20 }).unwrap();
        wal.append(&Record::Mark {
            txn: 20,
            table: table.id,
            row_id: 1,
            xmin: 20,
            xmax: 21,
        })
        .unwrap();
        heap::mark_xmax(&mut bp, &table, 1, 20, 21).unwrap();
        bp.flush_all().unwrap();
        let (catalog, report) = recover(&mut bp, &wal).unwrap();
        assert_eq!(report.undone_marks, 1);
        let t = catalog.table_by_name("t").unwrap();
        let tuples = heap::scan_tuples(&mut bp, t).unwrap();
        let decoded = Tuple::decode(&tuples[0].1).unwrap();
        assert_eq!(decoded.xmax, 0);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn catalog_from_wal_replaces_uncommitted_page_image() {
        let dir = temp("catalog");
        let (mut bp, mut wal, mut cat) = setup(&dir);
        let root = bp.allocate(PAGE_HEAP).unwrap();
        cat.create_table("lost", schema(), root).unwrap();
        let good = cat.encode().unwrap();
        cat.drop_table("lost").unwrap();
        let bad = cat.encode().unwrap();
        // A committed catalog image including "lost", then an uncommitted image
        // without it that reached the catalog page.
        wal.append(&Record::Begin { txn: 30 }).unwrap();
        wal.append(&Record::Catalog {
            txn: 30,
            image: good.clone(),
        })
        .unwrap();
        wal.commit(30).unwrap();
        Catalog::store(&mut bp, &Catalog::decode(&bad).unwrap(), 0).unwrap();
        bp.flush_all().unwrap();
        let (catalog, _) = recover(&mut bp, &wal).unwrap();
        assert!(catalog.table_by_name("lost").is_some());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn empty_wal_loads_catalog_page() {
        let dir = temp("empty");
        let mut bp = BufferPool::open(dir.join("db"), 64).unwrap();
        let root = bp.allocate(PAGE_HEAP).unwrap();
        let mut cat = Catalog::default();
        cat.create_table("t", schema(), root).unwrap();
        Catalog::store(&mut bp, &cat, 0).unwrap();
        bp.flush_all().unwrap();
        let wal = Wal::open(dir.join("wal")).unwrap();
        let (catalog, report) = recover(&mut bp, &wal).unwrap();
        assert!(!report.recovered);
        assert!(catalog.table_by_name("t").is_some());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn malformed_catalog_record_fails_cleanly() {
        let dir = temp("badcat");
        let (mut bp, mut wal, _cat) = setup(&dir);
        wal.append(&Record::Begin { txn: 1 }).unwrap();
        wal.append(&Record::Catalog {
            txn: 1,
            image: b"garbage".to_vec(),
        })
        .unwrap();
        wal.commit(1).unwrap();
        let err = recover(&mut bp, &wal);
        assert!(err.is_err());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn stray_page_import_compiles() {
        let _ = Page::new(1, PAGE_HEAP);
    }
}
