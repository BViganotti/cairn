//! Constraint enforcement: primary keys and NOT NULL.

use std::sync::atomic::{AtomicU64, Ordering};

static CAIRN_TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

use cairn_exec::{Engine, EngineConfig, Session};
use cairn_txn::DbConfig;

#[test]
fn primary_key_and_not_null_constraints_hold() {
    let dir = std::env::temp_dir().join(format!(
        "cairn-constraints-{}-{}",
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
        "CREATE TABLE t (id INT PRIMARY KEY, name TEXT NOT NULL, email TEXT)",
        &mut s,
    )
    .unwrap();
    e.execute("INSERT INTO t VALUES (1, 'a', 'a@example.com')", &mut s)
        .unwrap();
    assert!(e
        .execute("INSERT INTO t VALUES (1, 'dup', 'x@example.com')", &mut s)
        .is_err());
    assert!(e
        .execute("INSERT INTO t VALUES (NULL, 'x', 'x@example.com')", &mut s)
        .is_err());
    assert!(e
        .execute("INSERT INTO t VALUES (2, NULL, 'x@example.com')", &mut s)
        .is_err());
    assert!(e
        .execute("UPDATE t SET id = NULL WHERE id = 1", &mut s)
        .is_err());
    let r = e.execute("SELECT count(*) FROM t", &mut s).unwrap();
    assert_eq!(r.rows[0][0].as_i64(), Some(1));
    std::fs::remove_dir_all(dir).ok();
}
