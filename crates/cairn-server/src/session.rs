//! HTTP session registry. Each browser session owns at most one transaction.

use cairn_exec::Session;
use std::collections::HashMap;

pub const MAX_SESSIONS: usize = 512;

#[derive(Default)]
pub struct SessionStore {
    next: u64,
    sessions: HashMap<String, Session>,
}

impl SessionStore {
    pub fn new() -> Self {
        SessionStore::default()
    }

    pub fn create(&mut self) -> (String, Session) {
        if self.sessions.len() >= MAX_SESSIONS {
            if let Some(oldest) = self.sessions.keys().next().cloned() {
                self.sessions.remove(&oldest);
            }
        }
        self.next += 1;
        let id = format!("sess-{:016x}-{:x}", random_u64(), self.next);
        let session = Session::new(self.next);
        self.sessions.insert(id.clone(), session.clone());
        (id, session)
    }

    /// Take a session out for execution, creating one when the id is unknown.
    pub fn take(&mut self, id: Option<&str>) -> (String, Session) {
        if let Some(id) = id {
            if let Some(session) = self.sessions.remove(id) {
                return (id.to_string(), session);
            }
        }
        self.create()
    }

    pub fn put(&mut self, id: String, session: Session) {
        if self.sessions.len() >= MAX_SESSIONS {
            if let Some(oldest) = self.sessions.keys().next().cloned() {
                self.sessions.remove(&oldest);
            }
        }
        self.sessions.insert(id, session);
    }

    pub fn remove(&mut self, id: &str) -> Option<Session> {
        self.sessions.remove(id)
    }

    pub fn len(&self) -> usize {
        self.sessions.len()
    }

    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty()
    }
}

pub fn random_u64() -> u64 {
    let mut buf = [0u8; 8];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        use std::io::Read;
        if f.read_exact(&mut buf).is_ok() {
            return u64::from_le_bytes(buf);
        }
    }
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    t ^ ((std::process::id() as u64) << 32) ^ 0x9e37_79b9_7f4a_7c15
}

pub fn random_token() -> String {
    random_hex(24)
}

pub fn random_hex(bytes: usize) -> String {
    let mut out = String::with_capacity(bytes * 2);
    let mut buf = vec![0u8; bytes];
    let mut filled = false;
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        use std::io::Read;
        filled = f.read_exact(&mut buf).is_ok();
    }
    let mut state = random_u64();
    for b in buf.iter_mut() {
        if !filled {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            *b = state as u8;
        }
        out.push_str(&format!("{:02x}", b));
    }
    out
}

/// Constant-time comparison for access tokens.
pub fn token_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.as_bytes().iter().zip(b.as_bytes()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_and_sessions() {
        assert!(token_eq("abc", "abc"));
        assert!(!token_eq("abc", "abd"));
        assert!(!token_eq("abc", "abcd"));
        let mut store = SessionStore::new();
        let (id, s) = store.create();
        assert_eq!(store.len(), 1);
        let (id2, s2) = store.take(Some(&id));
        assert_eq!(id, id2);
        assert_eq!(s.id, s2.id);
        store.put(id2, s2);
        assert!(store.remove(&id).is_some());
    }
}
