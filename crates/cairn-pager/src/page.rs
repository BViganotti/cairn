//! 4 KB slotted page format.
//!
//! ```text
//! +--------------------------------------------------------------+
//! | header (40) | slots (4 bytes each) ->      <- records (grow down) |
//! +--------------------------------------------------------------+
//! ```
//!
//! Every page is checksummed before it reaches the disk and verified when it
//! is read back. Header fields are little-endian.

use crate::checksum::crc32c;
use crate::error::{Error, Result};

pub const PAGE_SIZE: usize = 4096;
pub const HEADER_SIZE: usize = 40;
pub const SLOT_SIZE: usize = 4;
pub const MAX_RECORD_SIZE: usize = PAGE_SIZE - HEADER_SIZE - SLOT_SIZE;

pub const PAGE_META: u8 = 1;
pub const PAGE_CATALOG: u8 = 2;
pub const PAGE_HEAP: u8 = 3;
pub const PAGE_BTREE: u8 = 4;
pub const PAGE_FREELIST: u8 = 5;

const CRC_START: usize = 16;
const CRC_END: usize = 20;

#[derive(Debug, Clone)]
pub struct Page {
    data: Vec<u8>,
}

impl Page {
    pub fn new(id: u64, page_type: u8) -> Self {
        let mut data = vec![0u8; PAGE_SIZE];
        data[0..8].copy_from_slice(&id.to_le_bytes());
        data[20] = page_type;
        data[22..24].copy_from_slice(&0u16.to_le_bytes());
        data[24..26].copy_from_slice(&(HEADER_SIZE as u16).to_le_bytes());
        data[26..28].copy_from_slice(&(PAGE_SIZE as u16).to_le_bytes());
        let mut p = Page { data };
        p.seal();
        p
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        if bytes.len() != PAGE_SIZE {
            return Err(Error::corrupt(format!("page must be {PAGE_SIZE} bytes")));
        }
        let page = Page {
            data: bytes.to_vec(),
        };
        page.verify()?;
        Ok(page)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.data
    }

    pub fn into_bytes(mut self) -> Vec<u8> {
        self.seal();
        self.data
    }

    pub fn copy_sealed(&self) -> Vec<u8> {
        let mut data = self.data.clone();
        data[CRC_START..CRC_END].fill(0);
        let crc = crc32c(&data);
        data[CRC_START..CRC_END].copy_from_slice(&crc.to_le_bytes());
        data
    }

    pub fn id(&self) -> u64 {
        read_u64(&self.data, 0)
    }

    pub fn lsn(&self) -> u64 {
        read_u64(&self.data, 8)
    }

    pub fn set_lsn(&mut self, lsn: u64) {
        self.data[8..16].copy_from_slice(&lsn.to_le_bytes());
    }

    pub fn page_type(&self) -> u8 {
        self.data[20]
    }

    pub fn set_page_type(&mut self, t: u8) {
        self.data[20] = t;
    }

    pub fn flags(&self) -> u8 {
        self.data[21]
    }

    pub fn set_flags(&mut self, f: u8) {
        self.data[21] = f;
    }

    pub fn slot_count(&self) -> u16 {
        read_u16(&self.data, 22)
    }

    pub fn free_start(&self) -> u16 {
        read_u16(&self.data, 24)
    }

    pub fn free_end(&self) -> u16 {
        read_u16(&self.data, 26)
    }

    /// Owning table id for heap/btree pages (0 when unused). Stored in the
    /// reserved header word at offset 28.
    pub fn table_tag(&self) -> u32 {
        u32::from_le_bytes([self.data[28], self.data[29], self.data[30], self.data[31]])
    }

    pub fn set_table_tag(&mut self, tag: u32) {
        self.data[28..32].copy_from_slice(&tag.to_le_bytes());
    }

    pub fn next_page(&self) -> u64 {
        read_u64(&self.data, 32)
    }

