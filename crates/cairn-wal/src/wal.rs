//! Write-ahead log with checksummed frames, monotonic LSNs, explicit fsync,
//! and atomic checkpoint compaction.
//!
//! File layout: a 32-byte header followed by frames. Each frame is
//! `[body_len u32][body_crc u32][body]`. The LSN of a record is the byte offset
//! of its frame. A torn frame at the tail is repaired by truncating to the last
//! valid frame; corruption in the middle is reported, never silently skipped.

use crate::record::{Record, MAX_CATALOG_IMAGE, MAX_TUPLE_BYTES};
use cairn_pager::checksum::crc32c;
use cairn_pager::error::{Error, Result};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

pub const MAGIC: &[u8; 8] = b"CAIRNW01";
pub const HEADER_LEN: u64 = 32;
pub const FRAME_OVERHEAD: u64 = 8;
pub const MAX_BODY: usize = 1024 * 1024;
pub const DEFAULT_COMPACT_THRESHOLD: u64 = 4 * 1024 * 1024;
const MAX_RECORDS: usize = 10_000_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalEntry {
    pub lsn: u64,
    pub record: Record,
    pub frame_len: u64,
}

#[derive(Debug, Clone, Default)]
pub struct WalStats {
    pub size: u64,
    pub records: u64,
    pub synced_lsn: u64,
    pub last_lsn: u64,
    pub compactions: u64,
}

pub struct Wal {
    path: PathBuf,
    file: File,
    next_lsn: u64,
    records: u64,
    synced_lsn: u64,
    compact_threshold: u64,
    compactions: u64,
}

