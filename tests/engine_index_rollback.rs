//! Index consistency after transaction rollback.

use std::sync::atomic::{AtomicU64, Ordering};

static CAIRN_TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

use cairn_exec::{Engine, EngineConfig, Session};
use cairn_txn::DbConfig;

fn engine(name: &str) -> (Engine, Session, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "cairn-index-rollback-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
            ^ (CAIRN_TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed) as u128)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let engine = Engine::open(EngineConfig {
        db: DbConfig {
            dir: dir.clone(),
            buffer_pages: 64,
            wal_sync: false,
        },
        max_rows: 10_000,
    })
    .unwrap();
    (engine, Session::new(1), dir)
}

fn run(e: &mut Engine, s: &mut Session, sql: &str) -> cairn_exec::QueryResult {
    e.execute(sql, s)
        .unwrap_or_else(|err| panic!("{sql}: {err}"))
}

#[test]
fn update_key_rollback_restores_unique_index() {
    let (mut e, mut s, dir) = engine("update");
    run(
        &mut e,
        &mut s,
        "CREATE TABLE t (id INT PRIMARY KEY, email TEXT)",
    );
    run(&mut e, &mut s, "CREATE UNIQUE INDEX t_email ON t (email)");
    run(
        &mut e,
        &mut s,
        "INSERT INTO t VALUES (1, 'a@example.com'), (2, 'b@example.com')",
    );
    run(&mut e, &mut s, "BEGIN");
    run(
        &mut e,
        &mut s,
        "UPDATE t SET id = 5, email = 'c@example.com' WHERE id = 1",
    );
    run(&mut e, &mut s, "ROLLBACK");

    let old = run(&mut e, &mut s, "SELECT email FROM t WHERE id = 1");
    assert_eq!(old.rows.len(), 1);
    assert_eq!(old.rows[0][0].as_text(), Some("a@example.com"));
    let gone = run(&mut e, &mut s, "SELECT email FROM t WHERE id = 5");
    assert!(gone.rows.is_empty());
    // The unique key from the rolled-back update must be reusable now.
    run(&mut e, &mut s, "INSERT INTO t VALUES (5, 'c@example.com')");
    let count = run(&mut e, &mut s, "SELECT count(*) FROM t");
    assert_eq!(count.rows[0][0].as_i64(), Some(3));
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn delete_releases_unique_key_for_reuse() {
    let (mut e, mut s, dir) = engine("delete");
    run(
        &mut e,
        &mut s,
        "CREATE TABLE t (id INT PRIMARY KEY, email TEXT)",
    );
    run(&mut e, &mut s, "CREATE UNIQUE INDEX t_email ON t (email)");
    run(&mut e, &mut s, "INSERT INTO t VALUES (1, 'x@example.com')");
    run(&mut e, &mut s, "DELETE FROM t WHERE id = 1");
    run(&mut e, &mut s, "INSERT INTO t VALUES (2, 'x@example.com')");
    let r = run(
        &mut e,
        &mut s,
        "SELECT id FROM t WHERE email = 'x@example.com'",
    );
    assert_eq!(r.rows[0][0].as_i64(), Some(2));
    std::fs::remove_dir_all(dir).ok();
}
