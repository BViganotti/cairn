//! Parser edge cases exercised through the engine.

use std::sync::atomic::{AtomicU64, Ordering};

static CAIRN_TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

use cairn_exec::{Engine, EngineConfig, Session};
use cairn_pager::types::Value;
use cairn_txn::DbConfig;

fn run(sql: &str) -> Vec<Vec<Value>> {
    let dir = std::env::temp_dir().join(format!(
        "cairn-parser-extra-{}-{}",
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
    let r = e
        .execute(sql, &mut s)
        .unwrap_or_else(|err| panic!("{sql}: {err}"));
    std::fs::remove_dir_all(dir).ok();
    r.rows
}

#[test]
fn arithmetic_precedence_and_boolean_logic() {
    let rows = run("SELECT 1 + 2 * 3, (1 + 2) * 3, 7 / 2, 7 % 2, NOT FALSE AND TRUE");
    assert_eq!(rows[0][0], Value::Int(7));
    assert_eq!(rows[0][1], Value::Int(9));
    assert_eq!(rows[0][2], Value::Int(3));
    assert_eq!(rows[0][3], Value::Int(1));
    assert_eq!(rows[0][4], Value::Bool(true));
}

#[test]
fn literals_lists_and_null_predicates() {
    let rows = run(
        "SELECT 2 BETWEEN 1 AND 3, 4 NOT BETWEEN 1 AND 3, 2 IN (1,2,3), 4 NOT IN (1,2,3), NULL IS NULL, 1 IS NOT NULL, 'ab' LIKE 'a%', 'ab' NOT LIKE 'b%'",
    );
    assert_eq!(
        rows[0],
        vec![
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
        ]
    );
}

#[test]
fn parses_multiple_joins_aliases_and_limit_offset() {
    let stmt = cairn_sql::parse_sql(
        "SELECT u.id, upper(u.name) AS n, o.id FROM users u JOIN orders o ON o.uid = u.id LEFT JOIN x x ON x.uid = o.id ORDER BY o.id LIMIT 2 OFFSET 1",
    )
    .unwrap();
    let cairn_sql::Statement::Select(s) = stmt else {
        panic!()
    };
    assert_eq!(s.from.len(), 3);
    assert_eq!(s.limit, Some(2));
    assert_eq!(s.offset, 1);
    assert_eq!(s.items.len(), 3);
}

#[test]
fn quoted_identifiers_and_case_insensitive_keywords() {
    let rows = run("SeLeCt 1 AS \"Y\" ;");
    assert_eq!(rows[0][0], Value::Int(1));
}
