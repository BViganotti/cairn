//! Range cursor over the leaves of a B+tree.

use crate::node::Key;
use crate::tree::{load_node, BTree};
use cairn_pager::buffer::BufferPool;
use cairn_pager::error::{Error, Result};
use std::ops::Bound;

pub struct Cursor {
    page: u64,
    index: usize,
    lower: Bound<Key>,
    upper: Bound<Key>,
    finished: bool,
    started: bool,
    guard: usize,
}

impl Cursor {
    pub fn new(
        bp: &mut BufferPool,
        tree: &BTree,
        lower: Bound<Key>,
        upper: Bound<Key>,
    ) -> Result<Self> {
        let root = tree.root_page(bp)?;
        let mut id = root;
        let mut guard = 0;
        loop {
            let node = load_node(bp, id)?;
            if node.leaf {
                break;
            }
            let next = match &lower {
                Bound::Unbounded => {
                    let mut child = node.leftmost;
                    while child != 0 {
                        let n = load_node(bp, child)?;
                        if n.leaf {
                            break;
                        }
                        child = n.leftmost;
                    }
                    child
                }
                Bound::Included(k) | Bound::Excluded(k) => node.child_for(k),
            };
            if next == 0 {
                return Err(Error::corrupt("btree internal node has a null child"));
            }
            id = next;
            guard += 1;
            if guard > 100_000 {
                return Err(Error::corrupt("btree is too deep"));
            }
        }
        Ok(Cursor {
            page: id,
            index: 0,
            lower,
            upper,
            finished: false,
            started: false,
            guard: 0,
        })
    }

    pub fn next(&mut self, bp: &mut BufferPool) -> Result<Option<(Key, u64)>> {
        if self.finished {
            return Ok(None);
        }
        loop {
            if self.page == 0 {
                self.finished = true;
                return Ok(None);
            }
            let node = load_node(bp, self.page)?;
            if !node.leaf {
                return Err(Error::corrupt("cursor reached a non-leaf page"));
            }
            if self.index >= node.entries.len() {
                self.page = node.next_leaf;
                self.index = 0;
                self.guard += 1;
                if self.guard > 1_000_000 {
                    self.finished = true;
                    return Err(Error::corrupt("leaf chain is too long"));
                }
                continue;
            }
            let (key, value) = node.entries[self.index].clone();
            self.index += 1;
            if !self.started {
                let skip = match &self.lower {
                    Bound::Unbounded => false,
                    Bound::Included(k) => key < *k,
                    Bound::Excluded(k) => key <= *k,
                };
                if skip {
                    continue;
                }
                self.started = true;
            }
            let past = match &self.upper {
                Bound::Unbounded => false,
                Bound::Included(k) => key > *k,
                Bound::Excluded(k) => key >= *k,
            };
            if past {
                self.finished = true;
                return Ok(None);
            }
            return Ok(Some((key, value)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cairn_pager::page::PAGE_BTREE;

    fn temp() -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!(
            "cairn-cursor-{}-{}",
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
    fn cursor_respects_bounds() {
        let dir = temp();
        let mut bp = BufferPool::open(dir.join("db"), 64).unwrap();
        let mut t = BTree::create(&mut bp, 1).unwrap();
        for i in 0..200 {
            t.insert(&mut bp, Key::int(i), i as u64).unwrap();
        }
        let got: Vec<u64> = t
            .range(
                &mut bp,
                Bound::Included(Key::int(10)),
                Bound::Excluded(Key::int(20)),
            )
            .unwrap()
            .into_iter()
            .map(|(_, v)| v)
            .collect();
        assert_eq!(got, (10..20).map(|i| i as u64).collect::<Vec<_>>());
        let desc: Vec<u64> = t
            .range(&mut bp, Bound::Excluded(Key::int(195)), Bound::Unbounded)
            .unwrap()
            .into_iter()
            .map(|(_, v)| v)
            .collect();
        assert_eq!(desc, vec![196, 197, 198, 199]);
        let _ = PAGE_BTREE;
        std::fs::remove_dir_all(dir).ok();
    }
}
