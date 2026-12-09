//! CRC32C (Castagnoli). Used for page and WAL frame checksums. Implemented with
//! the reversed polynomial and a bit-at-a-time loop so there is no table or
//! generated code to audit.

/// CRC32C of a byte slice. Test vector: `crc32c(b"123456789") == 0xE306_9283`.
pub fn crc32c(data: &[u8]) -> u32 {
    !crc32c_update(!0, data)
}

/// Raw (unfinalized) CRC state update. Callers normally use `crc32c`.
pub fn crc32c_update(mut crc: u32, data: &[u8]) -> u32 {
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = 0u32.wrapping_sub(crc & 1);
            crc = (crc >> 1) ^ (0x82F6_3B78 & mask);
        }
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_vector() {
        assert_eq!(crc32c(b"123456789"), 0xE306_9283);
        assert_eq!(crc32c(b""), 0);
    }

    #[test]
    fn detects_single_bit_flip() {
        let mut buf = b"the quick brown fox".to_vec();
        let before = crc32c(&buf);
        buf[3] ^= 1;
        assert_ne!(before, crc32c(&buf));
    }

    #[test]
    fn empty_and_zeros() {
        assert_eq!(crc32c(b""), 0);
        assert_ne!(crc32c(&[0u8; 64]), 0);
    }
}
