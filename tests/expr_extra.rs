//! Scalar function and NULL semantics through SQL.

use std::sync::atomic::{AtomicU64, Ordering};

static CAIRN_TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

use cairn_exec::{Engine, EngineConfig, Session};
use cairn_pager::types::Value;
use cairn_txn::DbConfig;

fn eval(sql: &str) -> Result<Vec<Value>, String> {
    let dir = std::env::temp_dir().join(format!(
        "cairn-expr-extra-{}-{}",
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
            buffer_pages: 16,
            wal_sync: false,
        },
        max_rows: 100,
    })
    .unwrap();
    let mut s = Session::new(1);
    let r = e.execute(sql, &mut s).map_err(|e| e.to_string());
    std::fs::remove_dir_all(dir).ok();
    r.map(|r| r.rows.into_iter().next().unwrap_or_default())
}

#[test]
fn scalar_functions_and_three_valued_logic() {
    let row = eval(
        "SELECT lower('AbC'), upper('AbC'), length('hé'), abs(-4), round(2.345, 2), substr('abcdef', 2, 3), coalesce(NULL, NULL, 7), nullif(1, 1)",
    )
    .unwrap();
    assert_eq!(row[0], Value::Text("abc".into()));
    assert_eq!(row[1], Value::Text("ABC".into()));
    assert_eq!(row[2], Value::Int(2));
    assert_eq!(row[3], Value::Int(4));
    assert_eq!(row[4], Value::Float(2.35));
    assert_eq!(row[5], Value::Text("bcd".into()));
    assert_eq!(row[6], Value::Int(7));
    assert_eq!(row[7], Value::Null);

    let row = eval("SELECT NULL AND FALSE, NULL OR TRUE, NULL = NULL, 1 / 0").unwrap_err();
    assert!(row.contains("division by zero"));
    let row = eval("SELECT NULL = NULL, NULL AND FALSE, NULL OR TRUE").unwrap();
    assert_eq!(row[0], Value::Null);
    assert_eq!(row[1], Value::Bool(false));
    assert_eq!(row[2], Value::Bool(true));
}

#[test]
fn like_and_between_edges() {
    let row = eval(
        "SELECT 'hello' LIKE 'h%o', 'hello' LIKE 'h_llo', 'hello' LIKE 'x%', 5 BETWEEN 1 AND 5",
    )
    .unwrap();
    assert_eq!(row[0], Value::Bool(true));
    assert_eq!(row[1], Value::Bool(true));
    assert_eq!(row[2], Value::Bool(false));
    assert_eq!(row[3], Value::Bool(true));
}
