//! A disk-backed B+tree over checksummed pages.
//!
//! Keys are order-preserving byte strings produced by
//! `cairn_pager::types::Value::encode_key`. Values are heap row ids.

pub mod iter;
pub mod node;
pub mod tree;

pub use iter::Cursor;
pub use node::{Key, Node};
pub use tree::{BTree, TreeStats};
