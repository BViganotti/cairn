//! WAL record and checkpoint limits.

use std::sync::atomic::{AtomicU64, Ordering};

static CAIRN_TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

use cairn_wal::{Record, Wal};

#[test]
fn oversized_records_and_active_checkpoints_are_rejected() {
    assert!(Record::Insert {
        txn: 1,
        table: 1,
        tuple: vec![0u8; 5000]
    }
    .encode()
    .is_err());
    assert!(Record::Catalog {
        txn: 1,
        image: vec![0u8; 9000]
    }
    .encode()
    .is_err());
    assert!(Record::Insert {
        txn: 1,
        table: 1,
        tuple: vec![]
    }
    .encode()
    .is_err());

    let dir = std::env::temp_dir().join(format!(
        "cairn-wal-limits-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
            ^ (CAIRN_TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed) as u128)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let mut wal = Wal::open(dir.join("wal")).unwrap();
    assert!(wal.checkpoint(b"CAT1x", &[1, 2]).is_err());
    assert!(wal.checkpoint(&vec![0u8; 9000], &[]).is_err());
    assert!(wal.checkpoint(b"CAT1x", &[]).is_ok());
    std::fs::remove_dir_all(dir).ok();
}
