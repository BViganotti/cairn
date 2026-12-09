//! B+tree deletion/reopen matrix against BTreeMap.

use std::sync::atomic::{AtomicU64, Ordering};

static CAIRN_TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

use cairn_btree::{BTree, Key};
use cairn_pager::buffer::BufferPool;
use std::collections::BTreeMap;
use std::ops::Bound;

#[test]
fn delete_subset_matches_model_and_survives_reopen() {
    let dir = std::env::temp_dir().join(format!(
        "cairn-btree-del-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
            ^ (CAIRN_TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed) as u128)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("db");
    let meta;
    let mut model = BTreeMap::new();
    {
        let mut bp = BufferPool::open(&path, 32).unwrap();
        let mut tree = BTree::create(&mut bp, 3).unwrap();
        meta = tree.meta_page();
        for i in 0..700i64 {
            tree.insert(&mut bp, Key::int(i), i as u64 * 7).unwrap();
            model.insert(i, i as u64 * 7);
        }
        for i in (0..700).step_by(3) {
            assert_eq!(
                tree.delete(&mut bp, &Key::int(i)).unwrap(),
                model.remove(&i)
            );
        }
        tree.check(&mut bp).unwrap();
        bp.flush_all().unwrap();
    }
    let mut bp = BufferPool::open(&path, 8).unwrap();
    let tree = BTree::open(&mut bp, meta).unwrap();
    assert_eq!(tree.scan_all(&mut bp).unwrap().len(), model.len());
    for (k, v) in &model {
        assert_eq!(tree.get(&mut bp, &Key::int(*k)).unwrap(), Some(*v));
    }
    let range = tree
        .range(
            &mut bp,
            Bound::Included(Key::int(100)),
            Bound::Excluded(Key::int(120)),
        )
        .unwrap();
    let expected: Vec<(i64, u64)> = (100..120)
        .filter(|k| model.contains_key(k))
        .map(|k| (k, model[&k]))
        .collect();
    assert_eq!(range.len(), expected.len());
    tree.check(&mut bp).unwrap();
    std::fs::remove_dir_all(dir).ok();
}