impl Wal {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with_threshold(path, DEFAULT_COMPACT_THRESHOLD)
    }

    pub fn open_with_threshold(path: impl AsRef<Path>, compact_threshold: u64) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .open(&path)?;
        let len = file.metadata()?.len();
        if len == 0 {
            let header = make_header();
            file.write_all(&header)?;
            file.sync_all()?;
        }
        let mut wal = Wal {
            path,
            file,
            next_lsn: HEADER_LEN,
            records: 0,
            synced_lsn: HEADER_LEN,
            compact_threshold,
            compactions: 0,
        };
        let repaired = wal.scan_and_repair()?;
        if repaired {
            // The scan already rewrote the file and synced it.
        }
        wal.synced_lsn = wal.next_lsn;
        Ok(wal)
    }

    fn scan_and_repair(&mut self) -> Result<bool> {
        let mut bytes = Vec::new();
        self.file.seek(SeekFrom::Start(0))?;
        self.file.read_to_end(&mut bytes)?;
        if bytes.len() < HEADER_LEN as usize {
            return Err(Error::corrupt("WAL header truncated"));
        }
        validate_header(&bytes[..HEADER_LEN as usize])?;
        let mut pos = HEADER_LEN as usize;
        let mut records = 0u64;
        let mut repaired = false;
        while pos < bytes.len() {
            if bytes.len() - pos < FRAME_OVERHEAD as usize {
                repaired = true;
                break;
            }
            let mut lenb = [0u8; 4];
            lenb.copy_from_slice(&bytes[pos..pos + 4]);
            let body_len = u32::from_le_bytes(lenb) as usize;
            let mut crcb = [0u8; 4];
            crcb.copy_from_slice(&bytes[pos + 4..pos + 8]);
            let want = u32::from_le_bytes(crcb);
            if body_len == 0 || body_len > MAX_BODY {
                // A zero tail can be left by a preallocated file. Anything
                // nonzero in the middle is corruption.
                if body_len == 0 && bytes[pos..].iter().all(|b| *b == 0) {
                    repaired = true;
                    break;
                }
                return Err(Error::corrupt(format!(
                    "invalid WAL frame length at offset {pos}"
                )));
            }
            let frame_end = pos + FRAME_OVERHEAD as usize + body_len;
            if frame_end > bytes.len() {
                repaired = true;
                break;
            }
            let body = &bytes[pos + 8..frame_end];
            let got = crc32c(body);
            if got != want {
                let is_tail = frame_end == bytes.len();
                if is_tail {
                    repaired = true;
                    break;
                }
                return Err(Error::corrupt(format!(
                    "WAL checksum mismatch at offset {pos}"
                )));
            }
            // Validate structure, not just the checksum.
            let _ = Record::decode(body)?;
            records += 1;
            pos = frame_end;
            if records > MAX_RECORDS as u64 {
                return Err(Error::corrupt("WAL has too many records"));
            }
        }
        self.next_lsn = pos as u64;
        self.records = records;
        if repaired && pos < bytes.len() {
            self.file.set_len(pos as u64)?;
            self.file.sync_all()?;
        }
        Ok(repaired)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Append a record and return its LSN. This does not fsync.
    pub fn append(&mut self, record: &Record) -> Result<u64> {
        let body = record.encode()?;
        if body.len() > MAX_BODY {
            return Err(Error::limit("WAL record exceeds maximum body size"));
        }
        let lsn = self.next_lsn;
        let frame_len = FRAME_OVERHEAD + body.len() as u64;
        self.file.seek(SeekFrom::End(0))?;
        self.file.write_all(&(body.len() as u32).to_le_bytes())?;
        self.file.write_all(&crc32c(&body).to_le_bytes())?;
        self.file.write_all(&body)?;
        self.next_lsn += frame_len;
        self.records += 1;
        Ok(lsn)
    }

    /// The durability point. Committed transactions call this before returning.
    pub fn sync(&mut self) -> Result<()> {
        self.file.sync_data()?;
        self.synced_lsn = self.next_lsn;
        Ok(())
    }

    /// Append a commit and fsync in one step.
    pub fn commit(&mut self, txn: u64) -> Result<u64> {
        let lsn = self.append(&Record::Commit { txn })?;
        self.sync()?;
        Ok(lsn)
    }

    pub fn read_all(&self) -> Result<Vec<WalEntry>> {
        let mut f = File::open(&self.path)?;
        let mut bytes = Vec::new();
        f.read_to_end(&mut bytes)?;
        if bytes.len() < HEADER_LEN as usize {
            return Err(Error::corrupt("WAL header truncated"));
        }
        validate_header(&bytes[..HEADER_LEN as usize])?;
        let mut out = Vec::new();
        let mut pos = HEADER_LEN as usize;
        while pos < bytes.len() {
            if bytes.len() - pos < FRAME_OVERHEAD as usize {
                break;
            }
            let body_len =
                u32::from_le_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
                    as usize;
            if body_len == 0 || body_len > MAX_BODY {
                break;
            }
            let want = u32::from_le_bytes([
                bytes[pos + 4],
                bytes[pos + 5],
                bytes[pos + 6],
                bytes[pos + 7],
            ]);
            let frame_end = pos + FRAME_OVERHEAD as usize + body_len;
            if frame_end > bytes.len() {
                break;
            }
            let body = &bytes[pos + 8..frame_end];
            if crc32c(body) != want {
                return Err(Error::corrupt(format!(
                    "WAL checksum mismatch at offset {pos}"
                )));
            }
            let record = Record::decode(body)?;
            out.push(WalEntry {
                lsn: pos as u64,
                record,
                frame_len: frame_len(body_len),
            });
            pos = frame_end;
            if out.len() > MAX_RECORDS {
                return Err(Error::corrupt("WAL has too many records"));
            }
        }
        Ok(out)
    }

    /// Read records at or after `lsn`.
    pub fn read_from(&self, lsn: u64) -> Result<Vec<WalEntry>> {
        Ok(self
            .read_all()?
            .into_iter()
            .filter(|e| e.lsn >= lsn)
            .collect())
    }

    pub fn last_checkpoint(&self) -> Result<Option<WalEntry>> {
        Ok(self
            .read_all()?
            .into_iter()
            .filter(|e| matches!(e.record, Record::Checkpoint { .. }))
            .last())
    }

    /// Append a checkpoint and fsync. If the log exceeds the compaction
    /// threshold, atomically rewrite it so the checkpoint is the first frame.
    pub fn checkpoint(&mut self, catalog: &[u8], active: &[u64]) -> Result<u64> {
        if catalog.len() > MAX_CATALOG_IMAGE {
            return Err(Error::limit("catalog image too large for checkpoint"));
        }
        if !active.is_empty() {
            return Err(Error::invalid(
                "checkpoints require no active transactions (documented limitation)",
            ));
        }
        let record = Record::Checkpoint {
            catalog: catalog.to_vec(),
            active: active.to_vec(),
        };
        let lsn = self.append(&record)?;
        self.sync()?;
        if self.next_lsn > self.compact_threshold {
            self.compact(&record)?;
        }
        Ok(lsn)
    }

    fn compact(&mut self, checkpoint: &Record) -> Result<()> {
        let tmp = self.path.with_extension("wal.tmp");
        let body = checkpoint.encode()?;
        {
            let mut f = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&tmp)?;
            f.write_all(&make_header())?;
            f.write_all(&(body.len() as u32).to_le_bytes())?;
            f.write_all(&crc32c(&body).to_le_bytes())?;
            f.write_all(&body)?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, &self.path)?;
        if let Some(dir) = self.path.parent() {
            if let Ok(d) = File::open(dir) {
                let _ = d.sync_all();
            }
        }
        self.file = OpenOptions::new()
            .read(true)
            .write(true)
            .append(true)
            .open(&self.path)?;
        self.next_lsn = HEADER_LEN + FRAME_OVERHEAD + body.len() as u64;
        self.records = 1;
        self.synced_lsn = self.next_lsn;
        self.compactions += 1;
        Ok(())
    }

    pub fn stats(&self) -> WalStats {
        WalStats {
            size: self.next_lsn,
            records: self.records,
            synced_lsn: self.synced_lsn,
            last_lsn: self.next_lsn.saturating_sub(1),
            compactions: self.compactions,
        }
    }

    pub fn is_synced(&self) -> bool {
        self.synced_lsn == self.next_lsn
    }

    pub fn set_compact_threshold(&mut self, n: u64) {
        self.compact_threshold = n.max(1024);
    }

    pub fn record_count(&self) -> u64 {
        self.records
    }

    pub fn max_tuple_bytes() -> usize {
        MAX_TUPLE_BYTES
    }
}

