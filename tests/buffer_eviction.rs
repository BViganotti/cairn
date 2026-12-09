//! Buffer pool eviction, writeback, and inspector summaries under pressure.

use std::sync::atomic::{AtomicU64, Ordering};

static CAIRN_TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

use cairn_pager::buffer::BufferPool;
use cairn_pager::page::PAGE_HEAP;

#[test]
fn small_pool_evicts_dirty_pages_and_reloads_them() {
    let dir = std::env::temp_dir().join(format!(
        "cairn-buffer-evict-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
            ^ (CAIRN_TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed) as u128)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("db");
    {
        let mut bp = BufferPool::open(&path, 4).unwrap();
        for i in 0..20u64 {
            let id = bp.allocate(PAGE_HEAP).unwrap();
            bp.modify(id, |p| p.insert_record(&i.to_le_bytes()))
                .unwrap();
        }
        let stats = bp.stats();
        assert!(stats.evictions > 0);
        assert!(stats.writes > 0);
        let summary = bp.page_summary(2).unwrap();
        assert_eq!(summary.type_name(), "heap");
        assert!(summary.used_bytes >= 40);
        assert!(bp.page_hex(2, 32).unwrap().contains("0000"));
        bp.flush_all().unwrap();
    }
    let mut bp = BufferPool::open(&path, 2).unwrap();
    for i in 0..20u64 {
        let id = i + 2;
        let rec = bp.read(id).unwrap().get_record(0).unwrap().to_vec();
        assert_eq!(u64::from_le_bytes(rec.try_into().unwrap()), i);
    }
    std::fs::remove_dir_all(dir).ok();
}
