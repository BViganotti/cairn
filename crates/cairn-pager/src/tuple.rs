//! Heap tuple header: MVCC bookkeeping plus an opaque encoded row payload.

use crate::error::{Error, Result};

pub const TUPLE_HEADER: usize = 25;
pub const MAX_TUPLE_BYTES: usize = 3550;

pub const FLAG_NONE: u8 = 0;
pub const FLAG_SYSTEM: u8 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tuple {
    pub row_id: u64,
    pub xmin: u64,
    pub xmax: u64,
    pub flags: u8,
    pub payload: Vec<u8>,
}

impl Tuple {
    pub fn new(row_id: u64, xmin: u64, payload: Vec<u8>) -> Self {
        Tuple {
            row_id,
            xmin,
            xmax: 0,
            flags: FLAG_NONE,
            payload,
        }
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        if self.payload.len() + TUPLE_HEADER > MAX_TUPLE_BYTES {
            return Err(Error::limit("tuple exceeds maximum size"));
        }
        let mut out = Vec::with_capacity(TUPLE_HEADER + self.payload.len());
        out.extend_from_slice(&self.row_id.to_le_bytes());
        out.extend_from_slice(&self.xmin.to_le_bytes());
        out.extend_from_slice(&self.xmax.to_le_bytes());
        out.push(self.flags);
        out.extend_from_slice(&self.payload);
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < TUPLE_HEADER {
            return Err(Error::corrupt("tuple header truncated"));
        }
        if bytes.len() > MAX_TUPLE_BYTES {
            return Err(Error::corrupt("tuple exceeds maximum size"));
        }
        let mut b8 = [0u8; 8];
        b8.copy_from_slice(&bytes[0..8]);
        let row_id = u64::from_le_bytes(b8);
        b8.copy_from_slice(&bytes[8..16]);
        let xmin = u64::from_le_bytes(b8);
        b8.copy_from_slice(&bytes[16..24]);
        let xmax = u64::from_le_bytes(b8);
        let flags = bytes[24];
        Ok(Tuple {
            row_id,
            xmin,
            xmax,
            flags,
            payload: bytes[TUPLE_HEADER..].to_vec(),
        })
    }

    pub fn with_xmax(mut self, xmax: u64) -> Self {
        self.xmax = xmax;
        self
    }
}

pub fn tuple_xmin(bytes: &[u8]) -> Result<u64> {
    if bytes.len() < 16 {
        return Err(Error::corrupt("tuple xmin truncated"));
    }
    let mut b = [0u8; 8];
    b.copy_from_slice(&bytes[8..16]);
    Ok(u64::from_le_bytes(b))
}

pub fn tuple_xmax(bytes: &[u8]) -> Result<u64> {
    if bytes.len() < 24 {
        return Err(Error::corrupt("tuple xmax truncated"));
    }
    let mut b = [0u8; 8];
    b.copy_from_slice(&bytes[16..24]);
    Ok(u64::from_le_bytes(b))
}

pub fn tuple_row_id(bytes: &[u8]) -> Result<u64> {
    if bytes.len() < 8 {
        return Err(Error::corrupt("tuple row id truncated"));
    }
    let mut b = [0u8; 8];
    b.copy_from_slice(&bytes[0..8]);
    Ok(u64::from_le_bytes(b))
}

pub fn set_tuple_xmax(bytes: &mut [u8], xmax: u64) -> Result<()> {
    if bytes.len() < 24 {
        return Err(Error::corrupt("tuple xmax truncated"));
    }
    bytes[16..24].copy_from_slice(&xmax.to_le_bytes());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_helpers() {
        let t = Tuple::new(7, 3, b"payload".to_vec()).with_xmax(9);
        let bytes = t.encode().unwrap();
        assert_eq!(tuple_row_id(&bytes).unwrap(), 7);
        assert_eq!(tuple_xmin(&bytes).unwrap(), 3);
        assert_eq!(tuple_xmax(&bytes).unwrap(), 9);
        assert_eq!(Tuple::decode(&bytes).unwrap(), t);
    }

    #[test]
    fn truncated_tuples_error() {
        for n in 0..TUPLE_HEADER {
            assert!(Tuple::decode(&vec![0u8; n]).is_err());
        }
    }

    #[test]
    fn set_xmax_updates_bytes() {
        let mut b = Tuple::new(1, 2, vec![]).encode().unwrap();
        set_tuple_xmax(&mut b, 42).unwrap();
        assert_eq!(tuple_xmax(&b).unwrap(), 42);
    }
}
