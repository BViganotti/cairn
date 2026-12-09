//! EXPLAIN and EXPLAIN ANALYZE surfaces.

use std::sync::atomic::{AtomicU64, Ordering};

static CAIRN_TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

use cairn_exec::{Engine, EngineConfig, Session};
use cairn_txn::DbConfig;

#[test]
fn explain_shows_plan_and_analyze_shows_actuals() {
    let dir = std::env::temp_dir().join(format!(
        "cairn-explain-extra-{}-{}",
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
    e.execute("CREATE TABLE t (id INT PRIMARY KEY, v INT)", &mut s)
        .unwrap();
    e.execute("INSERT INTO t VALUES (1, 2), (2, 3)", &mut s)
        .unwrap();
    let r = e.execute("EXPLAIN SELECT * FROM t", &mut s).unwrap();
    let text = r.rows[0][0].as_text().unwrap();
    assert!(text.contains("Scan table=t"));
    assert!(r.plan.as_ref().unwrap().contains("Scan"));
    let r = e
        .execute("EXPLAIN ANALYZE SELECT * FROM t", &mut s)
        .unwrap();
    let text = r.rows[0][0].as_text().unwrap();
    assert!(text.contains("Actual: rows=2"));
    let r = e.execute("EXPLAIN UPDATE t SET v = 4", &mut s).unwrap();
    assert!(r.rows[0][0].as_text().unwrap().contains("Update"));
    std::fs::remove_dir_all(dir).ok();
}
