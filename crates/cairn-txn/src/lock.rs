//! A small lock manager with shared/exclusive modes and wait-for deadlock
//! detection. Cairn's primary isolation mechanism is MVCC; this manager exists
//! for explicit table/row locks and for the isolation test suite.

use cairn_pager::error::{Error, Result};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockMode {
    Shared,
    Exclusive,
}

#[derive(Debug, Clone)]
pub struct HeldLock {
    pub owner: u64,
    pub resource: String,
    pub mode: LockMode,
}

#[derive(Debug, Clone)]
struct Waiting {
    owner: u64,
    resource: String,
    mode: LockMode,
}

#[derive(Debug, Default)]
pub struct LockManager {
    held: Vec<HeldLock>,
    waiting: Vec<Waiting>,
    pub grants: u64,
    pub blocks: u64,
    pub deadlocks: u64,
}

impl LockManager {
    pub fn new() -> Self {
        LockManager::default()
    }

    pub fn held(&self) -> &[HeldLock] {
        &self.held
    }

    pub fn waiting_count(&self) -> usize {
        self.waiting.len()
    }

    fn conflicting(&self, owner: u64, resource: &str, mode: LockMode) -> Vec<u64> {
        self.held
            .iter()
            .filter(|l| l.owner != owner && l.resource == resource)
            .filter(|l| mode == LockMode::Exclusive || l.mode == LockMode::Exclusive)
            .map(|l| l.owner)
            .collect()
    }

    /// Try to acquire immediately. Returns false when the lock would block.
    pub fn try_acquire(&mut self, owner: u64, resource: &str, mode: LockMode) -> bool {
        let conflicts = self.conflicting(owner, resource, mode);
        if conflicts.is_empty() {
            self.held
                .retain(|l| !(l.owner == owner && l.resource == resource));
            self.held.push(HeldLock {
                owner,
                resource: resource.to_string(),
                mode,
            });
            self.waiting
                .retain(|w| !(w.owner == owner && w.resource == resource));
            self.grants += 1;
            true
        } else {
            self.blocks += 1;
            false
        }
    }

    /// Acquire or report a clean error. The caller is responsible for retrying
    /// after the holder releases. Cycles are reported as deadlocks.
    pub fn acquire(&mut self, owner: u64, resource: &str, mode: LockMode) -> Result<()> {
        if self.try_acquire(owner, resource, mode) {
            return Ok(());
        }
        self.waiting
            .retain(|w| !(w.owner == owner && w.resource == resource));
        self.waiting.push(Waiting {
            owner,
            resource: resource.to_string(),
            mode,
        });
        if let Some(cycle) = self.detect_deadlock() {
            self.waiting.retain(|w| w.owner != owner);
            self.deadlocks += 1;
            return Err(Error::invalid(format!(
                "deadlock detected among txns {cycle:?}"
            )));
        }
        Err(Error::invalid(format!(
            "lock on '{resource}' is held by another transaction"
        )))
    }

    pub fn release(&mut self, owner: u64, resource: &str) {
        self.held
            .retain(|l| !(l.owner == owner && l.resource == resource));
    }

    pub fn release_all(&mut self, owner: u64) -> usize {
        let before = self.held.len();
        self.held.retain(|l| l.owner != owner);
        self.waiting.retain(|w| w.owner != owner);
        before - self.held.len()
    }

    pub fn locks_of(&self, owner: u64) -> Vec<&HeldLock> {
        self.held.iter().filter(|l| l.owner == owner).collect()
    }

    /// DFS over the wait-for graph: waiter -> conflicting holders.
    pub fn detect_deadlock(&self) -> Option<Vec<u64>> {
        let mut graph: HashMap<u64, HashSet<u64>> = HashMap::new();
        for w in &self.waiting {
            let holders = self.conflicting(w.owner, &w.resource, w.mode);
            graph.entry(w.owner).or_default().extend(holders);
        }
        let mut state: HashMap<u64, u8> = HashMap::new();
        let mut stack: Vec<u64> = Vec::new();
        fn dfs(
            node: u64,
            graph: &HashMap<u64, HashSet<u64>>,
            state: &mut HashMap<u64, u8>,
            stack: &mut Vec<u64>,
        ) -> Option<Vec<u64>> {
            state.insert(node, 1);
            stack.push(node);
            if let Some(edges) = graph.get(&node) {
                for next in edges {
                    match state.get(next).copied().unwrap_or(0) {
                        0 => {
                            if let Some(c) = dfs(*next, graph, state, stack) {
                                return Some(c);
                            }
                        }
                        1 => {
                            let pos = stack.iter().position(|n| n == next).unwrap_or(0);
                            return Some(stack[pos..].to_vec());
                        }
                        _ => {}
                    }
                }
            }
            stack.pop();
            state.insert(node, 2);
            None
        }
        for node in graph.keys().copied().collect::<Vec<_>>() {
            if state.get(&node).copied().unwrap_or(0) == 0 {
                if let Some(c) = dfs(node, &graph, &mut state, &mut stack) {
                    return Some(c);
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_locks_coexist() {
        let mut m = LockManager::new();
        assert!(m.try_acquire(1, "t", LockMode::Shared));
        assert!(m.try_acquire(2, "t", LockMode::Shared));
        assert!(!m.try_acquire(3, "t", LockMode::Exclusive));
        assert_eq!(m.locks_of(1).len(), 1);
    }

    #[test]
    fn exclusive_blocks_everyone() {
        let mut m = LockManager::new();
        assert!(m.try_acquire(1, "t", LockMode::Exclusive));
        assert!(!m.try_acquire(2, "t", LockMode::Shared));
        m.release(1, "t");
        assert!(m.try_acquire(2, "t", LockMode::Shared));
        assert_eq!(m.release_all(2), 1);
    }

    #[test]
    fn deadlock_is_detected() {
        let mut m = LockManager::new();
        assert!(m.try_acquire(1, "a", LockMode::Exclusive));
        assert!(m.try_acquire(2, "b", LockMode::Exclusive));
        assert!(m.acquire(1, "b", LockMode::Exclusive).is_err());
        let err = m.acquire(2, "a", LockMode::Exclusive).unwrap_err();
        assert!(err.to_string().contains("deadlock"));
        assert_eq!(m.deadlocks, 1);
    }

    #[test]
    fn waiting_without_cycle_reports_block() {
        let mut m = LockManager::new();
        assert!(m.try_acquire(1, "a", LockMode::Exclusive));
        let err = m.acquire(2, "a", LockMode::Exclusive).unwrap_err();
        assert!(err.to_string().contains("held by another"));
        assert_eq!(m.waiting_count(), 1);
    }
}
