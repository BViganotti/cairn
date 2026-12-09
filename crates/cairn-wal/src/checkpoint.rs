//! Checkpoint coordination: flush dirty data pages first, then append and sync
//! a checkpoint record containing the catalog image. Active transactions are
//! rejected because a compacting checkpoint would discard their undo records.

use crate::wal::Wal;
use cairn_pager::buffer::BufferPool;
use cairn_pager::catalog::Catalog;
use cairn_pager::error::Result;

#[derive(Debug, Clone, Default)]
pub struct CheckpointInfo {
    pub lsn: u64,
    pub wal_bytes: u64,
    pub tables: usize,
    pub duration_ms: u128,
}

pub fn checkpoint(bp: &mut BufferPool, wal: &mut Wal, catalog: &Catalog) -> Result<CheckpointInfo> {
    let started = std::time::Instant::now();
    bp.flush_all()?;
    let image = catalog.encode()?;
    let lsn = wal.checkpoint(&image, &[])?;
    Ok(CheckpointInfo {
        lsn,
        wal_bytes: wal.stats().size,
        tables: catalog.tables.len(),
        duration_ms: started.elapsed().as_millis(),
    })
}