    pub fn set_next_page(&mut self, id: u64) {
        self.data[32..40].copy_from_slice(&id.to_le_bytes());
    }

    /// Bytes available for one more record (slot overhead included).
    pub fn free_space(&self) -> usize {
        let fs = self.free_start() as usize;
        let fe = self.free_end() as usize;
        if fe <= fs + SLOT_SIZE {
            0
        } else {
            fe - fs - SLOT_SIZE
        }
    }

    /// Total bytes used by live records and slots. Useful for the inspector.
    pub fn used_bytes(&self) -> usize {
        let mut total = HEADER_SIZE + self.slot_count() as usize * SLOT_SIZE;
        for slot in 0..self.slot_count() {
            if let Some(r) = self.get_record(slot) {
                total += r.len();
            }
        }
        total
    }

    pub fn insert_record(&mut self, record: &[u8]) -> Result<u16> {
        if record.is_empty() {
            return Err(Error::invalid("cannot insert an empty record"));
        }
        if record.len() > MAX_RECORD_SIZE {
            return Err(Error::limit("record too large for page"));
        }
        let fs = self.free_start() as usize;
        let fe = self.free_end() as usize;
        if fe < fs + SLOT_SIZE || fe - fs - SLOT_SIZE < record.len() {
            return Err(Error::full("page has insufficient free space"));
        }
        let count = self.slot_count() as usize;
        if count >= u16::MAX as usize {
            return Err(Error::limit("too many slots on page"));
        }
        let new_end = fe - record.len();
        self.data[new_end..fe].copy_from_slice(record);
        self.data[fs..fs + 2].copy_from_slice(&(new_end as u16).to_le_bytes());
        self.data[fs + 2..fs + 4].copy_from_slice(&(record.len() as u16).to_le_bytes());
        self.data[22..24].copy_from_slice(&((count + 1) as u16).to_le_bytes());
        self.data[24..26].copy_from_slice(&((fs + SLOT_SIZE) as u16).to_le_bytes());
        self.data[26..28].copy_from_slice(&(new_end as u16).to_le_bytes());
        self.seal();
        Ok(count as u16)
    }

    pub fn get_record(&self, slot: u16) -> Option<&[u8]> {
        let (off, len) = self.slot_raw(slot)?;
        if len == 0 {
            return None;
        }
        let end = off.checked_add(len)?;
        if end > PAGE_SIZE {
            return None;
        }
        Some(&self.data[off..end])
    }

    pub fn get_record_mut(&mut self, slot: u16) -> Option<&mut [u8]> {
        let (off, len) = self.slot_raw(slot)?;
        if len == 0 {
            return None;
        }
        let end = off.checked_add(len)?;
        if end > PAGE_SIZE {
            return None;
        }
        Some(&mut self.data[off..end])
    }

    fn slot_raw(&self, slot: u16) -> Option<(usize, usize)> {
        if slot >= self.slot_count() {
            return None;
        }
        let base = HEADER_SIZE + slot as usize * SLOT_SIZE;
        if base + SLOT_SIZE > PAGE_SIZE {
            return None;
        }
        let off = read_u16(&self.data, base) as usize;
        let len = read_u16(&self.data, base + 2) as usize;
        if len == 0 {
            return Some((off, 0));
        }
        if off < HEADER_SIZE || off >= PAGE_SIZE || len > PAGE_SIZE - off {
            return None;
        }
        Some((off, len))
    }

    pub fn delete_record(&mut self, slot: u16) -> Result<()> {
        if slot >= self.slot_count() {
            return Err(Error::not_found("slot does not exist"));
        }
        let base = HEADER_SIZE + slot as usize * SLOT_SIZE;
        self.data[base + 2..base + 4].copy_from_slice(&0u16.to_le_bytes());
        self.seal();
        Ok(())
    }

