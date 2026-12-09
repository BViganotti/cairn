//! A bounded, checksum-verifying buffer pool with clock-like LRU replacement.
//! Pages are copied in and out by value (4 KB), which keeps lifetimes simple
//! and makes accidental aliasing of mutable pages impossible.

use crate::error::{Error, Result};
use crate::page::{Page, PAGE_CATALOG, PAGE_HEAP, PAGE_META};
use crate::pager::Pager;
use std::collections::HashMap;
use std::path::Path;

pub const DEFAULT_CAPACITY: usize = 512;

#[derive(Debug, Clone, Default)]
pub struct BufferStats {
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub writes: u64,
    pub flushes: u64,
    pub capacity: usize,
    pub cached: usize,
}

struct Frame {
    page: Page,
    dirty: bool,
    last_used: u64,
}

pub struct BufferPool {
    pager: Pager,
    frames: HashMap<u64, Frame>,
    capacity: usize,
    clock: u64,
    stats: BufferStats,
}

impl BufferPool {
    pub fn open(path: impl AsRef<Path>, capacity: usize) -> Result<Self> {
        let pager = Pager::open(path)?;
        let capacity = capacity.max(16);
        let mut bp = BufferPool {
            pager,
            frames: HashMap::new(),
            capacity,
            clock: 0,
            stats: BufferStats {
                capacity,
                ..Default::default()
            },
        };
        // Touch the two structural pages so corruption is discovered at open.
        let meta = bp.read(0)?.page_type();
        let cat = bp.read(1)?.page_type();
        if meta != PAGE_META || cat != PAGE_CATALOG {
            return Err(Error::corrupt("structural pages have the wrong type"));
        }
        Ok(bp)
    }

    pub fn stats(&self) -> BufferStats {
        let mut s = self.stats.clone();
        s.cached = self.frames.len();
        s.capacity = self.capacity;
        s
    }

    pub fn page_count(&self) -> u64 {
        self.pager.page_count()
    }

    pub fn path(&self) -> &Path {
        self.pager.path()
    }

    pub fn read(&mut self, id: u64) -> Result<&Page> {
        self.clock = self.clock.wrapping_add(1);
        let now = self.clock;
        if !self.frames.contains_key(&id) {
            self.load(id)?;
            self.stats.misses += 1;
        } else {
            self.stats.hits += 1;
        }
        let f = self.frames.get_mut(&id).expect("frame inserted above");
        f.last_used = now;
        Ok(&f.page)
    }

    fn load(&mut self, id: u64) -> Result<()> {
        if self.frames.len() >= self.capacity {
            self.evict_one()?;
        }
        let page = self.pager.read_page(id)?;
        self.frames.insert(
            id,
            Frame {
                page,
                dirty: false,
                last_used: self.clock,
            },
        );
        Ok(())
    }

    fn evict_one(&mut self) -> Result<()> {
        let victim = self
            .frames
            .iter()
            .min_by_key(|(id, f)| (f.last_used, **id))
            .map(|(id, _)| *id)
            .ok_or_else(|| Error::invalid("buffer pool has no pages to evict"))?;
        self.flush_page(victim)?;
        self.frames.remove(&victim);
        self.stats.evictions += 1;
        Ok(())
    }

    /// Apply a mutation under a temporary copy. The page is marked dirty only
    /// when the closure succeeds.
    pub fn modify<R>(&mut self, id: u64, f: impl FnOnce(&mut Page) -> Result<R>) -> Result<R> {
        let mut page = self.read(id)?.clone();
        let result = f(&mut page)?;
        if let Some(frame) = self.frames.get_mut(&id) {
            frame.page = page;
            frame.dirty = true;
            frame.last_used = self.clock;
        }
        Ok(result)
    }

    /// Allocate a new page of the given type. The page is cached dirty.
    pub fn allocate(&mut self, page_type: u8) -> Result<u64> {
        let id = self.pager.allocate_page()?;
        if self.frames.len() >= self.capacity {
            self.evict_one()?;
        }
        let page = Page::new(id, page_type);
        self.frames.insert(
            id,
            Frame {
                page,
                dirty: true,
                last_used: self.clock,
            },
        );
        Ok(id)
    }

    pub fn allocate_zeroed(&mut self, page_type: u8) -> Result<u64> {
        self.allocate(page_type)
    }

    /// Insert a manually constructed page (recovery, root creation).
    pub fn put(&mut self, page: Page) -> Result<()> {
        let id = page.id();
        if self.frames.len() >= self.capacity && !self.frames.contains_key(&id) {
            self.evict_one()?;
        }
        self.frames.insert(
            id,
            Frame {
                page,
                dirty: true,
                last_used: self.clock,
            },
        );
        Ok(())
    }

