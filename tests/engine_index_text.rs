//! Text indexes: equality, ranges, residual filters, and NULLs.

use std::sync::atomic::{AtomicU64, Ordering};

static CAIRN_TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

use cairn_exec::{Engine, EngineConfig, Session};
use cairn_txn::DbConfig;

#[test]
fn text_index_matches_full_scan() {
    let dir = std::env::temp_dir().join(format!(
        "cairn-text-index-{}-{}",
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
    e.execute("CREATE TABLE t (id INT PRIMARY KEY, name TEXT)", &mut s)
        .unwrap();
    e.execute("CREATE INDEX t_name ON t (name)", &mut s)
        .unwrap();
    let mut sql = String::from("INSERT INTO t VALUES ");
    for i in 0..100 {
        if i > 0 {
            sql.push(',');
        }
        if i % 13 == 0 {
            sql.push_str(&format!("({i}, NULL)"));
        } else {
            sql.push_str(&format!("({i}, 'name-{i:03}')"));
        }
    }
    e.execute(&sql, &mut s).unwrap();
    let eq = e
        .execute("SELECT id FROM t WHERE name = 'name-042'", &mut s)
        .unwrap();
    assert_eq!(eq.rows.len(), 1);
    let range = e
        .execute(
            "SELECT id FROM t WHERE name >= 'name-010' AND name < 'name-020' ORDER BY id",
            &mut s,
        )
        .unwrap();
    assert_eq!(range.rows.len(), 9);
    assert!(range.plan.as_ref().unwrap().contains("index=t_name"));
    let nulls = e
        .execute("SELECT count(*) FROM t WHERE name IS NULL", &mut s)
        .unwrap();
    assert_eq!(nulls.rows[0][0].as_i64(), Some(8));
    let like = e
        .execute("SELECT count(*) FROM t WHERE name LIKE 'name-01%'", &mut s)
        .unwrap();
    assert_eq!(like.rows[0][0].as_i64(), Some(9));
    std::fs::remove_dir_all(dir).ok();
}