    /// Replace a record in place. The new record must not be larger than the
    /// old one; callers that need to grow a tuple delete and re-insert it.
    pub fn update_record(&mut self, slot: u16, record: &[u8]) -> Result<()> {
        let (off, len) = self
            .slot_raw(slot)
            .ok_or_else(|| Error::not_found("slot does not exist"))?;
        if len == 0 {
            return Err(Error::not_found("slot is deleted"));
        }
        if record.len() > len {
            return Err(Error::full("replacement record is larger than the old one"));
        }
        self.data[off..off + record.len()].copy_from_slice(record);
        let base = HEADER_SIZE + slot as usize * SLOT_SIZE;
        self.data[base + 2..base + 4].copy_from_slice(&(record.len() as u16).to_le_bytes());
        self.seal();
        Ok(())
    }

    pub fn live_count(&self) -> usize {
        (0..self.slot_count())
            .filter(|&s| self.get_record(s).is_some())
            .count()
    }

    /// Repack live records and drop deleted slots. Slot ids are reassigned
    /// densely; callers must never retain a slot id across compaction.
    pub fn compact(&mut self) -> Result<()> {
        let mut live: Vec<Vec<u8>> = Vec::new();
        for slot in 0..self.slot_count() {
            if let Some(r) = self.get_record(slot) {
                live.push(r.to_vec());
            }
        }
        let id = self.id();
        let ty = self.page_type();
        let lsn = self.lsn();
        let flags = self.flags();
        let next = self.next_page();
        let tag = self.table_tag();
        let mut fresh = Page::new(id, ty);
        fresh.set_lsn(lsn);
        fresh.set_flags(flags);
        fresh.set_next_page(next);
        fresh.set_table_tag(tag);
        for bytes in live {
            fresh.insert_record(&bytes)?;
        }
        self.data = fresh.data;
        self.seal();
        Ok(())
    }

    /// Rebuild a page from scratch while keeping identity and linkage. Used by
    /// vacuum.
    pub fn rebuild(&mut self, page_type: u8) -> Result<()> {
        let id = self.id();
        let lsn = self.lsn();
        let tag = self.table_tag();
        let next = self.next_page();
        self.data = Page::new(id, page_type).data;
        self.set_lsn(lsn);
        self.set_table_tag(tag);
        self.set_next_page(next);
        self.seal();
        Ok(())
    }

    fn seal(&mut self) {
        self.data[CRC_START..CRC_END].fill(0);
        let crc = crc32c(&self.data);
        self.data[CRC_START..CRC_END].copy_from_slice(&crc.to_le_bytes());
    }

    fn verify(&self) -> Result<()> {
        let mut copy = self.data.clone();
        let stored = u32::from_le_bytes([
            copy[CRC_START],
            copy[CRC_START + 1],
            copy[CRC_START + 2],
            copy[CRC_START + 3],
        ]);
        copy[CRC_START..CRC_END].fill(0);
        let actual = crc32c(&copy);
        if stored != actual {
            return Err(Error::corrupt(format!(
                "page {} checksum mismatch (stored {stored:#x}, computed {actual:#x})",
                self.id()
            )));
        }
        let ty = self.page_type();
        if !(PAGE_META..=PAGE_FREELIST).contains(&ty) {
            return Err(Error::corrupt("unknown page type"));
        }
        let fs = self.free_start() as usize;
        let fe = self.free_end() as usize;
        let count = self.slot_count() as usize;
        if fs < HEADER_SIZE || fs > PAGE_SIZE || fe > PAGE_SIZE || fe < fs {
            return Err(Error::corrupt("page free-space pointers out of bounds"));
        }
        if fs != HEADER_SIZE + count * SLOT_SIZE {
            return Err(Error::corrupt(
                "page slot array size disagrees with free_start",
            ));
        }
        for slot in 0..self.slot_count() {
            let base = HEADER_SIZE + slot as usize * SLOT_SIZE;
            let off = read_u16(&self.data, base) as usize;
            let len = read_u16(&self.data, base + 2) as usize;
            if len == 0 {
                continue;
            }
            if off < fe || off + len > PAGE_SIZE {
                return Err(Error::corrupt("page slot points outside tuple area"));
            }
        }
        Ok(())
    }

