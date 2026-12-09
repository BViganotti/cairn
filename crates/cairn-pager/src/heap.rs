//! Heap-file operations. A table is a singly linked chain of slotted heap
//! pages. Tuples carry MVCC headers; this module only understands raw tuple
//! bytes and page placement.

use crate::buffer::BufferPool;
use crate::catalog::TableMeta;
use crate::error::{Error, Result};
use crate::fsm::FreeSpaceMap;
use crate::page::{Page, PAGE_HEAP};
use crate::tuple::{set_tuple_xmax, tuple_row_id, tuple_xmax, tuple_xmin, Tuple};

pub const MAX_CHAIN_GUARD: usize = 1_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct HeapPos {
    pub page: u64,
    pub slot: u16,
}

pub fn page_chain(bp: &mut BufferPool, root: u64) -> Result<Vec<u64>> {
    let mut out = Vec::new();
    let mut id = root;
    let mut guard = 0;
    while id != 0 {
        let page = bp.read(id)?;
        if page.page_type() != PAGE_HEAP {
            return Err(Error::corrupt(format!(
                "page {id} in heap chain is not a heap page"
            )));
        }
        out.push(id);
        id = page.next_page();
        guard += 1;
        if guard > MAX_CHAIN_GUARD {
            return Err(Error::corrupt("heap page chain is too long"));
        }
    }
    Ok(out)
}

/// All live tuple bytes in the table, in physical order.
pub fn scan_tuples(bp: &mut BufferPool, table: &TableMeta) -> Result<Vec<(HeapPos, Vec<u8>)>> {
    let mut out = Vec::new();
    for page_id in page_chain(bp, table.root)? {
        let page = bp.read(page_id)?;
        for slot in 0..page.slot_count() {
            if let Some(rec) = page.get_record(slot) {
                out.push((
                    HeapPos {
                        page: page_id,
                        slot,
                    },
                    rec.to_vec(),
                ));
            }
        }
    }
    Ok(out)
}

pub fn read_tuple_at(bp: &mut BufferPool, pos: HeapPos) -> Result<Option<Vec<u8>>> {
    let page = bp.read(pos.page)?;
    if page.page_type() != PAGE_HEAP {
        return Err(Error::corrupt("tuple position points at a non-heap page"));
    }
    Ok(page.get_record(pos.slot).map(|r| r.to_vec()))
}

fn allocate_heap_page(bp: &mut BufferPool, table: &mut TableMeta) -> Result<u64> {
    let id = bp.allocate(PAGE_HEAP)?;
    bp.modify(id, |p| {
        p.set_table_tag(table.id as u32);
        Ok(())
    })?;
    if table.root == 0 {
        table.root = id;
        table.last_page = id;
    } else {
        let last = table.last_page;
        if last != 0 {
            bp.modify(last, |p| {
                if p.next_page() == 0 {
                    p.set_next_page(id);
                }
                Ok(())
            })?;
        }
        table.last_page = id;
    }
    Ok(id)
}

/// Insert raw tuple bytes, extending the heap if necessary.
pub fn insert_tuple(
    bp: &mut BufferPool,
    table: &mut TableMeta,
    bytes: &[u8],
    fsm: &mut FreeSpaceMap,
) -> Result<HeapPos> {
    if bytes.len() > crate::tuple::MAX_TUPLE_BYTES {
        return Err(Error::limit("tuple is too large"));
    }
    // Try the free-space map first (vacuum can free space on older pages).
    if let Some(page_id) = fsm.find(table.id, bytes.len()) {
        if let Ok(slot) = bp.modify(page_id, |p| p.insert_record(bytes)) {
            let free = bp.read(page_id)?.free_space();
            fsm.note(page_id, table.id, free);
            return Ok(HeapPos {
                page: page_id,
                slot,
            });
        }
    }
    // Then the most recently allocated page.
    if table.last_page != 0 {
        if let Ok(slot) = bp.modify(table.last_page, |p| p.insert_record(bytes)) {
            let free = bp.read(table.last_page)?.free_space();
            fsm.note(table.last_page, table.id, free);
            return Ok(HeapPos {
                page: table.last_page,
                slot,
            });
        }
    }
    // Otherwise grow the table.
    let page_id = allocate_heap_page(bp, table)?;
    let slot = bp.modify(page_id, |p| p.insert_record(bytes))?;
    let free = bp.read(page_id)?.free_space();
    fsm.note(page_id, table.id, free);
    Ok(HeapPos {
        page: page_id,
        slot,
    })
}

