//! Three-table joins exercise reordering and restored column positions.

use std::sync::atomic::{AtomicU64, Ordering};

static CAIRN_TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

use cairn_exec::{Engine, EngineConfig, Session};
use cairn_pager::types::Value;
use cairn_txn::DbConfig;

#[test]
fn three_table_join_reorders_without_changing_results() {
    let dir = std::env::temp_dir().join(format!(
        "cairn-join-three-{}-{}",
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
        "CREATE TABLE a (id INT PRIMARY KEY, v INT)",
        "CREATE TABLE b (id INT PRIMARY KEY, aid INT, v INT)",
        "CREATE TABLE c (id INT PRIMARY KEY, bid INT, v INT)",
        "INSERT INTO a VALUES (1, 1), (2, 2)",
        "INSERT INTO b VALUES (10, 1, 10), (11, 1, 11), (12, 2, 12)",
        "INSERT INTO c VALUES (100, 10, 100), (101, 12, 101)",
    ] {
        e.execute(sql, &mut s).unwrap();
    }
    let r = e
        .execute(
            "SELECT a.id, b.id, c.id FROM a JOIN b ON b.aid = a.id JOIN c ON c.bid = b.id ORDER BY a.id, b.id, c.id",
            &mut s,
        )
        .unwrap();
    assert_eq!(
        r.rows,
        vec![
            vec![Value::Int(1), Value::Int(10), Value::Int(100)],
            vec![Value::Int(2), Value::Int(12), Value::Int(101)],
        ]
    );
    let r = e
        .execute(
            "SELECT count(*) FROM a LEFT JOIN b ON b.aid = a.id LEFT JOIN c ON c.bid = b.id",
            &mut s,
        )
        .unwrap();
    assert_eq!(r.rows[0][0].as_i64(), Some(3));
    std::fs::remove_dir_all(dir).ok();
}