    pub fn flush_page(&mut self, id: u64) -> Result<()> {
        if let Some(frame) = self.frames.get_mut(&id) {
            if frame.dirty {
                self.pager.write_page(&frame.page)?;
                frame.dirty = false;
                self.stats.writes += 1;
            }
        }
        Ok(())
    }

    pub fn flush_all(&mut self) -> Result<()> {
        let ids: Vec<u64> = self
            .frames
            .iter()
            .filter(|(_, f)| f.dirty)
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            self.flush_page(id)?;
        }
        self.pager.sync()?;
        self.stats.flushes += 1;
        Ok(())
    }

    /// Flush without fsync; used when the WAL already provides durability and
    /// a checkpoint is about to sync the whole file.
    pub fn flush_all_dirty(&mut self) -> Result<()> {
        let ids: Vec<u64> = self
            .frames
            .iter()
            .filter(|(_, f)| f.dirty)
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            self.flush_page(id)?;
        }
        Ok(())
    }

    pub fn sync(&mut self) -> Result<()> {
        self.flush_all()
    }

    pub fn drop_cached(&mut self) {
        self.frames.clear();
    }

    /// Page metadata without keeping a borrow. Used by the page inspector.
    pub fn page_summary(&mut self, id: u64) -> Result<PageSummary> {
        let p = self.read(id)?;
        Ok(PageSummary {
            id: p.id(),
            page_type: p.page_type(),
            lsn: p.lsn(),
            slot_count: p.slot_count(),
            live_records: p.live_count(),
            free_space: p.free_space(),
            used_bytes: p.used_bytes(),
            next_page: p.next_page(),
        })
    }

    pub fn page_hex(&mut self, id: u64, max_bytes: usize) -> Result<String> {
        Ok(self.read(id)?.hex_preview(max_bytes))
    }

    pub fn all_page_ids(&self) -> Vec<u64> {
        (0..self.pager.page_count()).collect()
    }
}

#[derive(Debug, Clone)]
pub struct PageSummary {
    pub id: u64,
    pub page_type: u8,
    pub lsn: u64,
    pub slot_count: u16,
    pub live_records: usize,
    pub free_space: usize,
    pub used_bytes: usize,
    pub next_page: u64,
}

impl PageSummary {
    pub fn type_name(&self) -> &'static str {
        match self.page_type {
            PAGE_META => "meta",
            PAGE_CATALOG => "catalog",
            PAGE_HEAP => "heap",
            crate::page::PAGE_BTREE => "btree",
            crate::page::PAGE_FREELIST => "freelist",
            _ => "unknown",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::page::PAGE_HEAP;

    fn tmp(name: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!(
            "cairn-buffer-{}-{}-{}",
            name,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn write_read_evict_and_reopen() {
        let dir = tmp("evict");
        let path = dir.join("db");
        {
            let mut bp = BufferPool::open(&path, 16).unwrap();
            for i in 0..40u64 {
                let id = bp.allocate(PAGE_HEAP).unwrap();
                bp.modify(id, |p| p.insert_record(&i.to_le_bytes()))
                    .unwrap();
            }
            bp.flush_all().unwrap();
            assert!(bp.stats().evictions > 0);
        }
        {
            let mut bp = BufferPool::open(&path, 8).unwrap();
            assert_eq!(bp.page_count(), 42);
            for i in 0..40u64 {
                let id = i + 2;
                let rec = bp.read(id).unwrap().get_record(0).unwrap().to_vec();
                assert_eq!(u64::from_le_bytes(rec.try_into().unwrap()), i);
            }
        }
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn modified_page_is_durable_after_flush() {
        let dir = tmp("dirty");
        let path = dir.join("db");
        let mut bp = BufferPool::open(&path, 8).unwrap();
        let id = bp.allocate(PAGE_HEAP).unwrap();
        bp.modify(id, |p| p.insert_record(b"saved")).unwrap();
        bp.flush_all().unwrap();
        bp.drop_cached();
        assert_eq!(bp.read(id).unwrap().get_record(0).unwrap(), b"saved");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn corrupted_page_fails_without_panic() {
        let dir = tmp("corrupt");
        let path = dir.join("db");
        let id;
        {
            let mut bp = BufferPool::open(&path, 8).unwrap();
            id = bp.allocate(PAGE_HEAP).unwrap();
            bp.modify(id, |p| p.insert_record(b"x")).unwrap();
            bp.flush_all().unwrap();
        }
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[id as usize * crate::page::PAGE_SIZE + 100] ^= 0xff;
        std::fs::write(&path, &bytes).unwrap();
        let mut bp = BufferPool::open(&path, 8).unwrap();
        assert!(bp.read(id).is_err());
        std::fs::remove_dir_all(dir).ok();
    }
}
