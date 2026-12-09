//! DDL behavior: idempotence, describe, drops, and transaction rejection.

use std::sync::atomic::{AtomicU64, Ordering};

static CAIRN_TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

use cairn_exec::{Engine, EngineConfig, Session};
use cairn_txn::DbConfig;

fn engine() -> (Engine, Session, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "cairn-ddl-extra-{}-{}",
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
fn create_describe_drop_round_trip() {
    let (mut e, mut s, dir) = engine();
    e.execute(
        "CREATE TABLE IF NOT EXISTS t (id INT PRIMARY KEY, name TEXT NOT NULL)",
        &mut s,
    )
    .unwrap();
    e.execute(
        "CREATE TABLE IF NOT EXISTS t (id INT PRIMARY KEY, name TEXT NOT NULL)",
        &mut s,
    )
    .unwrap();
    let r = e.execute("DESCRIBE t", &mut s).unwrap();
    assert_eq!(r.rows.len(), 2);
    assert!(r
        .rows
        .iter()
        .any(|row| row[0].as_text() == Some("id") && row[3].as_bool() == Some(true)));
    let r = e.execute("SHOW TABLES", &mut s).unwrap();
    assert_eq!(r.rows.len(), 1);
    e.execute("DROP INDEX IF EXISTS nope", &mut s).unwrap();
    e.execute("DROP TABLE IF EXISTS nope", &mut s).unwrap();
    e.execute("DROP TABLE t", &mut s).unwrap();
    let r = e.execute("SHOW TABLES", &mut s).unwrap();
    assert!(r.rows.is_empty());
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn ddl_is_rejected_inside_explicit_transactions() {
    let (mut e, mut s, dir) = engine();
    e.execute("BEGIN", &mut s).unwrap();
    assert!(e.execute("CREATE TABLE x (id INT)", &mut s).is_err());
    // The transaction itself is still open; rollback clears it.
    e.execute("ROLLBACK", &mut s).unwrap();
    e.execute("CREATE TABLE x (id INT)", &mut s).unwrap();
    std::fs::remove_dir_all(dir).ok();
}
