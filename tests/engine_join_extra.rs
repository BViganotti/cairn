//! LEFT JOIN padding, NULL ordering, and non-equality joins.

use std::sync::atomic::{AtomicU64, Ordering};

static CAIRN_TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

use cairn_exec::{Engine, EngineConfig, Session};
use cairn_pager::types::Value;
use cairn_txn::DbConfig;

fn setup() -> (Engine, Session, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "cairn-join-extra-{}-{}",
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
        "CREATE TABLE u (id INT PRIMARY KEY, name TEXT)",
        "CREATE TABLE o (id INT PRIMARY KEY, uid INT, total INT)",
        "INSERT INTO u VALUES (1, 'a'), (2, 'b'), (3, 'c')",
        "INSERT INTO o VALUES (10, 1, 5), (11, 1, 7), (12, 2, 1)",
    ] {
        e.execute(sql, &mut s).unwrap();
    }
    (e, s, dir)
}

#[test]
fn left_join_pads_missing_right_rows() {
    let (mut e, mut s, dir) = setup();
    let r = e
        .execute(
            "SELECT u.id, o.total FROM u LEFT JOIN o ON o.uid = u.id ORDER BY u.id, o.id",
            &mut s,
        )
        .unwrap();
    assert_eq!(r.rows.len(), 4);
    assert_eq!(r.rows[0][1], Value::Int(5));
    assert_eq!(r.rows[1][1], Value::Int(7));
    assert_eq!(r.rows[2][1], Value::Int(1));
    assert_eq!(r.rows[3], vec![Value::Int(3), Value::Null]);
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn non_equality_join_and_null_ordering() {
    let (mut e, mut s, dir) = setup();
    let r = e
        .execute(
            "SELECT u.id, o.uid, o.id FROM u JOIN o ON o.uid < u.id ORDER BY u.id, o.id",
            &mut s,
        )
        .unwrap();
    assert!(r.rows.len() > 4);
    assert!(r
        .rows
        .iter()
        .all(|row| row[0].as_i64().unwrap() > row[1].as_i64().unwrap()));
    let r = e
        .execute("SELECT id FROM u ORDER BY id DESC NULLS LAST", &mut s)
        .unwrap();
    assert_eq!(r.rows[0][0], Value::Int(3));
    std::fs::remove_dir_all(dir).ok();
}
