//! B+tree node and key formats.
//!
//! Internal nodes use the representation `leftmost, (key_i, child_i)...` where
//! `key_i` is the first key of the subtree rooted at `child_i`. Leaves store
//! `(key, row_id)` pairs and a link to the next leaf.

use cairn_pager::error::{Error, Result};
use cairn_pager::types::Value;

pub const NODE_TYPE_LEAF: u8 = 0;
pub const NODE_TYPE_INTERNAL: u8 = 1;
pub const MAX_NODE_BYTES: usize = 4000;
pub const MAX_KEY_BYTES: usize = 512;
pub const MIN_LEAF_ENTRIES: usize = 2;
pub const MIN_INTERNAL_ENTRIES: usize = 2;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Key(pub Vec<u8>);

impl Key {
    pub fn int(v: i64) -> Self {
        Key(Value::Int(v).encode_key().expect("int keys always encode"))
    }

    pub fn text(v: impl Into<String>) -> Result<Self> {
        let s = v.into();
        if s.len() > MAX_KEY_BYTES {
            return Err(Error::limit("index key text exceeds 512 bytes"));
        }
        let mut out = Vec::with_capacity(s.len() + 1);
        out.push(3);
        out.extend_from_slice(s.as_bytes());
        Ok(Key(out))
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        let bytes = v.encode_key()?;
        if bytes.len() > MAX_KEY_BYTES {
            return Err(Error::limit("index key exceeds 512 bytes"));
        }
        Ok(Key(bytes))
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Append a big-endian row id, producing a unique key for non-unique
    /// secondary indexes.
    pub fn with_row_id(mut self, row_id: u64) -> Key {
        self.0.extend_from_slice(&row_id.to_be_bytes());
        Key(self.0)
    }

    /// Largest key sharing this prefix (for inclusive/exclusive range ends).
    pub fn prefix_high(&self) -> Key {
        let mut b = self.0.clone();
        b.extend_from_slice(&[0xff; 8]);
        Key(b)
    }

    /// Smallest key sharing this prefix.
    pub fn prefix_low(&self) -> Key {
        let mut b = self.0.clone();
        b.extend_from_slice(&[0x00; 8]);
        Key(b)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

#[derive(Debug, Clone)]
pub struct Node {
    pub leaf: bool,
    /// Next leaf during a range scan; ignored for internal nodes.
    pub next_leaf: u64,
    /// Leftmost child; ignored for leaf nodes.
    pub leftmost: u64,
    /// Leaf: (key, row id). Internal: (separator, right child).
    pub entries: Vec<(Key, u64)>,
}

impl Node {
    pub fn new_leaf() -> Self {
        Node {
            leaf: true,
            next_leaf: 0,
            leftmost: 0,
            entries: Vec::new(),
        }
    }

    pub fn new_internal(leftmost: u64) -> Self {
        Node {
            leaf: false,
            next_leaf: 0,
            leftmost,
            entries: Vec::new(),
        }
    }

    pub fn encoded_size(&self) -> usize {
        19 + self
            .entries
            .iter()
            .map(|(k, _)| 2 + k.len() + 8)
            .sum::<usize>()
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        if self.entries.len() > u16::MAX as usize {
            return Err(Error::limit("too many entries in btree node"));
        }
        let mut out = Vec::with_capacity(self.encoded_size());
        out.push(if self.leaf {
            NODE_TYPE_LEAF
        } else {
            NODE_TYPE_INTERNAL
        });
        out.extend_from_slice(&(self.entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&self.next_leaf.to_le_bytes());
        out.extend_from_slice(&self.leftmost.to_le_bytes());
        for (k, v) in &self.entries {
            if k.len() > MAX_KEY_BYTES {
                return Err(Error::limit("index key exceeds 512 bytes"));
            }
            out.extend_from_slice(&(k.len() as u16).to_le_bytes());
            out.extend_from_slice(k.as_bytes());
            out.extend_from_slice(&v.to_le_bytes());
        }
        if out.len() > MAX_NODE_BYTES {
            return Err(Error::full("btree node exceeds page capacity"));
        }
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < 19 {
            return Err(Error::corrupt("btree node header truncated"));
        }
        let leaf = match bytes[0] {
            NODE_TYPE_LEAF => true,
            NODE_TYPE_INTERNAL => false,
            _ => return Err(Error::corrupt("unknown btree node type")),
        };
        let n = u16::from_le_bytes([bytes[1], bytes[2]]) as usize;
        if n > 2048 {
            return Err(Error::corrupt("btree node entry count out of range"));
        }
        let mut aux = [0u8; 8];
        aux.copy_from_slice(&bytes[3..11]);
        let next_leaf = u64::from_le_bytes(aux);
        aux.copy_from_slice(&bytes[11..19]);
        let leftmost = u64::from_le_bytes(aux);
        let mut pos = 19;
        let mut entries = Vec::with_capacity(n);
        for _ in 0..n {
            if pos + 2 > bytes.len() {
                return Err(Error::corrupt("btree entry key length truncated"));
            }
            let klen = u16::from_le_bytes([bytes[pos], bytes[pos + 1]]) as usize;
            pos += 2;
            if klen == 0 || klen > MAX_KEY_BYTES || pos + klen + 8 > bytes.len() {
                return Err(Error::corrupt("btree entry key out of bounds"));
            }
            let key = Key(bytes[pos..pos + klen].to_vec());
            pos += klen;
            let mut v = [0u8; 8];
            v.copy_from_slice(&bytes[pos..pos + 8]);
            pos += 8;
            entries.push((key, u64::from_le_bytes(v)));
        }
        if pos != bytes.len() {
            return Err(Error::corrupt("trailing bytes in btree node"));
        }
        if entries.windows(2).any(|w| w[0].0 >= w[1].0) {
            return Err(Error::corrupt("btree node keys are not strictly ordered"));
        }
        if leaf && leftmost != 0 {
            return Err(Error::corrupt("leaf node has a leftmost child"));
        }
        Ok(Node {
            leaf,
            next_leaf,
            leftmost,
            entries,
        })
    }

    pub fn search(&self, key: &Key) -> std::result::Result<usize, usize> {
        self.entries.binary_search_by(|(k, _)| k.cmp(key))
    }

    /// For internal nodes, the child to descend into.
    pub fn child_for(&self, key: &Key) -> u64 {
        let mut child = self.leftmost;
        for (k, right) in &self.entries {
            if key < k {
                break;
            }
            child = *right;
        }
        child
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_round_trip() {
        let mut n = Node::new_leaf();
        n.next_leaf = 9;
        n.entries.push((Key::int(1), 100));
        n.entries.push((Key::text("hello").unwrap(), 200));
        let bytes = n.encode().unwrap();
        let d = Node::decode(&bytes).unwrap();
        assert!(d.leaf);
        assert_eq!(d.next_leaf, 9);
        assert_eq!(d.entries, n.entries);
    }

    #[test]
    fn internal_child_selection() {
        let mut n = Node::new_internal(10);
        n.entries.push((Key::int(10), 11));
        n.entries.push((Key::int(20), 12));
        assert_eq!(n.child_for(&Key::int(5)), 10);
        assert_eq!(n.child_for(&Key::int(10)), 11);
        assert_eq!(n.child_for(&Key::int(15)), 11);
        assert_eq!(n.child_for(&Key::int(20)), 12);
        assert_eq!(n.child_for(&Key::int(99)), 12);
    }

    #[test]
    fn rejects_corrupt_nodes() {
        for n in 0..40 {
            let _ = Node::decode(&vec![0u8; n]);
        }
        let mut n = Node::new_leaf();
        n.entries.push((Key::int(1), 1));
        n.entries.push((Key::int(2), 2));
        let mut b = n.encode().unwrap();
        b[0] = 9;
        assert!(Node::decode(&b).is_err());
    }

    #[test]
    fn keys_encode_order() {
        let mut v = vec![
            Key::int(i64::MIN),
            Key::int(-1),
            Key::int(0),
            Key::int(i64::MAX),
            Key::text("a").unwrap(),
            Key::text("z").unwrap(),
        ];
        v.sort();
        assert_eq!(v[0], Key::int(i64::MIN));
        assert_eq!(v[1], Key::int(-1));
        assert_eq!(v[2], Key::int(0));
        assert_eq!(v[5], Key::text("z").unwrap());
    }
}