/// Mark a specific tuple version deleted by `xmax`. Idempotent.
pub fn mark_xmax(
    bp: &mut BufferPool,
    table: &TableMeta,
    row_id: u64,
    xmin: u64,
    xmax: u64,
) -> Result<bool> {
    for page_id in page_chain(bp, table.root)? {
        let slots: Vec<u16> = {
            let page = bp.read(page_id)?;
            (0..page.slot_count()).collect()
        };
        for slot in slots {
            let matches = {
                let page = bp.read(page_id)?;
                match page.get_record(slot) {
                    Some(rec) => tuple_row_id(rec)? == row_id && tuple_xmin(rec)? == xmin,
                    None => false,
                }
            };
            if matches {
                let already = {
                    let page = bp.read(page_id)?;
                    let rec = page.get_record(slot).unwrap();
                    tuple_xmax(rec)? == xmax
                };
                if already {
                    return Ok(true);
                }
                bp.modify(page_id, |p: &mut Page| {
                    let rec = p
                        .get_record_mut(slot)
                        .ok_or_else(|| Error::not_found("tuple disappeared during mark"))?;
                    set_tuple_xmax(rec, xmax)
                })?;
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Mark a known tuple position with `xmax`.
pub fn mark_xmax_at(bp: &mut BufferPool, pos: HeapPos, xmax: u64) -> Result<()> {
    bp.modify(pos.page, |p: &mut Page| {
        let rec = p
            .get_record_mut(pos.slot)
            .ok_or_else(|| Error::not_found("tuple position no longer exists"))?;
        set_tuple_xmax(rec, xmax)
    })
}

/// Physically remove a tuple version. Used for rollback and vacuum.
pub fn remove_version(
    bp: &mut BufferPool,
    table: &TableMeta,
    row_id: u64,
    xmin: u64,
) -> Result<bool> {
    for page_id in page_chain(bp, table.root)? {
        let count = bp.read(page_id)?.slot_count();
        for slot in 0..count {
            let matches = {
                let page = bp.read(page_id)?;
                match page.get_record(slot) {
                    Some(rec) => tuple_row_id(rec)? == row_id && tuple_xmin(rec)? == xmin,
                    None => false,
                }
            };
            if matches {
                bp.modify(page_id, |p| p.delete_record(slot))?;
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Find every physical version of a logical row.
pub fn versions_of(
    bp: &mut BufferPool,
    table: &TableMeta,
    row_id: u64,
) -> Result<Vec<(HeapPos, Tuple)>> {
    let mut out = Vec::new();
    for (pos, bytes) in scan_tuples(bp, table)? {
        let t = Tuple::decode(&bytes)?;
        if t.row_id == row_id {
            out.push((pos, t));
        }
    }
    Ok(out)
}

/// Recompute `next_row_id` and `last_page` after recovery or open.
pub fn refresh_metadata(bp: &mut BufferPool, table: &mut TableMeta) -> Result<()> {
    let chain = page_chain(bp, table.root)?;
    let mut max_id = 0u64;
    for (_, bytes) in scan_tuples(bp, table)? {
        let rid = tuple_row_id(&bytes)?;
        max_id = max_id.max(rid);
    }
    table.next_row_id = max_id + 1;
    table.last_page = *chain.last().unwrap_or(&table.root);
    Ok(())
}

/// Compact all pages of a table, dropping deleted slots. Returns bytes reclaimed
/// (approximate, from page used counts) and the number of tuples visited.
pub fn compact_table(bp: &mut BufferPool, table: &TableMeta) -> Result<(usize, usize)> {
    let mut reclaimed = 0usize;
    let mut visited = 0usize;
    for page_id in page_chain(bp, table.root)? {
        let before = {
            let page = bp.read(page_id)?;
            visited += page.live_count();
            page.used_bytes()
        };
        bp.modify(page_id, |p| {
            p.compact()?;
            Ok(())
        })?;
        let after = bp.read(page_id)?.used_bytes();
        reclaimed += before.saturating_sub(after);
    }
    Ok((reclaimed, visited))
}

/// Rebuild a page from a set of tuple byte images. Used by vacuum.
pub fn rewrite_page(bp: &mut BufferPool, page_id: u64, tuples: &[Vec<u8>]) -> Result<()> {
    bp.modify(page_id, |p| {
        p.rebuild(PAGE_HEAP)?;
        for t in tuples {
            p.insert_record(t)?;
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::Catalog;
    use crate::types::{Column, DataType, Schema};

    fn temp() -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!(
            "cairn-heap-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn table(_n: usize) -> (BufferPool, TableMeta, FreeSpaceMap) {
        let dir = temp();
        let mut bp = BufferPool::open(dir.join("db"), 8).unwrap();
        let root = bp.allocate(PAGE_HEAP).unwrap();
        let schema = Schema::new(vec![Column::new("id", DataType::Int, false)]).unwrap();
        let mut cat = Catalog::default();
        cat.create_table("t", schema, root).unwrap();
        let t = cat.tables[0].clone();
        (bp, t, FreeSpaceMap::new())
    }

    #[test]
    fn insert_spans_pages_and_scans() {
        let (mut bp, mut t, mut fsm) = table(0);
        for i in 0..400u64 {
            let tuple = Tuple::new(i, 1, vec![7u8; 100]).encode().unwrap();
            let pos = insert_tuple(&mut bp, &mut t, &tuple, &mut fsm).unwrap();
            assert!(pos.slot < 200);
        }
        let all = scan_tuples(&mut bp, &t).unwrap();
        assert_eq!(all.len(), 400);
        assert!(page_chain(&mut bp, t.root).unwrap().len() > 1);
        refresh_metadata(&mut bp, &mut t).unwrap();
        assert_eq!(t.next_row_id, 400);
    }

    #[test]
    fn mark_and_remove_versions() {
        let (mut bp, mut t, mut fsm) = table(1);
        let bytes = Tuple::new(9, 3, vec![1, 2, 3]).encode().unwrap();
        let pos = insert_tuple(&mut bp, &mut t, &bytes, &mut fsm).unwrap();
        assert!(mark_xmax(&mut bp, &t, 9, 3, 4).unwrap());
        let rec = read_tuple_at(&mut bp, pos).unwrap().unwrap();
        assert_eq!(tuple_xmax(&rec).unwrap(), 4);
        assert!(remove_version(&mut bp, &t, 9, 3).unwrap());
        assert!(read_tuple_at(&mut bp, pos).unwrap().is_none());
    }

    #[test]
    fn refresh_finds_max_row_id() {
        let (mut bp, mut t, mut fsm) = table(2);
        for id in [5u64, 2, 99, 7] {
            let b = Tuple::new(id, 1, vec![0]).encode().unwrap();
            insert_tuple(&mut bp, &mut t, &b, &mut fsm).unwrap();
        }
        refresh_metadata(&mut bp, &mut t).unwrap();
        assert_eq!(t.next_row_id, 100);
    }

    #[test]
    fn compact_reclaims_deleted_slots() {
        let (mut bp, mut t, mut fsm) = table(3);
        let b = Tuple::new(1, 1, vec![0; 200]).encode().unwrap();
        insert_tuple(&mut bp, &mut t, &b, &mut fsm).unwrap();
        let pos = insert_tuple(&mut bp, &mut t, &b, &mut fsm).unwrap();
        remove_version(&mut bp, &t, 1, 1).unwrap();
        let (_, visited) = compact_table(&mut bp, &t).unwrap();
        assert_eq!(visited, 1);
        let all = scan_tuples(&mut bp, &t).unwrap();
        assert_eq!(all.len(), 1);
        let _ = pos;
    }
}
