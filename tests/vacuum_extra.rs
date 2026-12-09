//! Vacuum removes versions while preserving logical rows and index usability.

use std::sync::atomic::{AtomicU64, Ordering};

static CAIRN_TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

use cairn_exec::{Engine, EngineConfig, Session};
use cairn_txn::DbConfig;

#[test]
fn vacuum_keeps_current_rows_and_reopens_unique_keys() {
    let dir = std::env::temp_dir().join(format!(
        "cairn-vacuum-extra-{}-{}",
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
            buffer_pages: 64,
            wal_sync: false,
        },
        max_rows: 10_000,
    })
    .unwrap();
    let mut s = Session::new(1);
    e.execute("CREATE TABLE t (id INT PRIMARY KEY, v INT)", &mut s)
        .unwrap();
    let mut sql = String::from("INSERT INTO t VALUES ");
    for i in 0..80 {
        if i > 0 {
            sql.push(',');
        }
        sql.push_str(&format!("({i}, {i})"));
    }
    e.execute(&sql, &mut s).unwrap();
    for round in 1..=5 {
        e.execute(&format!("UPDATE t SET v = {round} WHERE id < 40"), &mut s)
            .unwrap();
    }
    e.execute("DELETE FROM t WHERE id >= 70", &mut s).unwrap();
    let r = e.execute("VACUUM", &mut s).unwrap();
    assert!(r.message.contains("removed"));
    let count = e.execute("SELECT count(*) FROM t", &mut s).unwrap();
    assert_eq!(count.rows[0][0].as_i64(), Some(70));
    let point = e.execute("SELECT v FROM t WHERE id = 1", &mut s).unwrap();
    assert_eq!(point.rows[0][0].as_i64(), Some(5));
    let scan = e
        .execute("SELECT count(*) FROM t WHERE id >= 70", &mut s)
        .unwrap();
    assert_eq!(scan.rows[0][0].as_i64(), Some(0));
    // Deleted primary keys are reusable after vacuum and index rebuild.
    e.execute("INSERT INTO t VALUES (70, 1)", &mut s).unwrap();
    let r = e.execute("SELECT v FROM t WHERE id = 70", &mut s).unwrap();
    assert_eq!(r.rows[0][0].as_i64(), Some(1));
    std::fs::remove_dir_all(dir).ok();
}
