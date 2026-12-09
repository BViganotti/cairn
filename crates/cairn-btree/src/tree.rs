//! Disk-backed B+tree with splits, borrow/merge deletion, and range scans.
//!
//! Each index has a stable meta page. The meta page stores the current root in
//! its `next_page` field, so catalog entries never go stale when the root
//! splits or collapses.

use crate::iter::Cursor;
use crate::node::{Key, Node, MAX_NODE_BYTES, MIN_INTERNAL_ENTRIES, MIN_LEAF_ENTRIES};
use cairn_pager::buffer::BufferPool;
use cairn_pager::error::{Error, Result};
use cairn_pager::page::{Page, PAGE_BTREE};
use std::ops::Bound;

#[derive(Debug, Clone)]
pub struct BTree {
    meta_page: u64,
}

#[derive(Debug, Clone, Default)]
pub struct TreeStats {
    pub height: usize,
    pub entries: usize,
    pub pages: usize,
    pub leaves: usize,
    pub min_leaf_fill: usize,
    pub max_leaf_fill: usize,
}

pub(crate) fn load_node(bp: &mut BufferPool, page_id: u64) -> Result<Node> {
    let page = bp.read(page_id)?;
    if page.page_type() != PAGE_BTREE {
        return Err(Error::corrupt(format!(
            "page {page_id} is not a btree page"
        )));
    }
    let record = page
        .get_record(0)
        .ok_or_else(|| Error::corrupt("btree page has no node record"))?;
    Node::decode(record)
}

fn store_node(bp: &mut BufferPool, page_id: u64, node: &Node) -> Result<()> {
    let bytes = node.encode()?;
    bp.modify(page_id, |p: &mut Page| {
        p.rebuild(PAGE_BTREE)?;
        p.insert_record(&bytes)?;
        Ok(())
    })
}

impl BTree {
    pub fn create(bp: &mut BufferPool, table_tag: u32) -> Result<Self> {
        let meta = bp.allocate(PAGE_BTREE)?;
        bp.modify(meta, |p| {
            p.set_table_tag(table_tag);
            p.set_next_page(0);
            Ok(())
        })?;
        let leaf = bp.allocate(PAGE_BTREE)?;
        bp.modify(leaf, |p| {
            p.set_table_tag(table_tag);
            Ok(())
        })?;
        store_node(bp, leaf, &Node::new_leaf())?;
        bp.modify(meta, |p| {
            p.set_next_page(leaf);
            Ok(())
        })?;
        Ok(BTree { meta_page: meta })
    }

    pub fn open(bp: &mut BufferPool, meta_page: u64) -> Result<Self> {
        let page = bp.read(meta_page)?;
        if page.page_type() != PAGE_BTREE {
            return Err(Error::corrupt("btree meta page has the wrong type"));
        }
        if page.next_page() == 0 {
            return Err(Error::corrupt("btree meta page has no root"));
        }
        let t = BTree { meta_page };
        let root = t.root_page(bp)?;
        let _ = load_node(bp, root)?;
        Ok(t)
    }

    pub fn meta_page(&self) -> u64 {
        self.meta_page
    }

    pub fn root_page(&self, bp: &mut BufferPool) -> Result<u64> {
        let root = bp.read(self.meta_page)?.next_page();
        if root == 0 {
            return Err(Error::corrupt("btree root is null"));
        }
        Ok(root)
    }

    fn set_root(&self, bp: &mut BufferPool, root: u64) -> Result<()> {
        bp.modify(self.meta_page, |p| {
            p.set_next_page(root);
            Ok(())
        })
    }

    pub fn get(&self, bp: &mut BufferPool, key: &Key) -> Result<Option<u64>> {
        let mut id = self.root_page(bp)?;
        let mut guard = 0;
        loop {
            let node = load_node(bp, id)?;
            if node.leaf {
                return Ok(node.search(key).ok().map(|i| node.entries[i].1));
            }
            id = node.child_for(key);
            if id == 0 {
                return Err(Error::corrupt("btree internal node has a null child"));
            }
            guard += 1;
            if guard > 100_000 {
                return Err(Error::corrupt("btree is too deep"));
            }
        }
    }

