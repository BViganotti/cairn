//! Snapshot and visibility rules for MVCC.

use std::collections::BTreeSet;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// Transaction ids at or above this value started after the snapshot.
    pub xmax: u64,
    /// Transactions that were in progress when the snapshot was taken.
    pub active: BTreeSet<u64>,
    /// The transaction taking the snapshot, if it is a writer.
    pub own: Option<u64>,
}

impl Snapshot {
    pub fn new(xmax: u64, active: BTreeSet<u64>, own: Option<u64>) -> Self {
        Snapshot { xmax, active, own }
    }

    pub fn is_active(&self, txn: u64) -> bool {
        self.active.contains(&txn)
    }

    pub fn is_own(&self, txn: u64) -> bool {
        self.own == Some(txn)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_and_own() {
        let s = Snapshot::new(10, [3, 5].into_iter().collect(), Some(7));
        assert!(s.is_active(3));
        assert!(!s.is_active(4));
        assert!(s.is_own(7));
        assert!(!s.is_own(8));
    }
}
