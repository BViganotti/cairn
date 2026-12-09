//! Explicit transaction edge cases at the engine boundary.

use std::sync::atomic::{AtomicU64, Ordering};

static CAIRN_TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

use cairn_exec::{Engine, EngineConfig, Session};
use cairn_txn::DbConfig;

fn engine() -> (Engine, Session, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "cairn-txn-extra-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
            ^ (CAIRN_TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed) as u128)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let e = Engine::open(EngineConfig {
        db: DbConfig {
            dir: dir.clone(),
            buffer_pages: 32,
            wal_sync: false,
        },
        max_rows: 1000,
    })
    .unwrap();
    (e, Session::new(1), dir)
}

#[test]
fn empty_commit_and_double_begin() {
    let (mut e, mut s, dir) = engine();
    e.execute("CREATE TABLE t (id INT PRIMARY KEY)", &mut s)
        .unwrap();
    e.execute("BEGIN", &mut s).unwrap();
    assert!(e.execute("BEGIN", &mut s).is_err());
    e.execute("COMMIT", &mut s).unwrap();
    assert!(e.execute("COMMIT", &mut s).is_err());
    let r = e.execute("SELECT count(*) FROM t", &mut s).unwrap();
    assert_eq!(r.rows[0][0].as_i64(), Some(0));
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn rollback_reverts_update_and_delete_together() {
    let (mut e, mut s, dir) = engine();
    e.execute("CREATE TABLE t (id INT PRIMARY KEY, v INT)", &mut s)
        .unwrap();
    e.execute("INSERT INTO t VALUES (1, 10), (2, 20)", &mut s)
        .unwrap();
    e.execute("BEGIN", &mut s).unwrap();
    e.execute("UPDATE t SET v = 11 WHERE id = 1", &mut s)
        .unwrap();
    e.execute("DELETE FROM t WHERE id = 2", &mut s).unwrap();
    e.execute("ROLLBACK", &mut s).unwrap();
    let r = e
        .execute("SELECT id, v FROM t ORDER BY id", &mut s)
        .unwrap();
    assert_eq!(r.rows.len(), 2);
    assert_eq!(r.rows[0][1].as_i64(), Some(10));
    assert_eq!(r.rows[1][1].as_i64(), Some(20));
    std::fs::remove_dir_all(dir).ok();
}
