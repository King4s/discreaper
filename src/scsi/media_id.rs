use crate::disc::DiscFamily;
use crate::scsi::mmc::MmcDrive;
use crate::scsi::ScsiTransport;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchivalRisk {
    HighQuality,
    Medium,
    HighRotRisk,
    Unknown,
}

impl ArchivalRisk {
    pub fn label(self) -> &'static str {
        match self {
            Self::HighQuality => "HIGH QUALITY (low disc-rot risk)",
            Self::Medium => "MEDIUM QUALITY",
            Self::HighRotRisk => "HIGH RISK (rescue first!)",
            Self::Unknown => "Unknown durability",
        }
    }
}

#[derive(Debug, Clone)]
pub struct MediaIdentity {
    pub code: String,
    pub manufacturer: String,
    pub dye_or_type: String,
    pub risk: ArchivalRisk,
    pub source: &'static str,
}

/// Best-effort probe of CD ATIP lead-in code or DVD ADIP / Pre-recorded MID.
pub fn probe_media_id<T: ScsiTransport>(
    drive: &mut MmcDrive<T>,
    family: DiscFamily,
) -> Option<MediaIdentity> {
    match family {
        DiscFamily::Cd => probe_cd_atip(drive),
        DiscFamily::Dvd => probe_dvd_mid(drive),
        _ => None,
    }
}

fn probe_cd_atip<T: ScsiTransport>(drive: &mut MmcDrive<T>) -> Option<MediaIdentity> {
    // READ TOC/PMA/ATIP (0x43), MSF=1, Format 0x04 (ATIP), alloc 28 bytes
    let cdb = [0x43, 0x02, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 28, 0x00];
    let mut buf = [0u8; 28];
    let n = drive.exec_in(&cdb, &mut buf, 10).ok()?;
    if n < 12 {
        return None;
    }
    let m = buf[8];
    let s = buf[9];
    let f = buf[10];
    if m == 0 && s == 0 && f == 0 {
        return None;
    }
    let code = format!("{m:02}m{s:02}s{f:02}f");
    Some(lookup_cd_atip(m, s, f, code))
}

/// Classifies common CD-R/CD-RW ATIP Lead-In start times (MMC Format 0x04).
pub fn lookup_cd_atip(m: u8, s: u8, f: u8, code: String) -> MediaIdentity {
    let (manufacturer, dye_or_type, risk) = match (m, s, f) {
        (97, 24, 0..=9) => ("Taiyo Yuden", "Cyanine (Type 0 - archival reference)", ArchivalRisk::HighQuality),
        (97, 34, 20..=29) => ("Verbatim / Mitsubishi Chemical", "Super Azo (high durability)", ArchivalRisk::HighQuality),
        (97, 27, 50..=59) => ("Mitsui Toatsu / MAM-A", "Phthalocyanine (gold/archival)", ArchivalRisk::HighQuality),
        (97, 24, 10..=19) => ("Sony Corporation", "Cyanine / Phthalocyanine", ArchivalRisk::HighQuality),
        (97, 26, 60..=69) => ("CMC Magnetics", "Phthalocyanine (variable quality)", ArchivalRisk::HighRotRisk),
        (97, 26, 50..=59) => ("Lead Data", "Phthalocyanine", ArchivalRisk::HighRotRisk),
        (97, 27, 20..=29) => ("Princo Corporation", "Phthalocyanine (known for disc-rot)", ArchivalRisk::HighRotRisk),
        (97, 28, 10..=19) => ("Gigastorage", "Phthalocyanine", ArchivalRisk::HighRotRisk),
        (97, 15, 10..=19) => ("Ritek Co.", "Phthalocyanine", ArchivalRisk::Medium),
        (97, 17, 0..=9) => ("Moser Baer India (MBI)", "Phthalocyanine", ArchivalRisk::Medium),
        (97, 22, 60..=69) => ("Acer / BenQ / Daxon", "Phthalocyanine", ArchivalRisk::Medium),
        (97, 25, 30..=39) => ("Optodisc", "Phthalocyanine", ArchivalRisk::HighRotRisk),
        (97, 27, 10..=19) => ("Plasmon Data Systems", "Phthalocyanine", ArchivalRisk::HighRotRisk),
        (97, 26, 40..=49) => ("Fuji / Fuji Film", "Phthalocyanine", ArchivalRisk::Medium),
        (97, 26, 0..=9) => ("CMC Magnetics", "Phthalocyanine", ArchivalRisk::HighRotRisk),
        (97, 32, 10..=19) => ("Prodisc Technology", "Phthalocyanine", ArchivalRisk::Medium),
        (97, 18, 60..=69) => ("SKC / Sunrize", "Cyanine", ArchivalRisk::Medium),
        _ => ("Unknown ATIP manufacturer", "CD-R/RW dye", ArchivalRisk::Unknown),
    };

    MediaIdentity {
        code,
        manufacturer: manufacturer.into(),
        dye_or_type: dye_or_type.into(),
        risk,
        source: "CD ATIP (0x43/04)",
    }
}