fn frame_len(body_len: usize) -> u64 {
    FRAME_OVERHEAD + body_len as u64
}

fn make_header() -> [u8; HEADER_LEN as usize] {
    let mut h = [0u8; HEADER_LEN as usize];
    h[0..8].copy_from_slice(MAGIC);
    h[8..12].copy_from_slice(&1u32.to_le_bytes());
    h[12..16].copy_from_slice(&4096u32.to_le_bytes());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    h[16..24].copy_from_slice(&now.to_le_bytes());
    h
}

fn validate_header(h: &[u8]) -> Result<()> {
    if h.len() < HEADER_LEN as usize {
        return Err(Error::corrupt("WAL header truncated"));
    }
    if &h[0..8] != MAGIC {
        return Err(Error::corrupt("bad WAL magic"));
    }
    let version = u32::from_le_bytes([h[8], h[9], h[10], h[11]]);
    if version != 1 {
        return Err(Error::corrupt(format!("unsupported WAL version {version}")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "cairn-wal-{}-{}-{}",
            name,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn append_sync_reopen() {
        let dir = temp("append");
        let path = dir.join("wal");
        let mut wal = Wal::open(&path).unwrap();
        wal.append(&Record::Begin { txn: 1 }).unwrap();
        wal.append(&Record::Insert {
            txn: 1,
            table: 1,
            tuple: vec![1, 2, 3],
        })
        .unwrap();
        let commit_lsn = wal.commit(1).unwrap();
        assert!(commit_lsn > HEADER_LEN);
        assert!(wal.is_synced());
        drop(wal);
        let wal = Wal::open(&path).unwrap();
        let entries = wal.read_all().unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[2].record, Record::Commit { txn: 1 });
        assert!(entries.windows(2).all(|w| w[0].lsn < w[1].lsn));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn torn_tail_is_repaired() {
        let dir = temp("torn");
        let path = dir.join("wal");
        {
            let mut wal = Wal::open(&path).unwrap();
            wal.append(&Record::Begin { txn: 1 }).unwrap();
            wal.commit(1).unwrap();
        }
        let before = std::fs::metadata(&path).unwrap().len();
        let mut f = OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(&[10, 0, 0, 0, 1, 2]).unwrap();
        drop(f);
        let wal = Wal::open(&path).unwrap();
        assert_eq!(wal.read_all().unwrap().len(), 2);
        assert!(std::fs::metadata(&path).unwrap().len() < before + 6);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn middle_corruption_is_an_error() {
        let dir = temp("corrupt");
        let path = dir.join("wal");
        {
            let mut wal = Wal::open(&path).unwrap();
            wal.append(&Record::Begin { txn: 1 }).unwrap();
            wal.append(&Record::Mark {
                txn: 1,
                table: 1,
                row_id: 1,
                xmin: 1,
                xmax: 2,
            })
            .unwrap();
            wal.commit(1).unwrap();
        }
        let mut bytes = std::fs::read(&path).unwrap();
        // Flip a byte in the first frame's body (not the final frame).
        bytes[HEADER_LEN as usize + 8 + 1] ^= 0xff;
        std::fs::write(&path, &bytes).unwrap();
        let err = match Wal::open(&path) {
            Ok(_) => panic!("expected corruption"),
            Err(e) => e,
        };
        assert!(matches!(err, Error::Corrupt(_)));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn checkpoint_compacts_and_keeps_catalog() {
        let dir = temp("checkpoint");
        let path = dir.join("wal");
        let mut wal = Wal::open_with_threshold(&path, 1024).unwrap();
        for i in 0..50 {
            wal.append(&Record::Begin { txn: i }).unwrap();
            wal.commit(i).unwrap();
        }
        let catalog = b"CAT1fake".to_vec();
        wal.checkpoint(&catalog, &[]).unwrap();
        assert!(wal.stats().compactions >= 1);
        let entries = wal.read_all().unwrap();
        assert_eq!(entries.len(), 1);
        match &entries[0].record {
            Record::Checkpoint { catalog: c, active } => {
                assert_eq!(c, &catalog);
                assert!(active.is_empty());
            }
            other => panic!("expected checkpoint, got {other:?}"),
        }
        assert_eq!(entries[0].lsn, HEADER_LEN);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn active_checkpoint_is_rejected() {
        let dir = temp("active");
        let path = dir.join("wal");
        let mut wal = Wal::open(&path).unwrap();
        assert!(wal.checkpoint(b"x", &[1]).is_err());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn record_count_and_stats() {
        let dir = temp("stats");
        let path = dir.join("wal");
        let mut wal = Wal::open(&path).unwrap();
        for i in 0..10 {
            wal.append(&Record::Begin { txn: i }).unwrap();
        }
        assert_eq!(wal.record_count(), 10);
        let s = wal.stats();
        assert!(s.size > HEADER_LEN);
        assert!(!wal.is_synced());
        wal.sync().unwrap();
        assert!(wal.is_synced());
        std::fs::remove_dir_all(dir).ok();
    }
}