    /// Insert or replace. Returns the previous value for a duplicate key.
    pub fn insert(&mut self, bp: &mut BufferPool, key: Key, value: u64) -> Result<Option<u64>> {
        let root = self.root_page(bp)?;
        let (old, split) = self.insert_rec(bp, root, key, value)?;
        if let Some((sep, right)) = split {
            let new_root = bp.allocate(PAGE_BTREE)?;
            let tag = bp.read(root)?.table_tag();
            bp.modify(new_root, |p| {
                p.set_table_tag(tag);
                Ok(())
            })?;
            let mut node = Node::new_internal(root);
            node.entries.push((sep, right));
            store_node(bp, new_root, &node)?;
            self.set_root(bp, new_root)?;
        }
        Ok(old)
    }

    fn insert_rec(
        &self,
        bp: &mut BufferPool,
        id: u64,
        key: Key,
        value: u64,
    ) -> Result<(Option<u64>, Option<(Key, u64)>)> {
        let mut node = load_node(bp, id)?;
        if node.leaf {
            let old = match node.search(&key) {
                Ok(i) => {
                    let old = node.entries[i].1;
                    node.entries[i].1 = value;
                    Some(old)
                }
                Err(i) => {
                    node.entries.insert(i, (key, value));
                    None
                }
            };
            if node.encoded_size() <= MAX_NODE_BYTES {
                store_node(bp, id, &node)?;
                return Ok((old, None));
            }
            let (sep, right_id, right_node) = split_leaf(bp, &mut node, id)?;
            store_node(bp, id, &node)?;
            store_node(bp, right_id, &right_node)?;
            return Ok((old, Some((sep, right_id))));
        }
        let child = node.child_for(&key);
        if child == 0 {
            return Err(Error::corrupt("btree internal node has a null child"));
        }
        // Index of the child pointer: 0 for leftmost, i+1 for entries[i].
        let child_pos = if child == node.leftmost {
            0
        } else {
            match node.entries.iter().position(|(_, c)| *c == child) {
                Some(i) => i + 1,
                None => return Err(Error::corrupt("btree child pointer not found in parent")),
            }
        };
        let (old, split) = self.insert_rec(bp, child, key, value)?;
        if let Some((sep, right)) = split {
            node.entries.insert(child_pos, (sep, right));
        }
        if node.encoded_size() <= MAX_NODE_BYTES {
            store_node(bp, id, &node)?;
            return Ok((old, None));
        }
        let (sep, right_id, right_node) = split_internal(bp, &mut node, id)?;
        store_node(bp, id, &node)?;
        store_node(bp, right_id, &right_node)?;
        Ok((old, Some((sep, right_id))))
    }

    pub fn delete(&mut self, bp: &mut BufferPool, key: &Key) -> Result<Option<u64>> {
        let root = self.root_page(bp)?;
        let (removed, _underflow) = self.delete_rec(bp, root, key)?;
        let root_node = load_node(bp, root)?;
        if !root_node.leaf && root_node.entries.is_empty() {
            let new_root = root_node.leftmost;
            if new_root != 0 {
                self.set_root(bp, new_root)?;
            }
        }
        Ok(removed)
    }

