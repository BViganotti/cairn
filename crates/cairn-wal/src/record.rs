//! WAL record bodies. A record is a type byte followed by a bounded payload.
//! Frame length and CRC live in the WAL file, not here.

use cairn_pager::error::{Error, Result};

pub const MAX_CATALOG_IMAGE: usize = 8 * 1024;
pub const MAX_TUPLE_BYTES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Record {
    Begin {
        txn: u64,
    },
    Commit {
        txn: u64,
    },
    Abort {
        txn: u64,
    },
    Catalog {
        txn: u64,
        image: Vec<u8>,
    },
    Insert {
        txn: u64,
        table: u64,
        tuple: Vec<u8>,
    },
    Mark {
        txn: u64,
        table: u64,
        row_id: u64,
        xmin: u64,
        xmax: u64,
    },
    Checkpoint {
        catalog: Vec<u8>,
        active: Vec<u64>,
    },
}

impl Record {
    pub fn txn(&self) -> Option<u64> {
        match self {
            Record::Begin { txn }
            | Record::Commit { txn }
            | Record::Abort { txn }
            | Record::Catalog { txn, .. }
            | Record::Insert { txn, .. }
            | Record::Mark { txn, .. } => Some(*txn),
            Record::Checkpoint { .. } => None,
        }
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            Record::Begin { .. } => "begin",
            Record::Commit { .. } => "commit",
            Record::Abort { .. } => "abort",
            Record::Catalog { .. } => "catalog",
            Record::Insert { .. } => "insert",
            Record::Mark { .. } => "mark",
            Record::Checkpoint { .. } => "checkpoint",
        }
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(48);
        match self {
            Record::Begin { txn } => {
                out.push(0);
                out.extend_from_slice(&txn.to_le_bytes());
            }
            Record::Commit { txn } => {
                out.push(1);
                out.extend_from_slice(&txn.to_le_bytes());
            }
            Record::Abort { txn } => {
                out.push(2);
                out.extend_from_slice(&txn.to_le_bytes());
            }
            Record::Catalog { txn, image } => {
                if image.len() > MAX_CATALOG_IMAGE {
                    return Err(Error::limit("catalog image too large for WAL"));
                }
                out.push(3);
                out.extend_from_slice(&txn.to_le_bytes());
                out.extend_from_slice(&(image.len() as u32).to_le_bytes());
                out.extend_from_slice(image);
            }
            Record::Insert { txn, table, tuple } => {
                if tuple.is_empty() || tuple.len() > MAX_TUPLE_BYTES {
                    return Err(Error::limit("tuple too large for WAL record"));
                }
                out.push(4);
                out.extend_from_slice(&txn.to_le_bytes());
                out.extend_from_slice(&table.to_le_bytes());
                out.extend_from_slice(&(tuple.len() as u32).to_le_bytes());
                out.extend_from_slice(tuple);
            }
            Record::Mark {
                txn,
                table,
                row_id,
                xmin,
                xmax,
            } => {
                out.push(5);
                out.extend_from_slice(&txn.to_le_bytes());
                out.extend_from_slice(&table.to_le_bytes());
                out.extend_from_slice(&row_id.to_le_bytes());
                out.extend_from_slice(&xmin.to_le_bytes());
                out.extend_from_slice(&xmax.to_le_bytes());
            }
            Record::Checkpoint { catalog, active } => {
                if catalog.len() > MAX_CATALOG_IMAGE {
                    return Err(Error::limit("catalog image too large for checkpoint"));
                }
                if active.len() > 100_000 {
                    return Err(Error::limit("too many active transactions in checkpoint"));
                }
                out.push(6);
                out.extend_from_slice(&(catalog.len() as u32).to_le_bytes());
                out.extend_from_slice(&(active.len() as u32).to_le_bytes());
                out.extend_from_slice(catalog);
                for t in active {
                    out.extend_from_slice(&t.to_le_bytes());
                }
            }
        }
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.is_empty() {
            return Err(Error::corrupt("empty WAL record"));
        }
        let mut r = Reader { b: bytes, p: 1 };
        let rec = match bytes[0] {
            0 => Record::Begin { txn: r.u64()? },
            1 => Record::Commit { txn: r.u64()? },
            2 => Record::Abort { txn: r.u64()? },
            3 => {
                let txn = r.u64()?;
                let n = r.u32()? as usize;
                if n > MAX_CATALOG_IMAGE {
                    return Err(Error::corrupt("catalog WAL record too large"));
                }
                Record::Catalog {
                    txn,
                    image: r.take(n)?.to_vec(),
                }
            }
            4 => {
                let txn = r.u64()?;
                let table = r.u64()?;
                let n = r.u32()? as usize;
                if n == 0 || n > MAX_TUPLE_BYTES {
                    return Err(Error::corrupt("tuple WAL record size out of range"));
                }
                Record::Insert {
                    txn,
                    table,
                    tuple: r.take(n)?.to_vec(),
                }
            }
            5 => {
                let txn = r.u64()?;
                let table = r.u64()?;
                let row_id = r.u64()?;
                let xmin = r.u64()?;
                let xmax = r.u64()?;
                Record::Mark {
                    txn,
                    table,
                    row_id,
                    xmin,
                    xmax,
                }
            }
            6 => {
                let cn = r.u32()? as usize;
                let an = r.u32()? as usize;
                if cn > MAX_CATALOG_IMAGE || an > 100_000 {
                    return Err(Error::corrupt("checkpoint record sizes out of range"));
                }
                let catalog = r.take(cn)?.to_vec();
                let mut active = Vec::with_capacity(an);
                for _ in 0..an {
                    active.push(r.u64()?);
                }
                Record::Checkpoint { catalog, active }
            }
            t => return Err(Error::corrupt(format!("unknown WAL record type {t}"))),
        };
        if r.p != bytes.len() {
            return Err(Error::corrupt("trailing bytes in WAL record"));
        }
        Ok(rec)
    }
}

