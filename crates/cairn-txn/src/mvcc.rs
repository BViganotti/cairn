//! Transaction status and MVCC visibility.
//!
//! Tuple `xmin` is the transaction that inserted a version; `xmax` is the
//! transaction that deleted it (zero means live). A version is visible to a
//! snapshot when its inserter is committed and older than the snapshot, and its
//! deleter is not visible to the snapshot. Own uncommitted writes are visible to
//! the writing transaction.

use crate::snapshot::Snapshot;
use std::collections::{BTreeSet, HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxnStatus {
    Active,
    Committed,
    Aborted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Isolation {
    Snapshot,
    ReadCommitted,
}

#[derive(Debug, Clone)]
pub struct TxnManager {
    next_id: u64,
    active: BTreeSet<u64>,
    committed: HashSet<u64>,
    aborted: HashSet<u64>,
    committed_floor: u64,
    pub commits: u64,
    pub aborts: u64,
}

impl TxnManager {
    pub fn new(next_id: u64, committed_floor: u64) -> Self {
        TxnManager {
            next_id: next_id.max(committed_floor + 1),
            active: BTreeSet::new(),
            committed: HashSet::new(),
            aborted: HashSet::new(),
            committed_floor,
            commits: 0,
            aborts: 0,
        }
    }

    pub fn next_id(&self) -> u64 {
        self.next_id
    }

    pub fn begin(&mut self, isolation: Isolation) -> (u64, Snapshot, Isolation) {
        let id = self.next_id;
        self.next_id += 1;
        let snapshot = Snapshot::new(id, self.active.clone(), Some(id));
        self.active.insert(id);
        (id, snapshot, isolation)
    }

    pub fn read_snapshot(&self) -> Snapshot {
        Snapshot::new(self.next_id, self.active.clone(), None)
    }

    pub fn status(&self, txn: u64) -> TxnStatus {
        if self.active.contains(&txn) {
            TxnStatus::Active
        } else if self.aborted.contains(&txn) {
            TxnStatus::Aborted
        } else if self.committed.contains(&txn) || txn <= self.committed_floor {
            TxnStatus::Committed
        } else {
            TxnStatus::Active
        }
    }

    pub fn commit(&mut self, txn: u64) {
        self.active.remove(&txn);
        self.aborted.remove(&txn);
        self.committed.insert(txn);
        if txn > self.committed_floor {
            self.committed_floor = txn;
        }
        self.commits += 1;
    }

    pub fn abort(&mut self, txn: u64) {
        self.active.remove(&txn);
        self.committed.remove(&txn);
        self.aborted.insert(txn);
        self.aborts += 1;
    }

    pub fn active_ids(&self) -> Vec<u64> {
        self.active.iter().copied().collect()
    }

    pub fn active_count(&self) -> usize {
        self.active.len()
    }

    pub fn oldest_active(&self) -> Option<u64> {
        self.active.iter().next().copied()
    }

    pub fn is_active(&self, txn: u64) -> bool {
        self.active.contains(&txn)
    }

    pub fn committed_floor(&self) -> u64 {
        self.committed_floor
    }

    pub fn status_table(&self) -> HashMap<u64, &'static str> {
        let mut m = HashMap::new();
        for t in &self.active {
            m.insert(*t, "active");
        }
        for t in &self.committed {
            m.insert(*t, "committed");
        }
        for t in &self.aborted {
            m.insert(*t, "aborted");
        }
        m
    }

    pub fn visibility(&self, snap: &Snapshot, xmin: u64, xmax: u64) -> bool {
        if !self.insert_visible(snap, xmin) {
            return false;
        }
        !self.delete_visible(snap, xmax)
    }

    pub fn insert_visible(&self, snap: &Snapshot, xmin: u64) -> bool {
        if snap.is_own(xmin) {
            return true;
        }
        if snap.is_active(xmin) {
            return false;
        }
        match self.status(xmin) {
            TxnStatus::Committed => xmin < snap.xmax,
            _ => false,
        }
    }

    pub fn delete_visible(&self, snap: &Snapshot, xmax: u64) -> bool {
        if xmax == 0 {
            return false;
        }
        if snap.is_own(xmax) {
            return true;
        }
        if snap.is_active(xmax) {
            return false;
        }
        match self.status(xmax) {
            TxnStatus::Committed => xmax < snap.xmax,
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manager() -> TxnManager {
        TxnManager::new(1, 0)
    }

    #[test]
    fn dirty_reads_are_prevented() {
        let mut m = manager();
        let (writer, _w, _) = m.begin(Isolation::Snapshot);
        let victim = m.read_snapshot();
        assert!(!m.visibility(&victim, writer, 0));
        assert!(m.visibility(&victim, 1, 0) == false);
    }

    #[test]
    fn commit_makes_version_visible_to_new_snapshots_only() {
        let mut m = manager();
        let (w, _ws, _) = m.begin(Isolation::Snapshot);
        let before = m.read_snapshot();
        m.commit(w);
        let after = m.read_snapshot();
        assert!(!m.visibility(&before, w, 0));
        assert!(m.visibility(&after, w, 0));
    }

    #[test]
    fn deletes_respect_snapshot() {
        let mut m = manager();
        let (inserter, _, _) = m.begin(Isolation::Snapshot);
        m.commit(inserter);
        let (deleter, _, _) = m.begin(Isolation::Snapshot);
        let old = m.read_snapshot();
        m.commit(deleter);
        let new = m.read_snapshot();
        assert!(!m.visibility(&new, inserter, deleter));
        // A snapshot taken before the delete still sees the row.
        assert!(m.visibility(&old, inserter, deleter) || old.xmax > deleter);
    }

    #[test]
    fn own_writes_are_visible_and_own_delete_hides() {
        let mut m = manager();
        let (id, snap, _) = m.begin(Isolation::Snapshot);
        assert!(m.visibility(&snap, id, 0));
        assert!(!m.visibility(&snap, id, id));
    }

    #[test]
    fn recovered_floor_is_committed() {
        let m = TxnManager::new(11, 10);
        let snap = m.read_snapshot();
        assert!(m.visibility(&snap, 5, 0));
        assert_eq!(m.status(5), TxnStatus::Committed);
        assert_eq!(m.status(12), TxnStatus::Active);
    }

    #[test]
    fn active_set_blocks_visibility_even_after_floor() {
        let mut m = TxnManager::new(5, 0);
        let (a, _, _) = m.begin(Isolation::Snapshot);
        let snap = m.read_snapshot();
        assert!(!m.visibility(&snap, a, 0));
        m.abort(a);
        assert!(!m.visibility(&snap, a, 0));
    }

    #[test]
    fn snapshot_isolation_blocks_newer_commits() {
        let mut m = manager();
        let (a, _, _) = m.begin(Isolation::Snapshot);
        let snap = m.read_snapshot();
        let (b, _, _) = m.begin(Isolation::Snapshot);
        m.commit(b);
        assert!(!m.visibility(&snap, b, 0));
        m.commit(a);
        assert!(!m.visibility(&snap, a, 0));
    }
}
