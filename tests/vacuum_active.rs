//! Vacuum and checkpoint require a quiescent database.

use std::sync::atomic::{AtomicU64, Ordering};

static CAIRN_TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

use cairn_exec::{Engine, EngineConfig, Session};
use cairn_txn::DbConfig;

#[test]
fn vacuum_and_checkpoint_reject_active_transactions() {
    let dir = std::env::temp_dir().join(format!(
        "cairn-vacuum-active-{}-{}",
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
    let mut writer = Session::new(1);
    let mut other = Session::new(2);
    e.execute("CREATE TABLE t (id INT PRIMARY KEY)", &mut writer)
        .unwrap();
    e.execute("BEGIN", &mut writer).unwrap();
    e.execute("INSERT INTO t VALUES (1)", &mut writer).unwrap();
    assert!(e.execute("VACUUM", &mut other).is_err());
    assert!(e.execute("CHECKPOINT", &mut other).is_err());
    e.execute("COMMIT", &mut writer).unwrap();
    e.execute("VACUUM", &mut other).unwrap();
    e.execute("CHECKPOINT", &mut other).unwrap();
    std::fs::remove_dir_all(dir).ok();
}
