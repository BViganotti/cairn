//! Randomized text-key B+tree operations against BTreeMap.

use std::sync::atomic::{AtomicU64, Ordering};

static CAIRN_TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

use cairn_btree::{BTree, Key};
use cairn_pager::buffer::BufferPool;
use std::collections::BTreeMap;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

#[test]
fn random_text_insert_delete_search() {
    let dir = std::env::temp_dir().join(format!(
        "cairn-btree-text-prop-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
            ^ (CAIRN_TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed) as u128)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let mut bp = BufferPool::open(dir.join("db"), 32).unwrap();
    let mut tree = BTree::create(&mut bp, 1).unwrap();
    let mut model: BTreeMap<String, u64> = BTreeMap::new();
    let mut rng = Rng(0xfeed_beef_0102_0304);
    for step in 0..4000u64 {
        let key = format!("key-{:03}", rng.next() % 300);
        if rng.next() % 4 == 0 {
            let got = tree
                .delete(&mut bp, &Key::text(key.clone()).unwrap())
                .unwrap();
            assert_eq!(got, model.remove(&key));
        } else {
            let value = rng.next();
            let got = tree
                .insert(&mut bp, Key::text(key.clone()).unwrap(), value)
                .unwrap();
            assert_eq!(got, model.insert(key, value));
        }
        if step % 400 == 0 {
            tree.check(&mut bp).unwrap();
        }
    }
    let all = tree.scan_all(&mut bp).unwrap();
    assert_eq!(all.len(), model.len());
    for (k, v) in model {
        assert_eq!(
            tree.get(&mut bp, &Key::text(k.clone()).unwrap()).unwrap(),
            Some(v)
        );
    }
    tree.check(&mut bp).unwrap();
    std::fs::remove_dir_all(dir).ok();
}
