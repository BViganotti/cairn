//! Text-key trees, duplicate values, and empty ranges.

use std::sync::atomic::{AtomicU64, Ordering};

static CAIRN_TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

use cairn_btree::{BTree, Key};
use cairn_pager::buffer::BufferPool;
use std::ops::Bound;

fn temp(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!(
        "cairn-btree-extra-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
            ^ (CAIRN_TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed) as u128)
    ));
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn text_keys_and_nonunique_index_suffixes() {
    let dir = temp("text");
    let mut bp = BufferPool::open(dir.join("db"), 16).unwrap();
    let mut tree = BTree::create(&mut bp, 1).unwrap();
    for i in 0..500 {
        let base = Key::text(format!("k{:03}", i % 50)).unwrap();
        tree.insert(&mut bp, base.with_row_id(i as u64), i as u64)
            .unwrap();
    }
    let tree = tree;
    assert_eq!(tree.scan_all(&mut bp).unwrap().len(), 500);
    let lower = Key::text("k010").unwrap().prefix_low();
    let upper = Key::text("k010").unwrap().prefix_high();
    let range = tree
        .range(&mut bp, Bound::Included(lower), Bound::Included(upper))
        .unwrap();
    assert_eq!(range.len(), 10);
    tree.check(&mut bp).unwrap();
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn empty_and_inverted_ranges_are_empty() {
    let dir = temp("empty");
    let mut bp = BufferPool::open(dir.join("db"), 8).unwrap();
    let mut tree = BTree::create(&mut bp, 1).unwrap();
    for i in 0..10 {
        tree.insert(&mut bp, Key::int(i), i as u64).unwrap();
    }
    assert!(tree
        .range(
            &mut bp,
            Bound::Included(Key::int(5)),
            Bound::Excluded(Key::int(5))
        )
        .unwrap()
        .is_empty());
    assert!(tree
        .range(
            &mut bp,
            Bound::Excluded(Key::int(9)),
            Bound::Included(Key::int(2))
        )
        .unwrap()
        .is_empty());
    let all = tree.scan_all(&mut bp).unwrap();
    assert_eq!(all.len(), 10);
    std::fs::remove_dir_all(dir).ok();
}
