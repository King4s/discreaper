use std::sync::OnceLock;

/// Yellow Book / ECMA-130 CD-ROM Mode-1 EDC CRC-32 polynomial (reflected): `0xD801_8001`.
const EDC_POLY_REFLECTED: u32 = 0xD801_8001;

fn edc_table() -> &'static [u32; 256] {
    static TABLE: OnceLock<[u32; 256]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = [0u32; 256];
        for (i, slot) in table.iter_mut().enumerate() {
            let mut crc = i as u32;
            for _ in 0..8 {
                if (crc & 1) != 0 {
                    crc = (crc >> 1) ^ EDC_POLY_REFLECTED;
                } else {
                    crc >>= 1;
                }
            }
            *slot = crc;
        }
        table
    })
}

/// Computes the ECMA-130 CD-ROM Mode-1 Error Detection Code (CRC-32) over `data`.
pub fn compute_mode1_edc(data: &[u8]) -> u32 {
    let table = edc_table();
    let mut crc = 0u32;
    for &b in data {
        let idx = ((crc ^ (b as u32)) & 0xFF) as usize;
        crc = (crc >> 8) ^ table[idx];
    }
    crc
}

/// Verifies a raw 2352-byte CD Mode-1 sector by checking sync header, mode byte, and EDC CRC-32.
pub fn verify_mode1_edc(raw_2352: &[u8]) -> bool {
    const SYNC: [u8; 12] = [
        0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00,
    ];
    if raw_2352.len() < 2352 || raw_2352[..12] != SYNC || raw_2352[15] != 0x01 {
        return false;
    }
    let expected = compute_mode1_edc(&raw_2352[..2064]);
    let stored = u32::from_le_bytes([
        raw_2352[2064],
        raw_2352[2065],
        raw_2352[2066],
        raw_2352[2067],
    ]);
    expected == stored
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_valid_mode1_sector(fill: u8) -> Vec<u8> {
        let mut s = vec![0u8; 2352];
        s[..12].copy_from_slice(&[
            0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00,
        ]);
        s[15] = 0x01; // Mode 1
        s[16..2064].fill(fill);
        let edc = compute_mode1_edc(&s[..2064]);
        s[2064..2068].copy_from_slice(&edc.to_le_bytes());
        s
    }

    #[test]
    fn valid_mode1_passes_and_single_bit_flip_fails() {
        let mut s = build_valid_mode1_sector(0xA5);
        assert!(verify_mode1_edc(&s));

        // Flip 1 bit in user data
        s[500] ^= 0x01;
        assert!(!verify_mode1_edc(&s));

        // Wrong mode fails
        let mut s2 = build_valid_mode1_sector(0x5A);
        s2[15] = 0x02;
        assert!(!verify_mode1_edc(&s2));
    }
}
