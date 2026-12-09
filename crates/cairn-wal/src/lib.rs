//! Write-ahead logging, checkpoints, and crash recovery.

pub mod checkpoint;
pub mod record;
pub mod recovery;
pub mod wal;

pub use checkpoint::{checkpoint, CheckpointInfo};
pub use record::Record;
pub use recovery::{recover, RecoveryReport};
pub use wal::{Wal, WalEntry, WalStats};
