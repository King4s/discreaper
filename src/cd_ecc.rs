use discreaper_verified::cd_ecc as fang_ecc;

/// Computes the ECMA-130 CD-ROM Mode-1 Error Detection Code (CRC-32) over `data`
/// via the formally verified Fang kernel (`fang/cd_ecc.fg`).
#[cfg(test)]
pub fn compute_mode1_edc(data: &[u8]) -> u32 {
    if data.len() <= 65_536 {
        fang_ecc::compute_mode1_edc(data)
    } else {
        let mut crc = 0u32;
        for &b in data {
            crc = fang_ecc::mode1_edc_step(crc, b);
        }
        crc
    }
}

/// Verifies a raw 2352-byte CD Mode-1 sector by checking sync header, mode byte, and EDC CRC-32
/// via the formally verified Fang kernel (`fang/cd_ecc.fg`).
pub fn verify_mode1_edc(raw_2352: &[u8]) -> bool {
    fang_ecc::verify_mode1_edc(raw_2352)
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
