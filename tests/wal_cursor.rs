//! WAL cursor, checkpoint lookup, and zero-tail repair.

use std::sync::atomic::{AtomicU64, Ordering};

static CAIRN_TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

use cairn_wal::{Record, Wal};

fn temp(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!(
        "cairn-wal-extra-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
            ^ (CAIRN_TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed) as u128)
    ));
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn read_from_filters_by_lsn_and_finds_checkpoint() {
    let dir = temp("cursor");
    let path = dir.join("wal");
    let mut wal = Wal::open_with_threshold(&path, 1 << 30).unwrap();
    for i in 0..20 {
        wal.append(&Record::Begin { txn: i }).unwrap();
        wal.commit(i).unwrap();
    }
    let all = wal.read_all().unwrap();
    let pivot = all[all.len() / 2].lsn;
    let tail = wal.read_from(pivot).unwrap();
    assert!(tail.iter().all(|e| e.lsn >= pivot));
    assert_eq!(tail.len(), all.len() - all.len() / 2);
    assert!(wal.last_checkpoint().unwrap().is_none());
    let lsn = wal.checkpoint(b"CAT1x", &[]).unwrap();
    let cp = wal.last_checkpoint().unwrap().unwrap();
    assert_eq!(cp.lsn, lsn);
    assert!(matches!(cp.record, Record::Checkpoint { .. }));
    assert!(wal.read_from(lsn).unwrap().len() == 1);
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn zero_filled_tail_is_truncated() {
    let dir = temp("zero-tail");
    let path = dir.join("wal");
    {
        let mut wal = Wal::open(&path).unwrap();
        wal.append(&Record::Begin { txn: 1 }).unwrap();
        wal.commit(1).unwrap();
    }
    let before = std::fs::metadata(&path).unwrap().len();
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    f.write_all(&[0u8; 64]).unwrap();
    drop(f);
    let wal = Wal::open(&path).unwrap();
    assert_eq!(wal.read_all().unwrap().len(), 2);
    assert_eq!(std::fs::metadata(&path).unwrap().len(), before);
    std::fs::remove_dir_all(dir).ok();
}
