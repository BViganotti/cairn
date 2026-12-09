//! Recovery distinguishes committed, aborted, and loser transactions.

use std::sync::atomic::{AtomicU64, Ordering};

static CAIRN_TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

use cairn_pager::types::{Column, DataType, Row, Schema, Value};
use cairn_txn::{Database, DbConfig, Isolation};

#[test]
fn only_committed_rows_survive_a_crash() {
    let dir = std::env::temp_dir().join(format!(
        "cairn-recovery-abort-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
            ^ (CAIRN_TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed) as u128)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let config = DbConfig {
        dir: dir.clone(),
        buffer_pages: 16,
        wal_sync: true,
    };
    let schema = Schema::new(vec![
        Column::new("id", DataType::Int, false),
        Column::new("v", DataType::Text, true),
    ])
    .unwrap();
    let table_id;
    {
        let mut db = Database::open(config.clone()).unwrap();
        let t = db.create_table("t", schema).unwrap();
        table_id = t.id;
        let tx = db.begin(Isolation::Snapshot);
        db.insert_row(
            tx,
            table_id,
            &Row::new(vec![Value::Int(1), Value::Text("committed".into())]),
        )
        .unwrap();
        db.commit(tx).unwrap();
        let tx = db.begin(Isolation::Snapshot);
        db.insert_row(
            tx,
            table_id,
            &Row::new(vec![Value::Int(2), Value::Text("aborted".into())]),
        )
        .unwrap();
        db.rollback(tx).unwrap();
        let tx = db.begin(Isolation::Snapshot);
        db.insert_row(
            tx,
            table_id,
            &Row::new(vec![Value::Int(3), Value::Text("loser".into())]),
        )
        .unwrap();
        db.flush_pages_for_test().unwrap();
        // Simulated crash with a flushed loser.
    }
    let mut db = Database::open(config).unwrap();
    let snap = db.read_snapshot();
    let rows = db.scan_with_snapshot(&snap, table_id).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].row.values[0], Value::Int(1));
    assert!(db.recovery().undone_inserts >= 1);
    std::fs::remove_dir_all(dir).ok();
}
