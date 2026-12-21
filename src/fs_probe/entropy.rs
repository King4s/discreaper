use crate::fs_probe::{ContentScan, FileCategory, SectorReader, SECTOR_2048};

pub const HIGH_ENTROPY_THRESHOLD: f64 = 7.85;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CryptoHint {
    EncryptedZip,
    EncryptedRar,
    SevenZip,
    OpenPgp,
    AxCrypt,
    KeePass,
    Luks,
    BitLocker,
    OpenSslSalted,
    HighEntropy(f64),
}

impl CryptoHint {
    pub fn label(self) -> String {
        match self {
            Self::EncryptedZip => "Encrypted ZIP archive (password protected)".into(),
            Self::EncryptedRar => "RAR archive (possibly encrypted)".into(),
            Self::SevenZip => "7z archive (possibly encrypted)".into(),
            Self::OpenPgp => "OpenPGP / GPG encrypted file".into(),
            Self::AxCrypt => "AxCrypt encrypted file".into(),
            Self::KeePass => "KeePass encrypted vault".into(),
            Self::Luks => "LUKS encrypted disc/container".into(),
            Self::BitLocker => "BitLocker encrypted volume".into(),
            Self::OpenSslSalted => "OpenSSL encrypted file (Salted__)".into(),
            Self::HighEntropy(h) => format!("Very high entropy ({h:.2}/8.00 - possible encryption)"),
        }
    }

    pub fn is_strong_crypto(self) -> bool {
        !matches!(self, Self::EncryptedRar | Self::SevenZip)
    }
}

/// Computes Shannon entropy in bits/byte (`0.0` = constant, `8.0` = uniform random/encrypted).
pub fn shannon_entropy(data: &[u8]) -> f64 {
    if data.is_empty() {
        return 0.0;
    }
    let mut freq = [0usize; 256];
    for &b in data {
        freq[b as usize] += 1;
    }
    let len = data.len() as f64;
    let mut ent = 0.0;
    for &c in &freq {
        if c > 0 {
            let p = c as f64 / len;
            ent -= p * p.log2();
        }
    }
    ent
}

/// Checks a 2048-byte sector for known encryption/archive magic headers or suspiciously high entropy.
pub fn inspect_sector_magic_and_entropy(sector: &[u8]) -> Option<CryptoHint> {
    if sector.len() < 16 {
        return None;
    }

    // Encrypted ZIP (PK\x03\x04 with General Purpose Bit Flag bit 0 set)
    if &sector[0..4] == b"PK\x03\x04" {
        return ((sector[6] & 0x01) != 0).then_some(CryptoHint::EncryptedZip);
    }
    // RAR4 / RAR5
    if sector.len() >= 6 && &sector[0..6] == b"Rar!\x1A\x07" {
        return Some(CryptoHint::EncryptedRar);
    }
    // 7-Zip
    if sector[0..6] == [0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C] {
        return Some(CryptoHint::SevenZip);
    }
    // OpenPGP ASCII-armored
    if sector.starts_with(b"-----BEGIN PGP") {
        return Some(CryptoHint::OpenPgp);
    }
    // AxCrypt v1/v2
    if sector[0..8] == [0xC0, 0xB9, 0x07, 0x2E, 0x4F, 0x93, 0xF1, 0x46] {
        return Some(CryptoHint::AxCrypt);
    }
    // KeePass KDB/KDBX
    if sector[0..4] == [0x03, 0xD9, 0xA2, 0x9A] {
        return Some(CryptoHint::KeePass);
    }
    // LUKS
    if &sector[0..6] == b"LUKS\xBA\xBE" {
        return Some(CryptoHint::Luks);
    }
    // BitLocker
    if sector.len() >= 11 && &sector[3..11] == b"-FVE-FS-" {
        return Some(CryptoHint::BitLocker);
    }
    // OpenSSL `Salted__`
    if &sector[0..8] == b"Salted__" {
        return Some(CryptoHint::OpenSslSalted);
    }

    // Ignore well-known unencrypted media/executable headers before running entropy test
    let is_known_plain = sector.starts_with(b"MZ")
        || sector.starts_with(b"\x7FELF")
        || sector.starts_with(b"%PDF")
        || sector.starts_with(&[0xFF, 0xD8, 0xFF])
        || sector.starts_with(&[0x89, 0x50, 0x4E, 0x47])
        || sector.starts_with(b"RIFF")
        || &sector[4..8] == b"ftyp"
        || sector.starts_with(b"ID3")
        || sector.starts_with(b"OggS")
        || sector.starts_with(b"fLaC")
        || sector.starts_with(b"\x1F\x8B");
    if is_known_plain {
        return None;
    }

    let ent = shannon_entropy(sector);
    (ent >= HIGH_ENTROPY_THRESHOLD).then_some(CryptoHint::HighEntropy(ent))
}

