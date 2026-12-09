//! Aggregate semantics: DISTINCT, NULL skipping, grouping, HAVING.

use std::sync::atomic::{AtomicU64, Ordering};

static CAIRN_TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

use cairn_exec::{Engine, EngineConfig, Session};
use cairn_pager::types::Value;
use cairn_txn::DbConfig;

#[test]
fn distinct_aggregates_skip_nulls() {
    let dir = std::env::temp_dir().join(format!(
        "cairn-agg-extra-{}-{}",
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
    for sql in [
        "CREATE TABLE v (id INT PRIMARY KEY, g INT, x INT)",
        "INSERT INTO v VALUES (1, 1, 5), (2, 1, 5), (3, 1, NULL), (4, 2, 10), (5, NULL, 20)",
    ] {
        e.execute(sql, &mut s).unwrap();
    }
    let r = e
        .execute(
            "SELECT count(*), count(x), sum(DISTINCT x), avg(x), min(x), max(x) FROM v",
            &mut s,
        )
        .unwrap();
    assert_eq!(r.rows[0][0], Value::Int(5));
    assert_eq!(r.rows[0][1], Value::Int(4));
    assert_eq!(r.rows[0][2], Value::Int(35));
    assert_eq!(r.rows[0][3], Value::Float(10.0));
    assert_eq!(r.rows[0][4], Value::Int(5));
    assert_eq!(r.rows[0][5], Value::Int(20));

    let r = e
        .execute(
            "SELECT g, count(*), sum(x) FROM v GROUP BY g HAVING count(*) >= 2 ORDER BY g",
            &mut s,
        )
        .unwrap();
    assert_eq!(r.rows.len(), 1);
    assert_eq!(r.rows[0][0], Value::Int(1));
    assert_eq!(r.rows[0][1], Value::Int(3));
    assert_eq!(r.rows[0][2], Value::Int(10));
    std::fs::remove_dir_all(dir).ok();
}
