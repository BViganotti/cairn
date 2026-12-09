//! Secondary-index maintenance across UPDATEs that change indexed columns.

use std::sync::atomic::{AtomicU64, Ordering};

static CAIRN_TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

use cairn_exec::{Engine, EngineConfig, Session};
use cairn_txn::DbConfig;

#[test]
fn update_moves_secondary_index_entries() {
    let dir = std::env::temp_dir().join(format!(
        "cairn-index-update-{}-{}",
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
    e.execute("CREATE TABLE t (id INT PRIMARY KEY, v INT)", &mut s)
        .unwrap();
    e.execute("CREATE INDEX t_v ON t (v)", &mut s).unwrap();
    e.execute("INSERT INTO t VALUES (1, 10), (2, 10), (3, 20)", &mut s)
        .unwrap();
    e.execute("UPDATE t SET v = 30 WHERE id = 1", &mut s)
        .unwrap();
    let old = e
        .execute("SELECT count(*) FROM t WHERE v = 10", &mut s)
        .unwrap();
    assert_eq!(old.rows[0][0].as_i64(), Some(1));
    let new = e.execute("SELECT id FROM t WHERE v = 30", &mut s).unwrap();
    assert_eq!(new.rows.len(), 1);
    assert_eq!(new.rows[0][0].as_i64(), Some(1));
    // Change the primary key as well.
    e.execute("UPDATE t SET id = 9 WHERE id = 2", &mut s)
        .unwrap();
    let moved = e.execute("SELECT v FROM t WHERE id = 9", &mut s).unwrap();
    assert_eq!(moved.rows[0][0].as_i64(), Some(10));
    let gone = e.execute("SELECT v FROM t WHERE id = 2", &mut s).unwrap();
    assert!(gone.rows.is_empty());
    e.execute("DELETE FROM t WHERE id = 3", &mut s).unwrap();
    let deleted = e
        .execute("SELECT count(*) FROM t WHERE v = 20", &mut s)
        .unwrap();
    assert_eq!(deleted.rows[0][0].as_i64(), Some(0));
    std::fs::remove_dir_all(dir).ok();
}
