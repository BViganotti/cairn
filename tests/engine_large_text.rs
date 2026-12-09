//! Row and index-key size limits fail cleanly.

use std::sync::atomic::{AtomicU64, Ordering};

static CAIRN_TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

use cairn_exec::{Engine, EngineConfig, Session};
use cairn_txn::DbConfig;

#[test]
fn oversized_rows_and_index_keys_are_rejected() {
    let dir = std::env::temp_dir().join(format!(
        "cairn-large-text-{}-{}",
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
    e.execute("CREATE TABLE t (id INT PRIMARY KEY, body TEXT)", &mut s)
        .unwrap();
    let big = "x".repeat(3800);
    assert!(e
        .execute(&format!("INSERT INTO t VALUES (1, '{big}')"), &mut s)
        .is_err());
    let medium = "y".repeat(600);
    e.execute("CREATE INDEX t_body ON t (body)", &mut s)
        .unwrap();
    assert!(e
        .execute(&format!("INSERT INTO t VALUES (2, '{medium}')"), &mut s)
        .is_err());
    e.execute("INSERT INTO t VALUES (3, 'short')", &mut s)
        .unwrap();
    let r = e.execute("SELECT count(*) FROM t", &mut s).unwrap();
    assert_eq!(r.rows[0][0].as_i64(), Some(1));
    std::fs::remove_dir_all(dir).ok();
}