    fn delete_rec(&self, bp: &mut BufferPool, id: u64, key: &Key) -> Result<(Option<u64>, bool)> {
        let mut node = load_node(bp, id)?;
        if node.leaf {
            let removed = match node.search(key) {
                Ok(i) => node.entries.remove(i).1,
                Err(_) => return Ok((None, false)),
            };
            let under = node.entries.len() < MIN_LEAF_ENTRIES;
            store_node(bp, id, &node)?;
            return Ok((Some(removed), under));
        }
        let child = node.child_for(key);
        let child_pos = if child == node.leftmost {
            0
        } else {
            match node.entries.iter().position(|(_, c)| *c == child) {
                Some(i) => i + 1,
                None => return Err(Error::corrupt("btree child pointer not found in parent")),
            }
        };
        let (removed, under) = self.delete_rec(bp, child, key)?;
        if removed.is_none() {
            return Ok((None, false));
        }
        if under {
            self.rebalance_child(bp, &mut node, child_pos)?;
        }
        // A separator is a copy of the minimum key of the child to its right.
        // Deleting that minimum (or borrowing/merging) can change it.
        if let Some(pos) = Self::child_position(&node, child) {
            if pos > 0 {
                if let Some(min) = self.subtree_min(bp, child)? {
                    node.entries[pos - 1].0 = min;
                }
            }
        }
        store_node(bp, id, &node)?;
        Ok((removed, node.entries.len() < MIN_INTERNAL_ENTRIES))
    }

    fn child_position(node: &Node, id: u64) -> Option<usize> {
        if node.leftmost == id {
            return Some(0);
        }
        node.entries
            .iter()
            .position(|(_, c)| *c == id)
            .map(|i| i + 1)
    }

    fn subtree_min(&self, bp: &mut BufferPool, id: u64) -> Result<Option<Key>> {
        let mut cur = id;
        let mut guard = 0;
        loop {
            let node = load_node(bp, cur)?;
            if node.leaf {
                return Ok(node.entries.first().map(|(k, _)| k.clone()));
            }
            if node.leftmost == 0 {
                return Err(Error::corrupt("internal node has no leftmost child"));
            }
            cur = node.leftmost;
            guard += 1;
            if guard > 100_000 {
                return Err(Error::corrupt("btree is too deep"));
            }
        }
    }

    fn child_at(node: &Node, pos: usize) -> u64 {
        if pos == 0 {
            node.leftmost
        } else {
            node.entries[pos - 1].1
        }
    }

    fn rebalance_child(&self, bp: &mut BufferPool, parent: &mut Node, pos: usize) -> Result<()> {
        let mut child = load_node(bp, Self::child_at(parent, pos))?;
        let under = if child.leaf {
            child.entries.len() < MIN_LEAF_ENTRIES
        } else {
            child.entries.len() < MIN_INTERNAL_ENTRIES
        };
        if !under {
            return Ok(());
        }
        // Borrow from the left sibling when possible.
        if parent.entries.is_empty() {
            return Ok(());
        }
        if pos > 0 {
            let left_id = Self::child_at(parent, pos - 1);
            let mut left = load_node(bp, left_id)?;
            let can = if child.leaf {
                left.entries.len() > MIN_LEAF_ENTRIES
            } else {
                left.entries.len() > MIN_INTERNAL_ENTRIES
            };
            if can {
                if child.leaf {
                    let (k, v) = left.entries.pop().expect("left sibling has entries");
                    child.entries.insert(0, (k.clone(), v));
                    parent.entries[pos - 1].0 = k;
                } else {
                    let (k, c) = left.entries.pop().expect("left sibling has entries");
                    let sep = parent.entries[pos - 1].0.clone();
                    child.entries.insert(0, (sep, child.leftmost));
                    child.leftmost = c;
                    parent.entries[pos - 1].0 = k;
                }
                store_node(bp, left_id, &left)?;
                store_node(bp, Self::child_at(parent, pos), &child)?;
                return Ok(());
            }
        }
        // Borrow from the right sibling.
        if pos < parent.entries.len() {
            let right_id = Self::child_at(parent, pos + 1);
            let mut right = load_node(bp, right_id)?;
            let can = if child.leaf {
                right.entries.len() > MIN_LEAF_ENTRIES
            } else {
                right.entries.len() > MIN_INTERNAL_ENTRIES
            };
            if can {
                if child.leaf {
                    let (k, v) = right.entries.remove(0);
                    child.entries.push((k, v));
                    parent.entries[pos].0 = right.entries[0].0.clone();
                } else {
                    let (k, c) = right.entries.remove(0);
                    let sep = parent.entries[pos].0.clone();
                    child.entries.push((sep, right.leftmost));
                    right.leftmost = c;
                    parent.entries[pos].0 = k;
                }
                store_node(bp, right_id, &right)?;
                store_node(bp, Self::child_at(parent, pos), &child)?;
                return Ok(());
            }
        }
        // Merge with the left sibling, or with the right when this is the
        // leftmost child.
        if parent.entries.is_empty() {
            return Ok(());
        }
        if pos > 0 {
            let left_id = Self::child_at(parent, pos - 1);
            let mut left = load_node(bp, left_id)?;
            if child.leaf {
                left.entries.append(&mut child.entries);
                left.next_leaf = child.next_leaf;
            } else {
                let sep = parent.entries[pos - 1].0.clone();
                left.entries.push((sep, child.leftmost));
                left.entries.append(&mut child.entries);
            }
            parent.entries.remove(pos - 1);
            store_node(bp, left_id, &left)?;
        } else {
            let right_id = Self::child_at(parent, 1);
            let mut right = load_node(bp, right_id)?;
            if child.leaf {
                child.entries.append(&mut right.entries);
                child.next_leaf = right.next_leaf;
            } else {
                let sep = parent.entries[0].0.clone();
                child.entries.push((sep, right.leftmost));
                child.entries.append(&mut right.entries);
            }
            parent.entries.remove(0);
            store_node(bp, Self::child_at(parent, 0), &child)?;
        }
        Ok(())
    }

