//! DISTINCT, ORDER BY NULL placement, LIMIT, and OFFSET.

use std::sync::atomic::{AtomicU64, Ordering};

static CAIRN_TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

use cairn_exec::{Engine, EngineConfig, Session};
use cairn_pager::types::Value;
use cairn_txn::DbConfig;

#[test]
fn distinct_order_limit_and_offset() {
    let dir = std::env::temp_dir().join(format!(
        "cairn-order-limit-{}-{}",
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
    e.execute(
        "INSERT INTO t VALUES (1, 20), (2, NULL), (3, 10), (4, 20), (5, NULL), (6, 30)",
        &mut s,
    )
    .unwrap();
    let r = e
        .execute(
            "SELECT DISTINCT v FROM t ORDER BY v ASC NULLS FIRST",
            &mut s,
        )
        .unwrap();
    assert_eq!(r.rows.len(), 4);
    assert_eq!(r.rows[0][0], Value::Null);
    assert_eq!(r.rows[3][0], Value::Int(30));
    let r = e
        .execute(
            "SELECT id FROM t ORDER BY v DESC NULLS LAST, id LIMIT 2 OFFSET 1",
            &mut s,
        )
        .unwrap();
    assert_eq!(r.rows.len(), 2);
    assert_eq!(r.rows[0][0], Value::Int(1));
    assert_eq!(r.rows[1][0], Value::Int(4));
    std::fs::remove_dir_all(dir).ok();
}
