//! Binder and planner error paths.

use std::sync::atomic::{AtomicU64, Ordering};

static CAIRN_TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

use cairn_exec::{Engine, EngineConfig, Session};
use cairn_txn::DbConfig;

#[test]
fn unknown_names_and_invalid_aggregates_are_clean_errors() {
    let dir = std::env::temp_dir().join(format!(
        "cairn-sql-errors-{}-{}",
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
    e.execute("CREATE TABLE a (id INT PRIMARY KEY, x INT)", &mut s)
        .unwrap();
    e.execute("CREATE TABLE b (id INT PRIMARY KEY, x INT)", &mut s)
        .unwrap();
    e.execute("INSERT INTO a VALUES (1, 2)", &mut s).unwrap();
    e.execute("INSERT INTO b VALUES (1, 3)", &mut s).unwrap();

    for sql in [
        "SELECT nope FROM a",
        "SELECT x FROM a, b",
        "SELECT id, count(*) FROM a",
        "SELECT id, sum(id) FROM a GROUP BY x + 1",
        "UPDATE a SET nope = 1",
        "INSERT INTO a (id, nope) VALUES (2, 1)",
        "SELECT * FROM a LEFT JOIN b ON b.nope = a.id",
        "SELECT count(DISTINCT *) FROM a",
    ] {
        let err = e.execute(sql, &mut s).expect_err(sql);
        assert!(!err.to_string().is_empty(), "{sql}");
    }
    // The failed statements did not corrupt the database.
    let r = e.execute("SELECT count(*) FROM a", &mut s).unwrap();
    assert_eq!(r.rows[0][0].as_i64(), Some(1));
    std::fs::remove_dir_all(dir).ok();
}