    pub fn range(
        &self,
        bp: &mut BufferPool,
        lower: Bound<Key>,
        upper: Bound<Key>,
    ) -> Result<Vec<(Key, u64)>> {
        let mut cursor = Cursor::new(bp, self, lower, upper)?;
        let mut out = Vec::new();
        while let Some(kv) = cursor.next(bp)? {
            out.push(kv);
            if out.len() > 10_000_000 {
                return Err(Error::limit("range scan produced too many rows"));
            }
        }
        Ok(out)
    }

    pub fn scan_all(&self, bp: &mut BufferPool) -> Result<Vec<(Key, u64)>> {
        self.range(bp, Bound::Unbounded, Bound::Unbounded)
    }

    pub fn stats(&self, bp: &mut BufferPool) -> Result<TreeStats> {
        let root = self.root_page(bp)?;
        let mut s = TreeStats::default();
        let mut leaf_ids = Vec::new();
        let mut fill = Vec::new();
        self.collect(bp, root, 0, &mut s, &mut leaf_ids, &mut fill, 0)?;
        for w in leaf_ids.windows(2) {
            let n = load_node(bp, w[0])?;
            if n.next_leaf != w[1] {
                return Err(Error::corrupt("leaf chain is broken"));
            }
        }
        if let Some(&last) = leaf_ids.last() {
            if load_node(bp, last)?.next_leaf != 0 {
                return Err(Error::corrupt("last leaf points to a nonexistent page"));
            }
        }
        if let Some(min) = fill.iter().min() {
            s.min_leaf_fill = *min;
        }
        if let Some(max) = fill.iter().max() {
            s.max_leaf_fill = *max;
        }
        Ok(s)
    }

    fn collect(
        &self,
        bp: &mut BufferPool,
        id: u64,
        depth: usize,
        stats: &mut TreeStats,
        leaf_ids: &mut Vec<u64>,
        fill: &mut Vec<usize>,
        guard: usize,
    ) -> Result<()> {
        if guard > 1_000_000 {
            return Err(Error::corrupt("btree traversal guard tripped"));
        }
        let node = load_node(bp, id)?;
        stats.pages += 1;
        stats.height = stats.height.max(depth + 1);
        if node.leaf {
            stats.leaves += 1;
            stats.entries += node.entries.len();
            leaf_ids.push(id);
            fill.push(node.entries.len());
            return Ok(());
        }
        if node.leftmost == 0 {
            return Err(Error::corrupt("internal node has no leftmost child"));
        }
        self.collect(
            bp,
            node.leftmost,
            depth + 1,
            stats,
            leaf_ids,
            fill,
            guard + 1,
        )?;
        for (_, c) in &node.entries {
            if *c == 0 {
                return Err(Error::corrupt("internal node has a null child"));
            }
            self.collect(bp, *c, depth + 1, stats, leaf_ids, fill, guard + 1)?;
        }
        Ok(())
    }

