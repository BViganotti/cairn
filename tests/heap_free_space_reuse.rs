//! Heap page compaction and free-space reuse after deleting versions.

use std::sync::atomic::{AtomicU64, Ordering};

static CAIRN_TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

use cairn_pager::buffer::BufferPool;
use cairn_pager::catalog::Catalog;
use cairn_pager::fsm::FreeSpaceMap;
use cairn_pager::heap;
use cairn_pager::page::PAGE_HEAP;
use cairn_pager::tuple::Tuple;
use cairn_pager::types::{Column, DataType, Schema};

#[test]
fn compacted_pages_are_reused_by_later_inserts() {
    let dir = std::env::temp_dir().join(format!(
        "cairn-heap-reuse-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
            ^ (CAIRN_TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed) as u128)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let mut bp = BufferPool::open(dir.join("db"), 8).unwrap();
    let root = bp.allocate(PAGE_HEAP).unwrap();
    let schema = Schema::new(vec![Column::new("id", DataType::Int, false)]).unwrap();
    let mut cat = Catalog::default();
    cat.create_table("t", schema, root).unwrap();
    let mut table = cat.tables[0].clone();
    let mut fsm = FreeSpaceMap::new();
    let mut positions = Vec::new();
    for i in 0..40u64 {
        let bytes = Tuple::new(i, 1, vec![7; 220]).encode().unwrap();
        positions.push(heap::insert_tuple(&mut bp, &mut table, &bytes, &mut fsm).unwrap());
    }
    let before = heap::page_chain(&mut bp, table.root).unwrap().len();
    for (i, pos) in positions.iter().enumerate().take(20) {
        heap::remove_version(&mut bp, &table, i as u64, 1).unwrap();
        let _ = pos;
    }
    heap::compact_table(&mut bp, &table).unwrap();
    let mut fsm2 = FreeSpaceMap::rebuild(&mut bp, &cat).unwrap();
    let bytes = Tuple::new(100, 2, vec![8; 220]).encode().unwrap();
    heap::insert_tuple(&mut bp, &mut table, &bytes, &mut fsm2).unwrap();
    let after = heap::page_chain(&mut bp, table.root).unwrap().len();
    assert_eq!(
        after, before,
        "a freed page slot should absorb the new tuple"
    );
    std::fs::remove_dir_all(dir).ok();
}