fn probe_dvd_mid<T: ScsiTransport>(drive: &mut MmcDrive<T>) -> Option<MediaIdentity> {
    // 1. DVD+R / DVD+RW ADIP (READ DISC STRUCTURE 0xAD, Format 0x11)
    let mut buf = vec![0u8; 260];
    let cdb_adip = [0xAD, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x11, 0x01, 0x04, 0x00, 0x00];
    if let Ok(n) = drive.exec_in(&cdb_adip, &mut buf, 10) {
        if n >= 35 {
            let mid = clean_ascii(&buf[23..35]);
            if !mid.is_empty() {
                return Some(lookup_dvd_mid(&mid, "DVD+R ADIP (0xAD/11)"));
            }
        }
    }

    // 2. DVD-R / DVD-RW Pre-recorded Info in Lead-in (Format 0x0E)
    let mut buf2 = vec![0u8; 2052];
    let cdb_pre = [0xAD, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0E, 0x08, 0x04, 0x00, 0x00];
    if let Ok(n) = drive.exec_in(&cdb_pre, &mut buf2, 10) {
        if n >= 44 {
            let mut mid_bytes = Vec::with_capacity(12);
            // Field ID 3 (bytes 21..27) + Field ID 4 (bytes 29..35) relative to payload offset 4
            if n >= 35 && buf2[20] == 3 && buf2[28] == 4 {
                mid_bytes.extend_from_slice(&buf2[21..27]);
                mid_bytes.extend_from_slice(&buf2[29..35]);
            } else {
                // Fallback scan for known ASCII vendor codes in first 128 bytes
                mid_bytes.extend_from_slice(&buf2[4..n.min(68)]);
            }
            let mid = clean_ascii(&mid_bytes);
            if mid.len() >= 3 {
                return Some(lookup_dvd_mid(&mid, "DVD-R Pre-Rec (0xAD/0E)"));
            }
        }
    }
    None
}

/// Classifies well-known DVD±R/RW Manufacturer ID (MID) strings.
pub fn lookup_dvd_mid(raw_mid: &str, source: &'static str) -> MediaIdentity {
    let upper = raw_mid.to_ascii_uppercase();
    let (manufacturer, dye_or_type, risk) = if upper.contains("TYG") || upper.contains("YUDEN") {
        ("Taiyo Yuden (Japan)", "Reference archival dye", ArchivalRisk::HighQuality)
    } else if upper.contains("MCC") || upper.contains("MKM") {
        ("Verbatim / Mitsubishi Chemical", "AZO dye (high durability)", ArchivalRisk::HighQuality)
    } else if upper.contains("RICOHJPN") {
        ("Ricoh Japan", "High quality DVD+R", ArchivalRisk::HighQuality)
    } else if upper.contains("SONY") {
        ("Sony Corporation", "Good archival quality", ArchivalRisk::HighQuality)
    } else if upper.contains("RITEK") {
        ("Ritek Co.", "Medium quality", ArchivalRisk::Medium)
    } else if upper.contains("PRODISC") {
        ("Prodisc Technology", "Medium quality", ArchivalRisk::Medium)
    } else if upper.contains("MBI") {
        ("Moser Baer India", "Medium quality", ArchivalRisk::Medium)
    } else if upper.contains("CMC MAG") || upper.contains("CMCMAG") {
        ("CMC Magnetics", "Budget media (higher disc-rot risk)", ArchivalRisk::HighRotRisk)
    } else if upper.contains("OPTODISC") {
        ("Optodisc", "Budget media (read error risk)", ArchivalRisk::HighRotRisk)
    } else if upper.contains("PRINCO") {
        ("Princo Corporation", "Known for rapid degradation", ArchivalRisk::HighRotRisk)
    } else {
        ("Unknown DVD manufacturer", "DVD±R/RW dye", ArchivalRisk::Unknown)
    };

    MediaIdentity {
        code: raw_mid.trim().chars().take(16).collect(),
        manufacturer: manufacturer.into(),
        dye_or_type: dye_or_type.into(),
        risk,
        source,
    }
}

fn clean_ascii(bytes: &[u8]) -> String {
    bytes
        .iter()
        .filter(|&&b| (0x20..=0x7E).contains(&b))
        .map(|&b| b as char)
        .collect::<String>()
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_atip_and_dvd_mids() {
        let ty = lookup_cd_atip(97, 24, 1, "97m24s01f".into());
        assert_eq!(ty.risk, ArchivalRisk::HighQuality);
        assert!(ty.manufacturer.contains("Taiyo Yuden"));

        let pr = lookup_cd_atip(97, 27, 25, "97m27s25f".into());
        assert_eq!(pr.risk, ArchivalRisk::HighRotRisk);

        let mcc = lookup_dvd_mid("MCC 004", "ADIP");
        assert_eq!(mcc.risk, ArchivalRisk::HighQuality);

        let cmc = lookup_dvd_mid("CMC MAG E01", "ADIP");
        assert_eq!(cmc.risk, ArchivalRisk::HighRotRisk);
    }
}