    /// Deep structural validation. Returns the tree statistics on success.
    pub fn check(&self, bp: &mut BufferPool) -> Result<TreeStats> {
        let root = self.root_page(bp)?;
        let mut leaves = Vec::new();
        let info = self.check_node(bp, root, 0, &mut leaves)?;
        for w in leaves.windows(2) {
            if load_node(bp, w[0])?.next_leaf != w[1] {
                return Err(Error::corrupt("leaf chain is inconsistent"));
            }
        }
        let mut stats = TreeStats {
            height: info.height,
            entries: info.entries,
            pages: info.pages,
            ..Default::default()
        };
        stats.leaves = leaves.len();
        if let Some(&last) = leaves.last() {
            let n = load_node(bp, last)?;
            if n.next_leaf != 0 {
                return Err(Error::corrupt("last leaf is linked to a page"));
            }
            stats.max_leaf_fill = n.entries.len();
        }
        Ok(stats)
    }

    fn check_node(
        &self,
        bp: &mut BufferPool,
        id: u64,
        depth: usize,
        leaves: &mut Vec<u64>,
    ) -> Result<CheckInfo> {
        let node = load_node(bp, id)?;
        if node.leaf {
            leaves.push(id);
            let entries = node.entries.len();
            if node.next_leaf != 0 {
                let next = load_node(bp, node.next_leaf)?;
                if !next.leaf {
                    return Err(Error::corrupt("leaf next pointer is not a leaf"));
                }
            }
            let min = node.entries.first().map(|(k, _)| k.clone());
            let max = node.entries.last().map(|(k, _)| k.clone());
            return Ok(CheckInfo {
                min,
                max,
                entries,
                pages: 1,
                height: depth + 1,
            });
        }
        if node.leftmost == 0 {
            return Err(Error::corrupt("internal node has no leftmost child"));
        }
        let mut total_entries = 0;
        let mut total_pages = 1;
        let mut height = 0;
        let mut child_min: Option<Key> = None;
        let mut prev_max: Option<Key> = None;
        let child_ids = std::iter::once(node.leftmost)
            .chain(node.entries.iter().map(|(_, c)| *c))
            .collect::<Vec<_>>();
        if child_ids.len() != node.entries.len() + 1 {
            return Err(Error::corrupt("internal node child count mismatch"));
        }
        for (i, cid) in child_ids.iter().enumerate() {
            let child = self.check_node(bp, *cid, depth + 1, leaves)?;
            if child.height != height && i > 0 {
                return Err(Error::corrupt("btree subtrees have different heights"));
            }
            height = child.height;
            total_entries += child.entries;
            total_pages += child.pages;
            if i > 0 {
                let sep = &node.entries[i - 1].0;
                match &child.min {
                    Some(m) if m != sep => {
                        return Err(Error::corrupt(format!("separator does not match child minimum at node {id} child {i}: sep {:?} min {:?}", sep, child.min)));
                    }
                    None => return Err(Error::corrupt("internal child subtree is empty")),
                    _ => {}
                }
                if let (Some(pm), Some(cm)) = (&prev_max, &child.min) {
                    if pm >= cm {
                        return Err(Error::corrupt("btree keys are not globally ordered"));
                    }
                }
                if let (Some(pm), Some(sep)) = (&prev_max, Some(&node.entries[i - 1].0)) {
                    if pm >= sep {
                        return Err(Error::corrupt("left subtree crosses its separator"));
                    }
                }
            }
            if child_min.is_none() {
                child_min = child.min.clone();
            }
            prev_max = child.max.clone();
        }
        Ok(CheckInfo {
            min: child_min,
            max: prev_max,
            entries: total_entries,
            pages: total_pages,
            height,
        })
    }
}

