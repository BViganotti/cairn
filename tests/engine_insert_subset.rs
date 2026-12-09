//! INSERT column subsets, defaults, coercion, and NOT NULL errors.

use std::sync::atomic::{AtomicU64, Ordering};

static CAIRN_TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

use cairn_exec::{Engine, EngineConfig, Session};
use cairn_pager::types::Value;
use cairn_txn::DbConfig;

#[test]
fn insert_subset_and_defaults() {
    let dir = std::env::temp_dir().join(format!(
        "cairn-insert-subset-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
            ^ (CAIRN_TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed) as u128)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let mut e = Engine::open(EngineConfig {
        db: DbConfig {
            dir: dir.clone(),
            buffer_pages: 32,
            wal_sync: false,
        },
        max_rows: 1000,
    })
    .unwrap();
    let mut s = Session::new(1);
    e.execute(
        "CREATE TABLE t (id INT PRIMARY KEY, name TEXT NOT NULL, score FLOAT)",
        &mut s,
    )
    .unwrap();
    e.execute("INSERT INTO t (id, name) VALUES (1, 'a')", &mut s)
        .unwrap();
    let r = e
        .execute("SELECT score FROM t WHERE id = 1", &mut s)
        .unwrap();
    assert_eq!(r.rows[0][0], Value::Null);
    e.execute(
        "INSERT INTO t (name, id, score) VALUES ('b', 2, 1.5)",
        &mut s,
    )
    .unwrap();
    let r = e
        .execute("SELECT score FROM t WHERE id = 2", &mut s)
        .unwrap();
    assert_eq!(r.rows[0][0], Value::Float(1.5));
    // Integer literal coerced to FLOAT.
    e.execute("INSERT INTO t VALUES (3, 'c', 2)", &mut s)
        .unwrap();
    let r = e
        .execute("SELECT score FROM t WHERE id = 3", &mut s)
        .unwrap();
    assert_eq!(r.rows[0][0], Value::Float(2.0));
    assert!(e.execute("INSERT INTO t (id) VALUES (4)", &mut s).is_err());
    assert!(e
        .execute("INSERT INTO t (id, score) VALUES (4, 1)", &mut s)
        .is_err());
    std::fs::remove_dir_all(dir).ok();
}
