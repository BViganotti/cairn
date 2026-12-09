//! Vacuum: physically remove dead tuple versions and unlink empty heap pages.
//! Callers must ensure no snapshot older than `cutoff` can observe the removed
//! versions.

use cairn_pager::buffer::BufferPool;
use cairn_pager::catalog::TableMeta;
use cairn_pager::error::Result;
use cairn_pager::heap;
use cairn_pager::page::Page;
use cairn_pager::tuple::{tuple_xmax, tuple_xmin, Tuple};

#[derive(Debug, Clone, Default)]
pub struct VacuumStats {
    pub scanned: usize,
    pub removed: usize,
    pub pages_compacted: usize,
    pub pages_unlinked: usize,
    pub bytes_reclaimed: usize,
}

pub fn vacuum_table<C, A>(
    bp: &mut BufferPool,
    table: &TableMeta,
    cutoff: u64,
    is_committed: C,
    is_aborted: A,
) -> Result<VacuumStats>
where
    C: Fn(u64) -> bool,
    A: Fn(u64) -> bool,
{
    let mut stats = VacuumStats::default();
    let chain = heap::page_chain(bp, table.root)?;
    let mut prev: u64 = 0;
    for page_id in chain {
        let page = bp.read(page_id)?.clone();
        let next = page.next_page();
        let mut live: Vec<Vec<u8>> = Vec::new();
        let mut removed_here = 0usize;
        for slot in 0..page.slot_count() {
            let Some(bytes) = page.get_record(slot) else {
                continue;
            };
            stats.scanned += 1;
            let tuple = Tuple::decode(bytes)?;
            let dead = is_aborted(tuple.xmin)
                || (tuple.xmax != 0 && tuple.xmax < cutoff && is_committed(tuple.xmax));
            if dead {
                removed_here += 1;
            } else {
                live.push(bytes.to_vec());
            }
            let _ = (tuple_xmin(bytes), tuple_xmax(bytes));
        }
        if live.is_empty() && page_id != table.root {
            if prev != 0 {
                bp.modify(prev, |p: &mut Page| {
                    p.set_next_page(next);
                    Ok(())
                })?;
            }
            stats.pages_unlinked += 1;
            stats.removed += removed_here;
            stats.bytes_reclaimed += page.used_bytes();
            continue;
        }
        if removed_here > 0 {
            let before = page.used_bytes();
            heap::rewrite_page(bp, page_id, &live)?;
            let after = bp.read(page_id)?.used_bytes();
            stats.pages_compacted += 1;
            stats.removed += removed_here;
            stats.bytes_reclaimed += before.saturating_sub(after);
        }
        prev = page_id;
    }
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cairn_pager::catalog::Catalog;
    use cairn_pager::fsm::FreeSpaceMap;
    use cairn_pager::page::PAGE_HEAP;
    use cairn_pager::tuple::Tuple;
    use cairn_pager::types::{Column, DataType, Schema};

    fn temp() -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!(
            "cairn-vacuum-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn removes_dead_versions_and_unlinks_empty_pages() {
        let dir = temp();
        let mut bp = BufferPool::open(dir.join("db"), 8).unwrap();
        let root = bp.allocate(PAGE_HEAP).unwrap();
        let schema = Schema::new(vec![Column::new("id", DataType::Int, false)]).unwrap();
        let mut cat = Catalog::default();
        cat.create_table("t", schema, root).unwrap();
        let mut t = cat.tables[0].clone();
        let mut fsm = FreeSpaceMap::new();
        for i in 0..200u64 {
            let tuple = Tuple::new(i, 1, vec![0; 200]).encode().unwrap();
            let pos = heap::insert_tuple(&mut bp, &mut t, &tuple, &mut fsm).unwrap();
            if i % 2 == 0 {
                heap::mark_xmax(&mut bp, &t, i, 1, 2).unwrap();
                let _ = pos;
            }
        }
        let stats = vacuum_table(&mut bp, &t, 10, |x| x == 2, |_| false).unwrap();
        assert!(stats.removed >= 100);
        let tuples = heap::scan_tuples(&mut bp, &t).unwrap();
        assert_eq!(tuples.len(), 100);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn aborted_inserts_are_removed() {
        let dir = temp();
        let mut bp = BufferPool::open(dir.join("db"), 8).unwrap();
        let root = bp.allocate(PAGE_HEAP).unwrap();
        let schema = Schema::new(vec![Column::new("id", DataType::Int, false)]).unwrap();
        let mut cat = Catalog::default();
        cat.create_table("t", schema, root).unwrap();
        let mut t = cat.tables[0].clone();
        let mut fsm = FreeSpaceMap::new();
        let b = Tuple::new(1, 5, vec![1]).encode().unwrap();
        heap::insert_tuple(&mut bp, &mut t, &b, &mut fsm).unwrap();
        let stats = vacuum_table(&mut bp, &t, 10, |_| false, |x| x == 5).unwrap();
        assert_eq!(stats.removed, 1);
        assert_eq!(heap::scan_tuples(&mut bp, &t).unwrap().len(), 0);
        std::fs::remove_dir_all(dir).ok();
    }
}
