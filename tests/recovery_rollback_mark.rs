//! A rolled-back update must not leave a mark or duplicate version after reopen.

use std::sync::atomic::{AtomicU64, Ordering};

static CAIRN_TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

use cairn_pager::types::{Column, DataType, Row, Schema, Value};
use cairn_txn::{Database, DbConfig, Isolation};

#[test]
fn rollback_mark_is_not_resurrected_by_recovery() {
    let dir = std::env::temp_dir().join(format!(
        "cairn-recovery-mark-{}-{}",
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
    let row_id;
    {
        let mut db = Database::open(config.clone()).unwrap();
        let t = db.create_table("t", schema).unwrap();
        table_id = t.id;
        let tx = db.begin(Isolation::Snapshot);
        row_id = db
            .insert_row(
                tx,
                table_id,
                &Row::new(vec![Value::Int(1), Value::Text("old".into())]),
            )
            .unwrap();
        db.commit(tx).unwrap();
        let tx = db.begin(Isolation::Snapshot);
        db.update_row(
            tx,
            table_id,
            row_id,
            &Row::new(vec![Value::Int(1), Value::Text("rolled-back".into())]),
        )
        .unwrap();
        db.rollback(tx).unwrap();
        db.flush_pages_for_test().unwrap();
    }
    let mut db = Database::open(config).unwrap();
    let snap = db.read_snapshot();
    let rows = db.scan_with_snapshot(&snap, table_id).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].row.values[1], Value::Text("old".into()));
    assert_eq!(db.recovery().losers, 0);
    std::fs::remove_dir_all(dir).ok();
}