    /// Hex dump for the Studio page inspector.
    pub fn hex_preview(&self, max_bytes: usize) -> String {
        let n = max_bytes.min(self.data.len());
        let mut out = String::new();
        for (i, chunk) in self.data[..n].chunks(16).enumerate() {
            out.push_str(&format!("{:04x}  ", i * 16));
            for j in 0..16 {
                if let Some(b) = chunk.get(j) {
                    out.push_str(&format!("{b:02x} "));
                } else {
                    out.push_str("   ");
                }
                if j == 7 {
                    out.push(' ');
                }
            }
            out.push(' ');
            for b in chunk {
                out.push(if (0x20..0x7f).contains(b) {
                    *b as char
                } else {
                    '.'
                });
            }
            out.push('\n');
        }
        out
    }
}

fn read_u16(data: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([data[at], data[at + 1]])
}

fn read_u64(data: &[u8], at: usize) -> u64 {
    let mut b = [0u8; 8];
    b.copy_from_slice(&data[at..at + 8]);
    u64::from_le_bytes(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insert_get_delete_compact() {
        let mut p = Page::new(4, PAGE_HEAP);
        let a = p.insert_record(b"alpha").unwrap();
        let b = p.insert_record(b"beta").unwrap();
        let c = p.insert_record(b"gamma").unwrap();
        assert_eq!(p.get_record(a).unwrap(), b"alpha");
        assert_eq!(p.get_record(b).unwrap(), b"beta");
        assert_eq!(p.get_record(c).unwrap(), b"gamma");
        assert_eq!(p.live_count(), 3);
        p.delete_record(b).unwrap();
        assert!(p.get_record(b).is_none());
        assert_eq!(p.live_count(), 2);
        p.compact().unwrap();
        assert_eq!(p.slot_count(), 2);
        assert_eq!(p.get_record(0).unwrap(), b"alpha");
        assert_eq!(p.get_record(1).unwrap(), b"gamma");
        let _ = (a, b, c);
    }

    #[test]
    fn fill_page_then_fail_cleanly() {
        let mut p = Page::new(1, PAGE_HEAP);
        let rec = vec![7u8; 500];
        let mut n = 0;
        while p.insert_record(&rec).is_ok() {
            n += 1;
            assert!(n < 100);
        }
        assert!(n >= 7);
        assert!(p.free_space() < 500);
    }

    #[test]
    fn corruption_is_detected() {
        let p = Page::new(9, PAGE_HEAP);
        let mut bytes = p.copy_sealed();
        bytes[100] ^= 0x40;
        let err = Page::from_bytes(&bytes).unwrap_err();
        assert!(matches!(err, Error::Corrupt(_)));
    }

    #[test]
    fn truncated_page_rejected() {
        assert!(Page::from_bytes(&[0u8; 100]).is_err());
        assert!(Page::from_bytes(&[]).is_err());
    }

    #[test]
    fn update_record_in_place() {
        let mut p = Page::new(2, PAGE_HEAP);
        let s = p.insert_record(b"abcdef").unwrap();
        p.update_record(s, b"abc").unwrap();
        assert_eq!(p.get_record(s).unwrap(), b"abc");
        assert!(p.update_record(s, b"abcdefgh").is_err());
    }

    #[test]
    fn lsn_and_links_round_trip() {
        let mut p = Page::new(3, PAGE_BTREE);
        p.set_lsn(99);
        p.set_next_page(12);
        let q = Page::from_bytes(&p.copy_sealed()).unwrap();
        assert_eq!(q.lsn(), 99);
        assert_eq!(q.next_page(), 12);
    }
}
