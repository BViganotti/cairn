//! CRC32C (Castagnoli). Used for page and WAL frame checksums. Implemented with
//! the reversed polynomial and a bit-at-a-time loop so there is no table or
//! generated code to audit.

use std::sync::OnceLock;

/// CRC32C of a byte slice. Test vector: `crc32c(b"123456789") == 0xE306_9283`.
pub fn crc32c(data: &[u8]) -> u32 {
    !crc32c_update(!0, data)
}

fn table() -> &'static [u32; 256] {
    static TABLE: OnceLock<[u32; 256]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, slot) in t.iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    0x82F6_3B78 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
            *slot = c;
        }
        t
    })
}

/// Raw (unfinalized) CRC state update. Callers normally use `crc32c`.
pub fn crc32c_update(mut crc: u32, data: &[u8]) -> u32 {
    let t = table();
    for &b in data {
        let idx = ((crc ^ b as u32) & 0xff) as usize;
        crc = t[idx] ^ (crc >> 8);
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
