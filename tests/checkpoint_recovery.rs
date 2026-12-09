//! Recovery across a checkpoint boundary.

use std::sync::atomic::{AtomicU64, Ordering};

static CAIRN_TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

use cairn_pager::types::{Column, DataType, Row, Schema, Value};
use cairn_txn::{Database, DbConfig, Isolation};

#[test]
fn checkpoint_then_commit_then_crash_recovers_both_sides() {
    let dir = std::env::temp_dir().join(format!(
        "cairn-checkpoint-recovery-{}-{}",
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
        buffer_pages: 32,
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
        for i in 0..10 {
            let row = Row::new(vec![Value::Int(i), Value::Text(format!("before-{i}"))]);
            db.insert_row(tx, table_id, &row).unwrap();
        }
        db.commit(tx).unwrap();
        let cp = db.checkpoint().unwrap();
        assert!(cp.lsn > 0);
        let tx = db.begin(Isolation::Snapshot);
        for i in 10..20 {
            let row = Row::new(vec![Value::Int(i), Value::Text(format!("after-{i}"))]);
            db.insert_row(tx, table_id, &row).unwrap();
        }
        db.commit(tx).unwrap();
        // Simulated crash: no close, no checkpoint.
    }
    let mut db = Database::open(config).unwrap();
    let report = db.recovery().clone();
    assert!(report.recovered);
    assert!(report.checkpoint_lsn.is_some());
    assert_eq!(report.redone_inserts, 10);
    let snap = db.read_snapshot();
    let rows = db.scan_with_snapshot(&snap, table_id).unwrap();
    assert_eq!(rows.len(), 20);
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn committed_update_replays_as_a_single_logical_row() {
    let dir = std::env::temp_dir().join(format!(
        "cairn-update-recovery-{}-{}",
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
        buffer_pages: 32,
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
        let row = Row::new(vec![Value::Int(1), Value::Text("old".into())]);
        let row_id = db.insert_row(tx, table_id, &row).unwrap();
        db.commit(tx).unwrap();
        let tx = db.begin(Isolation::Snapshot);
        let new_row = Row::new(vec![Value::Int(1), Value::Text("new".into())]);
        assert!(db.update_row(tx, table_id, row_id, &new_row).unwrap());
        db.commit(tx).unwrap();
    }
    let mut db = Database::open(config).unwrap();
    let snap = db.read_snapshot();
    let rows = db.scan_with_snapshot(&snap, table_id).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].row.values[1], Value::Text("new".into()));
    std::fs::remove_dir_all(dir).ok();
}
