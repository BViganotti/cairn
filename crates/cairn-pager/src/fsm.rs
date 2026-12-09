//! Free-space map. It is rebuilt from page headers at open time and updated on
//! every heap insertion; it is an acceleration structure, never the source of
//! truth.

use crate::buffer::BufferPool;
use crate::catalog::Catalog;
use crate::error::Result;
use crate::page::PAGE_HEAP;
use std::collections::{BTreeSet, HashMap};

#[derive(Debug, Clone, Default)]
pub struct FreeSpaceMap {
    /// page id -> (table id, free bytes)
    pages: HashMap<u64, (u64, usize)>,
    /// table id -> (free bytes, page id), ordered for O(log n) best-fit.
    by_table: HashMap<u64, BTreeSet<(usize, u64)>>,
}

impl FreeSpaceMap {
    pub fn new() -> Self {
        FreeSpaceMap::default()
    }

    pub fn rebuild(bp: &mut BufferPool, catalog: &Catalog) -> Result<Self> {
        let mut fsm = FreeSpaceMap::new();
        for t in &catalog.tables {
            let mut id = t.root;
            let mut guard = 0;
            while id != 0 {
                let page = bp.read(id)?;
                if page.page_type() != PAGE_HEAP {
                    break;
                }
                fsm.note(id, t.id, page.free_space());
                id = page.next_page();
                guard += 1;
                if guard > 1_000_000 {
                    break;
                }
            }
        }
        Ok(fsm)
    }

    pub fn note(&mut self, page: u64, table: u64, free: usize) {
        if let Some((old_table, old_free)) = self.pages.insert(page, (table, free)) {
            if old_table != table {
                if let Some(set) = self.by_table.get_mut(&old_table) {
                    set.remove(&(old_free, page));
                }
            } else if let Some(set) = self.by_table.get_mut(&table) {
                set.remove(&(old_free, page));
            }
        }
        self.by_table.entry(table).or_default().insert((free, page));
    }

    pub fn forget(&mut self, page: u64) {
        if let Some((table, free)) = self.pages.remove(&page) {
            if let Some(set) = self.by_table.get_mut(&table) {
                set.remove(&(free, page));
            }
        }
    }

    /// Find the page belonging to `table` with the largest free extent that can
    /// still fit `need` bytes. O(log n).
    pub fn find(&self, table: u64, need: usize) -> Option<u64> {
        self.by_table
            .get(&table)?
            .range((need, 0)..)
            .next_back()
            .map(|(_, page)| *page)
    }

    pub fn free_on(&self, page: u64) -> Option<usize> {
        self.pages.get(&page).map(|(_, f)| *f)
    }

    pub fn table_pages(&self, table: u64) -> Vec<u64> {
        let mut v: Vec<u64> = self
            .pages
            .iter()
            .filter(|(_, (t, _))| *t == table)
            .map(|(id, _)| *id)
            .collect();
        v.sort_unstable();
        v
    }

    pub fn total_free(&self) -> usize {
        self.pages.values().map(|(_, f)| f).sum()
    }

    pub fn len(&self) -> usize {
        self.pages.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pages.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::Catalog;
    use crate::heap;
    use crate::types::{Column, DataType, Schema};

    #[test]
    fn rebuild_sees_heap_pages() {
        let dir = std::env::temp_dir().join(format!(
            "cairn-fsm-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut bp = BufferPool::open(dir.join("db"), 16).unwrap();
        let schema = Schema::new(vec![Column::new("id", DataType::Int, false)]).unwrap();
        let mut cat = Catalog::default();
        let root = bp.allocate(PAGE_HEAP).unwrap();
        cat.create_table("t", schema, root).unwrap();
        let mut fsm = FreeSpaceMap::new();
        for i in 0..50 {
            let t = cat.table_by_name_mut("t").unwrap();
            heap::insert_tuple(&mut bp, t, &[i as u8; 300], &mut fsm).unwrap();
        }
        bp.flush_all().unwrap();
        let fsm2 = FreeSpaceMap::rebuild(&mut bp, &cat).unwrap();
        assert!(fsm2.len() >= 1);
        assert!(fsm2.find(1, 100).is_some());
        assert_eq!(
            fsm2.table_pages(1),
            heap::page_chain(&mut bp, root).unwrap()
        );
        std::fs::remove_dir_all(dir).ok();
    }
}
