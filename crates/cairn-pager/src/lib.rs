//! 4 KB slotted pages, checksums, a bounded buffer pool, heap files, and the
//! on-disk catalog. Cairn's storage layer deliberately owns every byte it
//! reads or writes.

pub mod buffer;
pub mod catalog;
pub mod checksum;
pub mod error;
pub mod fsm;
pub mod heap;
pub mod page;
pub mod pager;
pub mod tuple;
pub mod types;

pub use error::{Error, Result};
