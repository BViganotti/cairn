//! GROUP BY expressions, aliases, and HAVING over aggregate outputs.

use std::sync::atomic::{AtomicU64, Ordering};

static CAIRN_TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

use cairn_exec::{Engine, EngineConfig, Session};
use cairn_txn::DbConfig;

#[test]
fn group_by_expression_with_alias() {
    let dir = std::env::temp_dir().join(format!(
        "cairn-group-expr-{}-{}",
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
    e.execute("CREATE TABLE t (id INT PRIMARY KEY, age INT)", &mut s)
        .unwrap();
    e.execute(
        "INSERT INTO t VALUES (1, 10), (2, 11), (3, 12), (4, 20), (5, 21), (6, 30)",
        &mut s,
    )
    .unwrap();
    let r = e
        .execute(
            "SELECT age / 10 AS decade, count(*) AS n, sum(age) FROM t GROUP BY age / 10 HAVING count(*) >= 2 ORDER BY decade",
            &mut s,
        )
        .unwrap();
    assert_eq!(r.rows.len(), 2);
    assert_eq!(r.rows[0][0].as_i64(), Some(1));
    assert_eq!(r.rows[0][1].as_i64(), Some(3));
    assert_eq!(r.rows[0][2].as_i64(), Some(33));
    assert_eq!(r.rows[1][0].as_i64(), Some(2));
    assert_eq!(r.rows[1][1].as_i64(), Some(2));
    std::fs::remove_dir_all(dir).ok();
}