struct Reader<'a> {
    b: &'a [u8],
    p: usize,
}
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if self.p + n > self.b.len() {
            return Err(Error::corrupt("WAL record truncated"));
        }
        let s = &self.b[self.p..self.p + n];
        self.p += n;
        Ok(s)
    }
    fn u32(&mut self) -> Result<u32> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn u64(&mut self) -> Result<u64> {
        let b = self.take(8)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(b);
        Ok(u64::from_le_bytes(a))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_records_round_trip() {
        let recs = vec![
            Record::Begin { txn: 1 },
            Record::Commit { txn: 1 },
            Record::Abort { txn: 2 },
            Record::Catalog {
                txn: 3,
                image: b"CAT1data".to_vec(),
            },
            Record::Insert {
                txn: 3,
                table: 7,
                tuple: vec![9; 300],
            },
            Record::Mark {
                txn: 4,
                table: 2,
                row_id: 9,
                xmin: 4,
                xmax: 8,
            },
            Record::Checkpoint {
                catalog: b"C".to_vec(),
                active: vec![1, 2],
            },
        ];
        for r in recs {
            let b = r.encode().unwrap();
            assert_eq!(Record::decode(&b).unwrap(), r);
        }
    }

    #[test]
    fn malformed_records_error() {
        for n in 0..20 {
            let _ = Record::decode(&vec![0u8; n]);
        }
        let mut b = Record::Begin { txn: 4 }.encode().unwrap();
        b.push(1);
        assert!(Record::decode(&b).is_err());
        let mut b = Record::Insert {
            txn: 1,
            table: 1,
            tuple: vec![1],
        }
        .encode()
        .unwrap();
        b[0] = 200;
        assert!(Record::decode(&b).is_err());
    }

    #[test]
    fn limits_are_enforced() {
        assert!(Record::Insert {
            txn: 1,
            table: 1,
            tuple: vec![0; 5000]
        }
        .encode()
        .is_err());
        assert!(Record::Catalog {
            txn: 1,
            image: vec![0; 10000]
        }
        .encode()
        .is_err());
    }
}
