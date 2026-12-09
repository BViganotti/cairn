//! Numeric arithmetic, coercion, and overflow behavior.

use std::sync::atomic::{AtomicU64, Ordering};

static CAIRN_TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

use cairn_exec::{Engine, EngineConfig, Session};
use cairn_pager::types::Value;
use cairn_txn::DbConfig;

fn eval(sql: &str) -> Result<Vec<Value>, String> {
    let dir = std::env::temp_dir().join(format!(
        "cairn-float-{}-{}",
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
fn int_float_arithmetic_and_overflow() {
    let row = eval("SELECT 7 / 2, 7.0 / 2, 2 + 3.5, -5, 5 % 3").unwrap();
    assert_eq!(row[0], Value::Int(3));
    assert_eq!(row[1], Value::Float(3.5));
    assert_eq!(row[2], Value::Float(5.5));
    assert_eq!(row[3], Value::Int(-5));
    assert_eq!(row[4], Value::Int(2));
    assert!(eval("SELECT 9223372036854775807 + 1")
        .unwrap_err()
        .contains("overflow"));
    assert!(eval("SELECT 1 % 0")
        .unwrap_err()
        .contains("division by zero"));
    assert!(eval("SELECT 'x' + 1").unwrap_err().contains("numeric"));
}