/// Samples up to the 8 largest non-media files (`>= 4 KiB`) directly over SCSI/image
/// to catch encrypted containers, password-protected ZIPs, or encrypted photos without obvious extensions.
pub fn inspect_suspicious_files<R: SectorReader>(reader: &mut R, scan: &mut ContentScan) {
    let mut candidates: Vec<(usize, u64)> = scan
        .files
        .iter()
        .enumerate()
        .filter(|(_, f)| {
            matches!(
                f.category,
                FileCategory::Other | FileCategory::Archive | FileCategory::Encrypted
            ) && f.size_bytes >= 4096
                && !f.extents.is_empty()
        })
        .map(|(i, f)| (i, f.size_bytes))
        .collect();

    candidates.sort_by(|a, b| b.1.cmp(&a.1));
    candidates.truncate(8);

    let mut sec = [0u8; SECTOR_2048];
    for (idx, _) in candidates {
        let Some(&(lba, _)) = scan.files[idx].extents.first() else {
            continue;
        };
        if reader.read_sector_2048(lba, &mut sec).is_err() {
            continue;
        }
        if let Some(hint) = inspect_sector_magic_and_entropy(&sec) {
            if hint.is_strong_crypto() {
                scan.files[idx].category = FileCategory::Encrypted;
            }
            scan.crypto_hits
                .push(format!("{} ({})", scan.files[idx].path, hint.label()));
        }
    }
}

/// Checks LBA 0 and LBA 16 on discs with no readable ISO/UDF header to detect
/// whole-disc TrueCrypt / VeraCrypt / LUKS / BitLocker encrypted volumes.
pub fn inspect_raw_encrypted_disc<R: SectorReader>(reader: &mut R) -> Option<CryptoHint> {
    let mut sec = [0u8; SECTOR_2048];
    for lba in [0u64, 16u64] {
        if reader.read_sector_2048(lba, &mut sec).is_ok() {
            if let Some(hint) = inspect_sector_magic_and_entropy(&sec) {
                return Some(hint);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entropy_zero_and_uniform() {
        assert!((shannon_entropy(&[0u8; 2048]) - 0.0).abs() < 0.001);
        let uniform: Vec<u8> = (0..2048).map(|i| (i % 256) as u8).collect();
        assert!((shannon_entropy(&uniform) - 8.0).abs() < 0.001);
    }

    #[test]
    fn detects_crypto_headers_and_high_entropy() {
        let mut zip = [0u8; 2048];
        zip[0..4].copy_from_slice(b"PK\x03\x04");
        zip[6] = 0x01; // encrypted flag
        assert_eq!(
            inspect_sector_magic_and_entropy(&zip),
            Some(CryptoHint::EncryptedZip)
        );
        zip[6] = 0x00; // unencrypted zip ignored
        assert_eq!(inspect_sector_magic_and_entropy(&zip), None);

        let mut ssl = [0u8; 2048];
        ssl[0..8].copy_from_slice(b"Salted__");
        assert_eq!(
            inspect_sector_magic_and_entropy(&ssl),
            Some(CryptoHint::OpenSslSalted)
        );

        let mut luks = [0u8; 2048];
        luks[0..6].copy_from_slice(b"LUKS\xBA\xBE");
        assert_eq!(
            inspect_sector_magic_and_entropy(&luks),
            Some(CryptoHint::Luks)
        );

        let uniform: Vec<u8> = (0..2048).map(|i| (i % 256) as u8).collect();
        assert!(matches!(
            inspect_sector_magic_and_entropy(&uniform),
            Some(CryptoHint::HighEntropy(h)) if h > 7.99
        ));
    }
}
