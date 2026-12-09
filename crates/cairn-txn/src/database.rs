//! Database coordination: catalog, heap, WAL, MVCC transactions, checkpoint,
//! and vacuum.

use crate::mvcc::{Isolation, TxnManager, TxnStatus};
use crate::snapshot::Snapshot;
use crate::vacuum::{vacuum_table, VacuumStats};
use cairn_pager::buffer::{BufferPool, BufferStats, PageSummary};
use cairn_pager::catalog::{Catalog, IndexMeta, TableMeta};
use cairn_pager::error::{Error, Result};
use cairn_pager::fsm::FreeSpaceMap;
use cairn_pager::heap::{self, HeapPos};
use cairn_pager::page::PAGE_HEAP;
use cairn_pager::tuple::{Tuple, TUPLE_HEADER};
use cairn_pager::types::{Row, Schema};
use cairn_wal::record::Record;
use cairn_wal::wal::{Wal, WalEntry, WalStats};
use cairn_wal::{recover, RecoveryReport};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone)]
pub struct DbConfig {
    pub dir: PathBuf,
    pub buffer_pages: usize,
    pub wal_sync: bool,
}

impl Default for DbConfig {
    fn default() -> Self {
        DbConfig {
            dir: PathBuf::from("cairn-data"),
            buffer_pages: 1024,
            wal_sync: true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct StoredRow {
    pub row_id: u64,
    pub row: Row,
}

#[derive(Debug, Clone)]
enum UndoOp {
    RemoveInsert { table: u64, row_id: u64, xmin: u64 },
    ResetMark { table: u64, row_id: u64, xmin: u64 },
}

#[derive(Debug, Clone)]
pub struct Transaction {
    pub id: u64,
    pub snapshot: Snapshot,
    pub isolation: Isolation,
    pub statements: u64,
    writes: Vec<(u64, u64)>,
    undo: Vec<UndoOp>,
}

#[derive(Debug, Clone, Default)]
pub struct DbCounters {
    pub inserts: u64,
    pub updates: u64,
    pub deletes: u64,
    pub scans: u64,
    pub commits: u64,
    pub aborts: u64,
    pub conflicts: u64,
    pub checkpoints: u64,
}

#[derive(Debug, Clone)]
pub struct DbStats {
    pub boot_id: u64,
    pub path: PathBuf,
    pub counters: DbCounters,
    pub buffer: BufferStats,
    pub wal: WalStats,
    pub page_count: u64,
    pub active_txns: usize,
    pub tables: usize,
    pub indexes: usize,
    pub recovery: RecoveryReport,
}

pub struct Database {
    dir: PathBuf,
    bp: BufferPool,
    wal: Wal,
    catalog: Catalog,
    manager: TxnManager,
    txns: HashMap<u64, Transaction>,
    write_locks: HashMap<(u64, u64), u64>,
    fsm: FreeSpaceMap,
    row_index: HashMap<(u64, u64), Vec<HeapPos>>,
    recovery: RecoveryReport,
    boot_id: u64,
    counters: DbCounters,
    wal_sync: bool,
}

impl Database {
    pub fn open(config: DbConfig) -> Result<Self> {
        std::fs::create_dir_all(&config.dir)?;
        let mut bp = BufferPool::open(config.dir.join("cairn.db"), config.buffer_pages)?;
        let wal = Wal::open(config.dir.join("cairn.wal"))?;
        let (catalog, recovery) = recover(&mut bp, &wal)?;
        let mut row_index = HashMap::new();
        let observed = build_row_index(&mut bp, &catalog, &mut row_index)?;
        let floor = recovery.max_txn.max(observed);
        let manager = TxnManager::new(floor + 1, floor);
        let fsm = FreeSpaceMap::rebuild(&mut bp, &catalog)?;
        let boot_id = boot_id();
        Ok(Database {
            dir: config.dir,
            bp,
            wal,
            catalog,
            manager,
            txns: HashMap::new(),
            write_locks: HashMap::new(),
            fsm,
            row_index,
            recovery,
            boot_id,
            counters: DbCounters::default(),
            wal_sync: config.wal_sync,
        })
    }

    pub fn path(&self) -> &Path {
        &self.dir
    }

    pub fn boot_id(&self) -> u64 {
        self.boot_id
    }

    pub fn recovery(&self) -> &RecoveryReport {
        &self.recovery
    }

    pub fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    pub fn manager(&self) -> &TxnManager {
        &self.manager
    }

    pub fn set_wal_sync(&mut self, sync: bool) {
        self.wal_sync = sync;
    }

    pub fn begin(&mut self, isolation: Isolation) -> u64 {
        let (id, snapshot, isolation) = self.manager.begin(isolation);
        let txn = Transaction {
            id,
            snapshot,
            isolation,
            statements: 0,
            writes: Vec::new(),
            undo: Vec::new(),
        };
        self.txns.insert(id, txn);
        id
    }

    pub fn read_snapshot(&self) -> Snapshot {
        self.manager.read_snapshot()
    }

    pub fn buffer_mut(&mut self) -> &mut BufferPool {
        &mut self.bp
    }

    pub fn rebuild_row_index(&mut self) -> Result<()> {
        let mut idx = HashMap::new();
        build_row_index(&mut self.bp, &self.catalog, &mut idx)?;
        self.row_index = idx;
        Ok(())
    }

    /// Flush dirty pages without checkpointing. Test hook for crash matrices.
    pub fn flush_pages_for_test(&mut self) -> Result<()> {
        self.bp.flush_all()
    }

    pub fn get_row_with_snapshot(
        &mut self,
        snap: &Snapshot,
        table_id: u64,
        row_id: u64,
    ) -> Result<Option<StoredRow>> {
        let table = self
            .catalog
            .table_by_id(table_id)
            .cloned()
            .ok_or_else(|| Error::not_found(format!("table {table_id}")))?;
        match self.visible_tuple(&table, row_id, snap)? {
            Some((_, t)) => Ok(Some(StoredRow {
                row_id,
                row: Row::decode(&t.payload, &table.schema)?,
            })),
            None => Ok(None),
        }
    }

    pub fn snapshot_of(&self, txn: u64) -> Result<Snapshot> {
        self.txns
            .get(&txn)
            .map(|t| t.snapshot.clone())
            .ok_or_else(|| Error::not_found(format!("transaction {txn}")))
    }

    pub fn transaction(&self, txn: u64) -> Option<&Transaction> {
        self.txns.get(&txn)
    }

    pub fn active_txns(&self) -> Vec<u64> {
        self.manager.active_ids()
    }

    pub fn touch_statement(&mut self, txn: u64) {
        if let Some(t) = self.txns.get_mut(&txn) {
            t.statements += 1;
        }
    }

    fn lock_row(&mut self, txn: u64, table: u64, row_id: u64) -> Result<()> {
        match self.write_locks.get(&(table, row_id)) {
            Some(owner) if *owner != txn => Err(Error::invalid(format!(
                "serialization conflict: row {row_id} in table {table} is locked by transaction {owner}"
            ))),
            Some(_) => Ok(()),
            None => {
                self.write_locks.insert((table, row_id), txn);
                Ok(())
            }
        }
    }

    fn release_locks(&mut self, txn: u64) {
        self.write_locks.retain(|_, owner| *owner != txn);
    }

    pub fn commit(&mut self, txn: u64) -> Result<()> {
        let (snapshot, writes) = {
            let t = self
                .txns
                .get(&txn)
                .ok_or_else(|| Error::not_found(format!("transaction {txn}")))?;
            (t.snapshot.clone(), t.writes.clone())
        };
        if self.has_conflict(txn, &snapshot, &writes)? {
            self.counters.conflicts += 1;
            let _ = self.rollback(txn);
            return Err(Error::invalid(format!(
                "serialization conflict: transaction {txn} wrote a row changed after its snapshot"
            )));
        }
        self.wal.append(&Record::Commit { txn })?;
        if self.wal_sync {
            self.wal.sync()?;
        }
        self.manager.commit(txn);
        self.txns.remove(&txn);
        self.release_locks(txn);
        self.counters.commits += 1;
        Ok(())
    }

    fn has_conflict(
        &mut self,
        txn: u64,
        snapshot: &Snapshot,
        writes: &[(u64, u64)],
    ) -> Result<bool> {
        for (table_id, row_id) in writes {
            if self.catalog.table_by_id(*table_id).is_none() {
                continue;
            }
            let positions = self
                .row_index
                .get(&(*table_id, *row_id))
                .cloned()
                .unwrap_or_default();
            for pos in positions {
                let bytes = match heap::read_tuple_at(&mut self.bp, pos)? {
                    Some(b) => b,
                    None => continue,
                };
                let t = Tuple::decode(&bytes)?;
                if t.row_id != *row_id {
                    continue;
                }
                if t.xmin != txn
                    && self.manager.status(t.xmin) == TxnStatus::Committed
                    && !self.manager.insert_visible(snapshot, t.xmin)
                {
                    return Ok(true);
                }
                if t.xmax != 0
                    && t.xmax != txn
                    && self.manager.status(t.xmax) == TxnStatus::Committed
                    && !self.manager.delete_visible(snapshot, t.xmax)
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Roll back, making the undo durable before appending the abort record.
    /// If a crash happens before the abort record is durable, recovery will
    /// undo the transaction again (idempotently).
    pub fn rollback(&mut self, txn: u64) -> Result<()> {
        let undo = {
            let t = self
                .txns
                .get(&txn)
                .ok_or_else(|| Error::not_found(format!("transaction {txn}")))?;
            t.undo.clone()
        };
        for op in undo.iter().rev() {
            match op {
                UndoOp::RemoveInsert {
                    table,
                    row_id,
                    xmin,
                } => {
                    if let Some(meta) = self.catalog.table_by_id(*table) {
                        heap::remove_version(&mut self.bp, meta, *row_id, *xmin)?;
                    }
                }
                UndoOp::ResetMark {
                    table,
                    row_id,
                    xmin,
                } => {
                    if let Some(meta) = self.catalog.table_by_id(*table) {
                        heap::mark_xmax(&mut self.bp, meta, *row_id, *xmin, 0)?;
                    }
                }
            }
        }
        self.bp.flush_all()?;
        self.wal.append(&Record::Abort { txn })?;
        self.wal.sync()?;
        self.manager.abort(txn);
        self.txns.remove(&txn);
        self.release_locks(txn);
        self.rebuild_row_index()?;
        self.counters.aborts += 1;
        Ok(())
    }

    fn append(&mut self, rec: &Record) -> Result<u64> {
        self.wal.append(rec)
    }

    pub fn insert_row(&mut self, txn: u64, table_id: u64, row: &Row) -> Result<u64> {
        let table = self
            .catalog
            .table_by_id(table_id)
            .cloned()
            .ok_or_else(|| Error::not_found(format!("table {table_id}")))?;
        let payload = row.encode(&table.schema)?;
        let row_id = table.next_row_id;
        if row_id == 0 || row_id == u64::MAX {
            return Err(Error::limit("row id space exhausted"));
        }
        let tuple = Tuple::new(row_id, txn, payload).encode()?;
        let lsn = self.append(&Record::Insert {
            txn,
            table: table_id,
            tuple: tuple.clone(),
        })?;
        let mut meta = table.clone();
        let pos = match heap::insert_tuple(&mut self.bp, &mut meta, &tuple, &mut self.fsm) {
            Ok(p) => p,
            Err(e) => {
                let _ = self.rollback(txn);
                return Err(e);
            }
        };
        self.bp.modify(pos.page, |p| {
            p.set_lsn(lsn);
            Ok(())
        })?;
        self.row_index
            .entry((table_id, row_id))
            .or_default()
            .push(pos);
        if let Some(slot) = self.catalog.table_by_id_mut(table_id) {
            slot.root = meta.root;
            slot.last_page = meta.last_page;
            slot.next_row_id = row_id + 1;
        }
        if let Some(t) = self.txns.get_mut(&txn) {
            t.undo.push(UndoOp::RemoveInsert {
                table: table_id,
                row_id,
                xmin: txn,
            });
        }
        self.counters.inserts += 1;
        Ok(row_id)
    }

    fn visible_tuple(
        &mut self,
        table: &TableMeta,
        row_id: u64,
        snap: &Snapshot,
    ) -> Result<Option<(HeapPos, Tuple)>> {
        let mut best: Option<(HeapPos, Tuple)> = None;
        let positions = self
            .row_index
            .get(&(table.id, row_id))
            .cloned()
            .unwrap_or_default();
        for pos in positions {
            let bytes = match heap::read_tuple_at(&mut self.bp, pos)? {
                Some(b) => b,
                None => continue,
            };
            let t = Tuple::decode(&bytes)?;
            if t.row_id != row_id {
                continue;
            }
            if !self.manager.visibility(snap, t.xmin, t.xmax) {
                continue;
            }
            if best.as_ref().map(|(_, b)| t.xmin > b.xmin).unwrap_or(true) {
                best = Some((pos, t));
            }
        }
        Ok(best)
    }

    pub fn get_row(&mut self, txn: u64, table_id: u64, row_id: u64) -> Result<Option<StoredRow>> {
        let snap = self.snapshot_of(txn)?;
        let table = self
            .catalog
            .table_by_id(table_id)
            .cloned()
            .ok_or_else(|| Error::not_found(format!("table {table_id}")))?;
        match self.visible_tuple(&table, row_id, &snap)? {
            Some((_, t)) => Ok(Some(StoredRow {
                row_id,
                row: Row::decode(&t.payload, &table.schema)?,
            })),
            None => Ok(None),
        }
    }

    /// Update the visible version of a logical row. Returns false if no version
    /// is visible.
    pub fn update_row(&mut self, txn: u64, table_id: u64, row_id: u64, row: &Row) -> Result<bool> {
        let snap = self.snapshot_of(txn)?;
        self.lock_row(txn, table_id, row_id)?;
        let table = self
            .catalog
            .table_by_id(table_id)
            .cloned()
            .ok_or_else(|| Error::not_found(format!("table {table_id}")))?;
        let Some((best_pos, old)) = self.visible_tuple(&table, row_id, &snap)? else {
            return Ok(false);
        };
        if old.xmax != 0 && old.xmax != txn {
            return Err(Error::invalid(format!(
                "serialization conflict: row {row_id} was written by another transaction"
            )));
        }
        let payload = row.encode(&table.schema)?;
        let new_tuple = Tuple::new(row_id, txn, payload).encode()?;
        let insert_lsn = self.append(&Record::Insert {
            txn,
            table: table_id,
            tuple: new_tuple.clone(),
        })?;
        let mut meta = table.clone();
        let pos = match heap::insert_tuple(&mut self.bp, &mut meta, &new_tuple, &mut self.fsm) {
            Ok(p) => p,
            Err(e) => {
                let _ = self.rollback(txn);
                return Err(e);
            }
        };
        self.bp.modify(pos.page, |p| {
            p.set_lsn(insert_lsn);
            Ok(())
        })?;
        self.row_index
            .entry((table_id, row_id))
            .or_default()
            .push(pos);
        let mark_lsn = self.append(&Record::Mark {
            txn,
            table: table_id,
            row_id,
            xmin: old.xmin,
            xmax: txn,
        })?;
        heap::mark_xmax_at(&mut self.bp, best_pos, txn)?;
        if let Some(slot) = self.catalog.table_by_id_mut(table_id) {
            slot.root = meta.root;
            slot.last_page = meta.last_page;
        }
        let _ = mark_lsn;
        if let Some(t) = self.txns.get_mut(&txn) {
            t.undo.push(UndoOp::RemoveInsert {
                table: table_id,
                row_id,
                xmin: txn,
            });
            t.undo.push(UndoOp::ResetMark {
                table: table_id,
                row_id,
                xmin: old.xmin,
            });
            if !t.writes.contains(&(table_id, row_id)) {
                t.writes.push((table_id, row_id));
            }
        }
        self.counters.updates += 1;
        Ok(true)
    }

    pub fn delete_row(&mut self, txn: u64, table_id: u64, row_id: u64) -> Result<bool> {
        let snap = self.snapshot_of(txn)?;
        self.lock_row(txn, table_id, row_id)?;
        let table = self
            .catalog
            .table_by_id(table_id)
            .cloned()
            .ok_or_else(|| Error::not_found(format!("table {table_id}")))?;
        let Some((best_pos, old)) = self.visible_tuple(&table, row_id, &snap)? else {
            return Ok(false);
        };
        if old.xmax != 0 && old.xmax != txn {
            return Err(Error::invalid(format!(
                "serialization conflict: row {row_id} was written by another transaction"
            )));
        }
        self.append(&Record::Mark {
            txn,
            table: table_id,
            row_id,
            xmin: old.xmin,
            xmax: txn,
        })?;
        heap::mark_xmax_at(&mut self.bp, best_pos, txn)?;
        if let Some(t) = self.txns.get_mut(&txn) {
            t.undo.push(UndoOp::ResetMark {
                table: table_id,
                row_id,
                xmin: old.xmin,
            });
            if !t.writes.contains(&(table_id, row_id)) {
                t.writes.push((table_id, row_id));
            }
        }
        self.counters.deletes += 1;
        Ok(true)
    }

    pub fn scan(&mut self, txn: u64, table_id: u64) -> Result<Vec<StoredRow>> {
        let snap = self.snapshot_of(txn)?;
        let rows = self.scan_with_snapshot(&snap, table_id)?;
        Ok(rows)
    }

    pub fn scan_with_snapshot(&mut self, snap: &Snapshot, table_id: u64) -> Result<Vec<StoredRow>> {
        let table = self
            .catalog
            .table_by_id(table_id)
            .cloned()
            .ok_or_else(|| Error::not_found(format!("table {table_id}")))?;
        let mut out = Vec::new();
        for (_, bytes) in heap::scan_tuples(&mut self.bp, &table)? {
            let t = Tuple::decode(&bytes)?;
            if !self.manager.visibility(snap, t.xmin, t.xmax) {
                continue;
            }
            out.push(StoredRow {
                row_id: t.row_id,
                row: Row::decode(&t.payload, &table.schema)?,
            });
            if out.len() > 10_000_000 {
                return Err(Error::limit("scan produced too many rows"));
            }
        }
        self.counters.scans += 1;
        Ok(out)
    }

    pub fn version_count(&mut self, table_id: u64, row_id: u64) -> Result<usize> {
        let table = self
            .catalog
            .table_by_id(table_id)
            .cloned()
            .ok_or_else(|| Error::not_found(format!("table {table_id}")))?;
        self.rebuild_row_index()?;
        Ok(self
            .row_index
            .get(&(table.id, row_id))
            .map(|v| v.len())
            .unwrap_or(0))
    }

    fn ddl_txn(&mut self, f: impl FnOnce(&mut Self, u64) -> Result<()>) -> Result<()> {
        let (txn, _snap, _) = self.manager.begin(Isolation::Snapshot);
        let result = f(self, txn);
        match result {
            Ok(()) => Ok(()),
            Err(e) => {
                self.manager.abort(txn);
                Err(e)
            }
        }
    }

    fn write_catalog(&mut self, txn: u64, new_catalog: Catalog) -> Result<()> {
        let image = new_catalog.encode()?;
        self.wal.append(&Record::Begin { txn })?;
        self.wal.append(&Record::Catalog {
            txn,
            image: image.clone(),
        })?;
        let wal_lsn = self.wal.append(&Record::Commit { txn })?;
        self.wal.sync()?;
        self.manager.commit(txn);
        self.catalog = new_catalog;
        Catalog::store(&mut self.bp, &self.catalog, wal_lsn)?;
        self.bp.flush_page(1)?;
        Ok(())
    }

    pub fn create_table(&mut self, name: &str, schema: Schema) -> Result<TableMeta> {
        let mut new_catalog = self.catalog.clone();
        let root = self.bp.allocate(PAGE_HEAP)?;
        let id = new_catalog.create_table(name, schema, root)?;
        self.ddl_txn(|db, txn| {
            db.bp.modify(root, |p| {
                p.set_table_tag(id as u32);
                Ok(())
            })?;
            // The catalog root must exist on disk before the catalog commit.
            db.bp.flush_page(root)?;
            db.write_catalog(txn, new_catalog)?;
            Ok(())
        })?;
        self.fsm.note(root, id, 4096 - 40);
        let t = self
            .catalog
            .table_by_name(name)
            .cloned()
            .ok_or_else(|| Error::corrupt("table disappeared after creation"))?;
        Ok(t)
    }

    pub fn drop_table(&mut self, name: &str) -> Result<TableMeta> {
        let mut new_catalog = self.catalog.clone();
        let dropped = new_catalog.drop_table(name)?;
        self.ddl_txn(|db, txn| db.write_catalog(txn, new_catalog))?;
        self.fsm = FreeSpaceMap::rebuild(&mut self.bp, &self.catalog)?;
        Ok(dropped)
    }

    pub fn register_index(
        &mut self,
        table: &str,
        name: &str,
        column: usize,
        root: u64,
        unique: bool,
    ) -> Result<IndexMeta> {
        let mut new_catalog = self.catalog.clone();
        new_catalog.add_index(table, name, column, root, unique)?;
        self.ddl_txn(|db, txn| db.write_catalog(txn, new_catalog))?;
        let t = self
            .catalog
            .table_by_name(table)
            .ok_or_else(|| Error::not_found(format!("table '{table}'")))?;
        t.index_by_name(name)
            .cloned()
            .ok_or_else(|| Error::corrupt("index disappeared after registration"))
    }

    pub fn drop_index(&mut self, name: &str) -> Result<(String, IndexMeta)> {
        let mut new_catalog = self.catalog.clone();
        let removed = new_catalog.drop_index(name)?;
        self.ddl_txn(|db, txn| db.write_catalog(txn, new_catalog))?;
        Ok(removed)
    }

    /// Atomically replace the catalog (used when rebuilding index meta roots).
    pub fn update_catalog(&mut self, f: impl FnOnce(&mut Catalog) -> Result<()>) -> Result<()> {
        let mut new_catalog = self.catalog.clone();
        f(&mut new_catalog)?;
        new_catalog.validate_size()?;
        self.ddl_txn(|db, txn| db.write_catalog(txn, new_catalog))
    }

    pub fn checkpoint(&mut self) -> Result<cairn_wal::CheckpointInfo> {
        if self.manager.active_count() > 0 {
            return Err(Error::invalid(
                "cannot checkpoint while transactions are active; commit or roll back first",
            ));
        }
        let info = cairn_wal::checkpoint(&mut self.bp, &mut self.wal, &self.catalog)?;
        self.counters.checkpoints += 1;
        Ok(info)
    }

    pub fn vacuum(&mut self, table: Option<&str>) -> Result<VacuumStats> {
        if self.manager.active_count() > 0 {
            return Err(Error::invalid("vacuum requires no active transactions"));
        }
        let cutoff = self.manager.next_id();
        let ids: Vec<u64> = match table {
            Some(name) => vec![
                self.catalog
                    .table_by_name(name)
                    .ok_or_else(|| Error::not_found(format!("table '{name}'")))?
                    .id,
            ],
            None => self.catalog.tables.iter().map(|t| t.id).collect(),
        };
        let mut total = VacuumStats::default();
        for id in ids {
            let meta = match self.catalog.table_by_id(id) {
                Some(m) => m.clone(),
                None => continue,
            };
            let manager = &self.manager;
            let stats = vacuum_table(
                &mut self.bp,
                &meta,
                cutoff,
                |x| manager.status(x) == TxnStatus::Committed,
                |x| manager.status(x) == TxnStatus::Aborted,
            )?;
            total.scanned += stats.scanned;
            total.removed += stats.removed;
            total.pages_compacted += stats.pages_compacted;
            total.pages_unlinked += stats.pages_unlinked;
            total.bytes_reclaimed += stats.bytes_reclaimed;
            if let Some(m) = self.catalog.table_by_id_mut(id) {
                heap::refresh_metadata(&mut self.bp, m)?;
            }
        }
        self.fsm = FreeSpaceMap::rebuild(&mut self.bp, &self.catalog)?;
        self.rebuild_row_index()?;
        Ok(total)
    }

    pub fn stats(&self) -> DbStats {
        DbStats {
            boot_id: self.boot_id,
            path: self.dir.clone(),
            counters: self.counters.clone(),
            buffer: self.bp.stats(),
            wal: self.wal.stats(),
            page_count: self.bp.page_count(),
            active_txns: self.manager.active_count(),
            tables: self.catalog.tables.len(),
            indexes: self.catalog.total_indexes(),
            recovery: self.recovery.clone(),
        }
    }

    pub fn wal_entries(&self) -> Result<Vec<WalEntry>> {
        self.wal.read_all()
    }

    pub fn page_summaries(&mut self) -> Result<Vec<PageSummary>> {
        let ids: Vec<u64> = self.bp.all_page_ids();
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            out.push(self.bp.page_summary(id)?);
        }
        Ok(out)
    }

    pub fn page_hex(&mut self, page: u64, max_bytes: usize) -> Result<String> {
        self.bp.page_hex(page, max_bytes)
    }

    pub fn buffer_stats(&self) -> BufferStats {
        self.bp.stats()
    }

    pub fn wal_stats(&self) -> WalStats {
        self.wal.stats()
    }

    pub fn close(&mut self) -> Result<()> {
        if self.manager.active_count() == 0 {
            let _ = self.checkpoint();
        }
        self.bp.flush_all()?;
        self.wal.sync()?;
        Ok(())
    }

    /// Cluster detail for the inspector: the page positions holding a row.
    pub fn row_positions(&mut self, table_id: u64) -> Result<Vec<(u64, HeapPos)>> {
        let table = self
            .catalog
            .table_by_id(table_id)
            .cloned()
            .ok_or_else(|| Error::not_found(format!("table {table_id}")))?;
        let mut out = Vec::new();
        for ((tid, rid), positions) in &self.row_index {
            if *tid != table.id {
                continue;
            }
            for pos in positions {
                out.push((*rid, *pos));
            }
        }
        Ok(out)
    }

    pub fn dump_table(&mut self, table_id: u64) -> Result<Vec<(u64, u64, u64, u64)>> {
        let table = self
            .catalog
            .table_by_id(table_id)
            .cloned()
            .ok_or_else(|| Error::not_found(format!("table {table_id}")))?;
        let mut out = Vec::new();
        for (_, bytes) in heap::scan_tuples(&mut self.bp, &table)? {
            let t = Tuple::decode(&bytes)?;
            out.push((t.row_id, t.xmin, t.xmax, bytes.len() as u64));
        }
        Ok(out)
    }
}

fn boot_id() -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    nanos ^ ((std::process::id() as u64) << 32)
}

fn build_row_index(
    bp: &mut BufferPool,
    catalog: &Catalog,
    index: &mut HashMap<(u64, u64), Vec<HeapPos>>,
) -> Result<u64> {
    let mut max = 0u64;
    for t in &catalog.tables {
        for (pos, bytes) in heap::scan_tuples(bp, t)? {
            let tup = Tuple::decode(&bytes)?;
            max = max.max(tup.xmin).max(tup.xmax);
            index.entry((t.id, tup.row_id)).or_default().push(pos);
        }
    }
    Ok(max)
}

/// Keep the tuple header size visible to callers that build raw records.
pub const fn tuple_header_size() -> usize {
    TUPLE_HEADER
}

#[cfg(test)]
mod tests {
    use super::*;
    use cairn_pager::types::{Column, DataType, Value};

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "cairn-db-{}-{}-{}",
            name,
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn config(dir: PathBuf) -> DbConfig {
        DbConfig {
            dir,
            buffer_pages: 64,
            wal_sync: true,
        }
    }

    fn schema() -> Schema {
        Schema::new(vec![
            Column::new("id", DataType::Int, false),
            Column::new("name", DataType::Text, true),
        ])
        .unwrap()
    }

    fn row(id: i64, name: &str) -> Row {
        Row::new(vec![Value::Int(id), Value::Text(name.to_string())])
    }

    #[test]
    fn commit_is_durable_after_reopen() {
        let dir = temp("commit");
        {
            let mut db = Database::open(config(dir.clone())).unwrap();
            let t = db.create_table("t", schema()).unwrap();
            let tx = db.begin(Isolation::Snapshot);
            db.insert_row(tx, t.id, &row(1, "a")).unwrap();
            db.insert_row(tx, t.id, &row(2, "b")).unwrap();
            db.commit(tx).unwrap();
            // No close/checkpoint: pages may still be dirty.
        }
        let mut db = Database::open(config(dir.clone())).unwrap();
        let t = db.catalog().table_by_name("t").unwrap().clone();
        let snap = db.read_snapshot();
        let rows = db.scan_with_snapshot(&snap, t.id).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].row, row(1, "a"));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn rollback_removes_inserts_and_restores_deletes() {
        let dir = temp("rollback");
        let mut db = Database::open(config(dir.clone())).unwrap();
        let t = db.create_table("t", schema()).unwrap();
        let tx = db.begin(Isolation::Snapshot);
        let id = db.insert_row(tx, t.id, &row(1, "a")).unwrap();
        db.commit(tx).unwrap();
        let tx = db.begin(Isolation::Snapshot);
        assert!(db.delete_row(tx, t.id, id).unwrap());
        db.rollback(tx).unwrap();
        let snap = db.read_snapshot();
        assert_eq!(db.scan_with_snapshot(&snap, t.id).unwrap().len(), 1);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn repeatable_read_and_no_dirty_reads() {
        let dir = temp("isolation");
        let mut db = Database::open(config(dir.clone())).unwrap();
        let t = db.create_table("t", schema()).unwrap();
        let tx = db.begin(Isolation::Snapshot);
        let id = db.insert_row(tx, t.id, &row(1, "a")).unwrap();
        db.commit(tx).unwrap();

        let reader = db.begin(Isolation::Snapshot);
        let before = db.scan(reader, t.id).unwrap();
        assert_eq!(before.len(), 1);

        let writer = db.begin(Isolation::Snapshot);
        assert!(db.update_row(writer, t.id, id, &row(1, "changed")).unwrap());
        // Dirty read is impossible for the reader.
        let during = db.scan(reader, t.id).unwrap();
        assert_eq!(during[0].row, row(1, "a"));
        db.commit(writer).unwrap();
        // Snapshot remains stable after commit.
        let after = db.scan(reader, t.id).unwrap();
        assert_eq!(after[0].row, row(1, "a"));
        db.commit(reader).unwrap();

        let fresh = db.begin(Isolation::Snapshot);
        assert_eq!(db.scan(fresh, t.id).unwrap()[0].row, row(1, "changed"));
        db.commit(fresh).unwrap();
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn write_write_locks_are_exclusive() {
        let dir = temp("write-lock");
        let mut db = Database::open(config(dir.clone())).unwrap();
        let t = db.create_table("t", schema()).unwrap();
        let tx = db.begin(Isolation::Snapshot);
        let id = db.insert_row(tx, t.id, &row(1, "a")).unwrap();
        db.commit(tx).unwrap();
        let a = db.begin(Isolation::Snapshot);
        let b = db.begin(Isolation::Snapshot);
        assert!(db.update_row(a, t.id, id, &row(1, "a2")).unwrap());
        let err = db.update_row(b, t.id, id, &row(1, "b")).unwrap_err();
        assert!(err.to_string().contains("serialization conflict"));
        db.rollback(b).unwrap();
        db.commit(a).unwrap();
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn checkpoint_and_vacuum() {
        let dir = temp("checkpoint");
        let mut db = Database::open(config(dir.clone())).unwrap();
        let t = db.create_table("t", schema()).unwrap();
        for i in 0..20 {
            let tx = db.begin(Isolation::Snapshot);
            let id = db.insert_row(tx, t.id, &row(i, "x")).unwrap();
            db.commit(tx).unwrap();
            let tx = db.begin(Isolation::Snapshot);
            db.update_row(tx, t.id, id, &row(i, "y")).unwrap();
            db.commit(tx).unwrap();
        }
        let v = db.vacuum(None).unwrap();
        assert!(v.removed >= 20);
        let cp = db.checkpoint().unwrap();
        assert!(cp.lsn > 0);
        assert!(db.wal_stats().size >= 32);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn checkpoint_requires_no_active_txns() {
        let dir = temp("checkpoint-active");
        let mut db = Database::open(config(dir.clone())).unwrap();
        let _ = db.create_table("t", schema()).unwrap();
        let _ = db.begin(Isolation::Snapshot);
        assert!(db.checkpoint().is_err());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn ddl_is_durable() {
        let dir = temp("ddl");
        {
            let mut db = Database::open(config(dir.clone())).unwrap();
            db.create_table("users", schema()).unwrap();
        }
        let db = Database::open(config(dir.clone())).unwrap();
        assert!(db.catalog().table_by_name("users").is_some());
        std::fs::remove_dir_all(dir).ok();
    }
}