struct CheckInfo {
    min: Option<Key>,
    max: Option<Key>,
    entries: usize,
    pages: usize,
    height: usize,
}

fn split_leaf(bp: &mut BufferPool, node: &mut Node, id: u64) -> Result<(Key, u64, Node)> {
    if node.entries.len() < 2 {
        return Err(Error::corrupt(
            "cannot split a leaf with fewer than 2 entries",
        ));
    }
    let mid = node.entries.len() / 2;
    let right_entries = node.entries.split_off(mid);
    let sep = right_entries[0].0.clone();
    let right_id = bp.allocate(PAGE_BTREE)?;
    let tag = bp.read(id)?.table_tag();
    bp.modify(right_id, |p| {
        p.set_table_tag(tag);
        Ok(())
    })?;
    let mut right = Node::new_leaf();
    right.entries = right_entries;
    right.next_leaf = node.next_leaf;
    node.next_leaf = right_id;
    Ok((sep, right_id, right))
}

fn split_internal(bp: &mut BufferPool, node: &mut Node, id: u64) -> Result<(Key, u64, Node)> {
    if node.entries.len() < 2 {
        return Err(Error::corrupt(
            "cannot split an internal node with fewer than 2 entries",
        ));
    }
    let mid = node.entries.len() / 2;
    let promoted = node.entries[mid].0.clone();
    let right_left = node.entries[mid].1;
    let right_entries = node.entries.split_off(mid + 1);
    node.entries.truncate(mid);
    let right_id = bp.allocate(PAGE_BTREE)?;
    let tag = bp.read(id)?.table_tag();
    bp.modify(right_id, |p| {
        p.set_table_tag(tag);
        Ok(())
    })?;
    let mut right = Node::new_internal(right_left);
    right.entries = right_entries;
    Ok((promoted, right_id, right))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cairn_pager::page::PAGE_BTREE;
    use std::collections::BTreeMap;
    use std::ops::Bound;

    fn temp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!(
            "cairn-btree-{}-{}-{}",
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

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
    }

    #[test]
    fn insert_search_split_and_reopen() {
        let dir = temp("insert");
        let path = dir.join("db");
        let meta;
        {
            let mut bp = BufferPool::open(&path, 32).unwrap();
            let mut t = BTree::create(&mut bp, 1).unwrap();
            meta = t.meta_page();
            for i in 0..2000 {
                t.insert(&mut bp, Key::int(i), (i * 3) as u64).unwrap();
            }
            assert!(t.stats(&mut bp).unwrap().height >= 2);
            assert_eq!(t.get(&mut bp, &Key::int(777)).unwrap(), Some(777 * 3));
            let s = t.check(&mut bp).unwrap();
            assert_eq!(s.entries, 2000);
            bp.flush_all().unwrap();
        }
        {
            let mut bp = BufferPool::open(&path, 32).unwrap();
            let t = BTree::open(&mut bp, meta).unwrap();
            assert_eq!(t.get(&mut bp, &Key::int(1999)).unwrap(), Some(1999 * 3));
            let s = t.check(&mut bp).unwrap();
            assert_eq!(s.entries, 2000);
        }
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn delete_all_and_collapse() {
        let dir = temp("delete");
        let mut bp = BufferPool::open(dir.join("db"), 32).unwrap();
        let mut t = BTree::create(&mut bp, 1).unwrap();
        let n = 500;
        for i in 0..n {
            t.insert(&mut bp, Key::int(i), i as u64).unwrap();
        }
        for i in 0..n {
            assert_eq!(t.delete(&mut bp, &Key::int(i)).unwrap(), Some(i as u64));
        }
        let s = t.check(&mut bp).unwrap();
        assert_eq!(s.entries, 0);
        let root = t.root_page(&mut bp).unwrap();
        assert!(load_node(&mut bp, root).unwrap().leaf);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn random_against_btreemap() {
        let dir = temp("prop");
        let mut bp = BufferPool::open(dir.join("db"), 64).unwrap();
        let mut t = BTree::create(&mut bp, 1).unwrap();
        let mut model: BTreeMap<i64, u64> = BTreeMap::new();
        let mut rng = Rng(0x1234_5678_9abc_def1);
        for step in 0..6000u64 {
            let k = (rng.next() % 600) as i64;
            if rng.next() % 3 == 0 {
                let got = t.delete(&mut bp, &Key::int(k)).unwrap();
                let want = model.remove(&k);
                assert_eq!(got, want, "delete step {step} key {k}");
            } else {
                let v = rng.next();
                let got = t.insert(&mut bp, Key::int(k), v).unwrap();
                let want = model.insert(k, v);
                assert_eq!(got, want, "insert step {step} key {k}");
            }
            if step % 500 == 0 {
                t.check(&mut bp).unwrap();
            }
        }
        let all = t.scan_all(&mut bp).unwrap();
        assert_eq!(all.len(), model.len());
        for (k, v) in model {
            assert_eq!(t.get(&mut bp, &Key::int(k)).unwrap(), Some(v));
        }
        t.check(&mut bp).unwrap();
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn range_bounds_and_leaf_links() {
        let dir = temp("range");
        let mut bp = BufferPool::open(dir.join("db"), 8).unwrap();
        let mut t = BTree::create(&mut bp, 1).unwrap();
        for i in 0..1000 {
            t.insert(&mut bp, Key::int(i), i as u64).unwrap();
        }
        let got = t
            .range(
                &mut bp,
                Bound::Included(Key::int(100)),
                Bound::Included(Key::int(110)),
            )
            .unwrap();
        assert_eq!(got.len(), 11);
        assert_eq!(got[0].1, 100);
        assert_eq!(got[10].1, 110);
        let none = t
            .range(
                &mut bp,
                Bound::Excluded(Key::int(5)),
                Bound::Included(Key::int(5)),
            )
            .unwrap();
        assert!(none.is_empty());
        let _ = PAGE_BTREE;
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn duplicate_insert_replaces_value() {
        let dir = temp("dup");
        let mut bp = BufferPool::open(dir.join("db"), 8).unwrap();
        let mut t = BTree::create(&mut bp, 1).unwrap();
        assert_eq!(t.insert(&mut bp, Key::int(1), 10).unwrap(), None);
        assert_eq!(t.insert(&mut bp, Key::int(1), 20).unwrap(), Some(10));
        assert_eq!(t.get(&mut bp, &Key::int(1)).unwrap(), Some(20));
        assert_eq!(t.scan_all(&mut bp).unwrap().len(), 1);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn text_keys_and_deep_tree() {
        let dir = temp("text");
        let mut bp = BufferPool::open(dir.join("db"), 16).unwrap();
        let mut t = BTree::create(&mut bp, 1).unwrap();
        for i in 0..3000 {
            let k = Key::text(format!("key-{i:05}")).unwrap();
            t.insert(&mut bp, k, i as u64).unwrap();
        }
        let s = t.check(&mut bp).unwrap();
        assert_eq!(s.entries, 3000);
        assert!(s.height >= 2);
        let k = Key::text("key-01234").unwrap();
        assert_eq!(t.get(&mut bp, &k).unwrap(), Some(1234));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn corrupted_node_record_is_an_error() {
        let dir = temp("corruptnode");
        let mut bp = BufferPool::open(dir.join("db"), 8).unwrap();
        let t = BTree::create(&mut bp, 1).unwrap();
        let root = t.root_page(&mut bp).unwrap();
        bp.modify(root, |p| {
            let rec = p.get_record_mut(0).unwrap();
            rec[0] = 77;
            Ok(())
        })
        .unwrap();
        assert!(t.get(&mut bp, &Key::int(1)).is_err());
        std::fs::remove_dir_all(dir).ok();
    }
}
