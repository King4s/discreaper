use std::fmt;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use crate::scsi::mmc::{CapabilitiesPage, InquiryData, MmcDrive, RAW_CD_SECTOR_SIZE};
use crate::scsi::{ScsiError, ScsiTransport, SenseClass};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscFamily {
    Cd,
    Dvd,
    Bd,
    Unknown,
}

impl DiscFamily {
    /// Approximate 1x data rate in KB/s for `SET CD SPEED` (0xBB).
    pub fn speed_1x_kbps(self) -> u16 {
        match self {
            Self::Cd => 176,
            Self::Dvd => 1385,
            Self::Bd => 4496,
            Self::Unknown => 176,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Cd => "CD",
            Self::Dvd => "DVD",
            Self::Bd => "Blu-ray",
            Self::Unknown => "Unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiscProfile {
    pub code: u16,
}

impl DiscProfile {
    pub fn name(self) -> &'static str {
        match self.code {
            0x0008 => "CD-ROM",
            0x0009 => "CD-R",
            0x000A => "CD-RW",
            0x0010 => "DVD-ROM",
            0x0011 => "DVD-R (Sequential)",
            0x0012 => "DVD-RAM",
            0x0013 => "DVD-RW (Restricted Overwrite)",
            0x0014 => "DVD-RW (Sequential)",
            0x0015 => "DVD-R DL (Sequential)",
            0x0016 => "DVD-R DL (Layer Jump)",
            0x0017 => "DVD-RW DL",
            0x001A => "DVD+RW",
            0x001B => "DVD+R",
            0x002A => "DVD+RW DL",
            0x002B => "DVD+R DL",
            0x0040 => "BD-ROM",
            0x0041 => "BD-R (SRM)",
            0x0042 => "BD-R (RRM)",
            0x0043 => "BD-RE",
            0x0000 => "None / unknown profile",
            _ => "Optical media",
        }
    }

    pub fn family(self) -> DiscFamily {
        match self.code {
            0x0008..=0x000A => DiscFamily::Cd,
            0x0010..=0x002F => DiscFamily::Dvd,
            0x0040..=0x004F => DiscFamily::Bd,
            _ => DiscFamily::Unknown,
        }
    }
}

impl fmt::Display for DiscProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (0x{:04X})", self.name(), self.code)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrackInfo {
    pub number: u8,
    pub is_data: bool,
    pub start_lba: u32,
    pub end_lba: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadMode {
    Data2048,
    RawCd2352,
    RawCd2352C2,
}

impl ReadMode {
    /// Bytes written to the output image file per sector.
    pub fn image_sector_size(self) -> usize {
        match self {
            Self::Data2048 => 2048,
            Self::RawCd2352 | Self::RawCd2352C2 => RAW_CD_SECTOR_SIZE,
        }
    }

    /// Bytes transferred per sector over SCSI (includes 294 B C2 when enabled).
    pub fn wire_sector_size(self) -> usize {
        match self {
            Self::Data2048 => 2048,
            Self::RawCd2352 => RAW_CD_SECTOR_SIZE,
            Self::RawCd2352C2 => crate::scsi::mmc::RAW_CD_C2_SECTOR_SIZE,
        }
    }

    pub fn includes_c2(self) -> bool {
        matches!(self, Self::RawCd2352C2)
    }

    pub fn is_raw_cd(self) -> bool {
        matches!(self, Self::RawCd2352 | Self::RawCd2352C2)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Data2048 => "data-2048",
            Self::RawCd2352 => "raw-2352",
            Self::RawCd2352C2 => "raw-2352+c2",
        }
    }

    #[allow(dead_code)]
    pub fn parse_label(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "data" | "data-2048" | "2048" | "iso" => Some(Self::Data2048),
            "raw" | "raw-2352" | "2352" | "bin" => Some(Self::RawCd2352),
            "raw-c2" | "raw-2352+c2" | "c2" | "2352+c2" => Some(Self::RawCd2352C2),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestedMode {
    Auto,
    Data2048,
    RawCd2352,
    RawCd2352C2,
}

#[derive(Debug, Clone)]
pub struct DiscInfo {
    pub device_path: String,
    pub inquiry: InquiryData,
    pub profile: DiscProfile,
    pub capabilities: CapabilitiesPage,
    pub total_sectors: u64,
    pub block_size: u32,
    pub capacity_source: String,
    pub capacity_is_estimated: bool,
    pub tracks: Vec<TrackInfo>,
    pub warnings: Vec<String>,
}

impl DiscInfo {
    pub fn has_audio_track(&self) -> bool {
        self.tracks.iter().any(|t| !t.is_data)
    }

    #[allow(dead_code)]
    pub fn has_data_track(&self) -> bool {
        self.tracks.iter().any(|t| t.is_data)
    }

    #[allow(dead_code)]
    pub fn is_mixed_mode(&self) -> bool {
        self.has_audio_track() && self.has_data_track()
    }

    #[allow(dead_code)]
    pub fn estimated_bytes(&self, mode: ReadMode) -> u64 {
        self.total_sectors * mode.image_sector_size() as u64
    }

    pub fn resolve_read_mode(&self, req: RequestedMode, output_path: &Path) -> ReadMode {
        match req {
            RequestedMode::Data2048 => return ReadMode::Data2048,
            RequestedMode::RawCd2352 => return ReadMode::RawCd2352,
            RequestedMode::RawCd2352C2 => {
                if self.capabilities.c2_pointers_supported {
                    return ReadMode::RawCd2352C2;
                }
                return ReadMode::RawCd2352;
            }
            RequestedMode::Auto => {}
        }

        let ext = output_path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();

        if self.profile.family() == DiscFamily::Dvd || self.profile.family() == DiscFamily::Bd {
            return ReadMode::Data2048;
        }
        if ext == "bin" || self.has_audio_track() {
            if self.capabilities.c2_pointers_supported {
                ReadMode::RawCd2352C2
            } else {
                ReadMode::RawCd2352
            }
        } else {
            ReadMode::Data2048
        }
    }
}

/// Waits for `TEST UNIT READY`, tolerating spin-up and Unit Attention transitions.
pub fn wait_until_ready<T: ScsiTransport>(
    drive: &mut MmcDrive<T>,
    timeout: Duration,
) -> Result<(), ScsiError> {
    let start = Instant::now();
    loop {
        match drive.test_unit_ready() {
            Ok(()) => return Ok(()),
            Err(e) => match e.sense_class() {
                Some(SenseClass::NoMedium) => return Err(e),
                Some(SenseClass::NotReadyBecomingReady | SenseClass::UnitAttention)
                    if start.elapsed() < timeout =>
                {
                    thread::sleep(Duration::from_millis(500));
                }
                _ if start.elapsed() < Duration::from_secs(2) => {
                    thread::sleep(Duration::from_millis(300));
                }
                _ => return Err(e),
            },
        }
    }
}

/// Executes the full multi-stage disc discovery cascade without giving up on damaged TOC/capacity.
pub fn probe_disc<T: ScsiTransport>(
    drive: &mut MmcDrive<T>,
    override_sectors: Option<u64>,
) -> Result<DiscInfo, ScsiError> {
    let mut warnings = Vec::new();
    let inquiry = drive.inquiry().unwrap_or_else(|e| {
        warnings.push(format!("INQUIRY failed: {e}"));
        InquiryData::default()
    });

    if let Err(e) = wait_until_ready(drive, Duration::from_secs(15)) {
        if e.sense_class() == Some(SenseClass::NoMedium) {
            return Err(e);
        }
        warnings.push(format!("Drive not fully ready: {e}"));
    }

    let profile_code = drive.get_configuration_profile().unwrap_or_else(|e| {
        warnings.push(format!("GET CONFIGURATION failed: {e}"));
        0
    });
    let profile = DiscProfile { code: profile_code };

    let capabilities = drive.read_capabilities_page().unwrap_or_else(|e| {
        warnings.push(format!("MODE SENSE (0x2A) failed: {e}"));
        CapabilitiesPage::default()
    });

    let mut total_sectors: Option<u64> = None;
    let mut block_size: u32 = 2048;
    let mut capacity_source = String::new();
    let mut capacity_is_estimated = false;

    if let Some(forced) = override_sectors {
        total_sectors = Some(forced);
        capacity_source = "User override (--sectors)".into();
    }

    if total_sectors.is_none() {
        match drive.read_capacity() {
            Ok((last_lba, blk)) if last_lba > 0 && last_lba != u32::MAX => {
                total_sectors = Some(last_lba as u64 + 1);
                if blk > 0 {
                    block_size = blk;
                }
                capacity_source = "READ CAPACITY (0x25)".into();
            }
            Ok(_) => warnings.push("READ CAPACITY returned empty/invalid size".into()),
            Err(e) => warnings.push(format!("READ CAPACITY failed: {e}")),
        }
    }

    let mut tracks = Vec::new();
    let mut toc_lead_out = None;
    match drive.read_toc() {
        Ok((raw_tracks, lead_out)) => {
            toc_lead_out = lead_out;
            for (idx, rt) in raw_tracks.iter().enumerate() {
                let end = raw_tracks
                    .get(idx + 1)
                    .map(|next| next.start_lba)
                    .or(lead_out)
                    .unwrap_or(rt.start_lba);
                tracks.push(TrackInfo {
                    number: rt.track_number,
                    is_data: rt.is_data(),
                    start_lba: rt.start_lba,
                    end_lba: end,
                });
            }
        }
        Err(e) => {
            if profile.family() == DiscFamily::Cd || profile.family() == DiscFamily::Unknown {
                warnings.push(format!("READ TOC failed: {e}"));
            }
        }
    }

    if total_sectors.is_none() {
        if let Some(lo) = toc_lead_out.filter(|&v| v > 0) {
            total_sectors = Some(lo as u64);
            capacity_source = "READ TOC Lead-Out (0xAA)".into();
        }
    }

    if total_sectors.is_none() {
        if let Ok(track_end) = drive.read_track_info_last() {
            if track_end > 0 {
                total_sectors = Some(track_end);
                capacity_source = "READ TRACK INFO (0x52)".into();
                capacity_is_estimated = true;
            }
        }
    }

    if total_sectors.is_none() && profile.family() == DiscFamily::Dvd {
        if let Ok(phys) = drive.read_dvd_physical_format() {
            if let Some(sectors) = phys.estimated_sectors() {
                total_sectors = Some(sectors);
                capacity_source = if phys.is_dual_layer {
                    "DVD Physical Format DL (estimated)".into()
                } else {
                    "DVD Physical Format SL".into()
                };
                capacity_is_estimated = true;
            }
        }
    }

    let final_sectors = match total_sectors {
        Some(s) if s > 0 => s,
        _ => {
            capacity_is_estimated = true;
            match profile.family() {
                DiscFamily::Cd => {
                    capacity_source = "Safe CD fallback limit (80 min)".into();
                    360_000
                }
                DiscFamily::Dvd => {
                    capacity_source = "Safe DVD fallback limit (SL)".into();
                    2_297_888
                }
                DiscFamily::Bd => {
                    capacity_source = "Safe BD fallback limit (SL)".into();
                    12_219_392
                }
                DiscFamily::Unknown => {
                    capacity_source = "Default fallback limit".into();
                    360_000
                }
            }
        }
    };

    if capacity_is_estimated {
        warnings.push(
            "Capacity is estimated - the engine will truncate cleanly if the drive reports LBA out of range."
                .into(),
        );
    }

    Ok(DiscInfo {
        device_path: drive.device_path().to_string(),
        inquiry,
        profile,
        capabilities,
        total_sectors: final_sectors,
        block_size,
        capacity_source,
        capacity_is_estimated,
        tracks,
        warnings,
    })
}

/// Converts an LBA offset to CD MSF (`MM:SS:FF`, 75 frames/sec).
pub fn lba_to_msf(lba: u32) -> (u32, u32, u32) {
    let frames = lba % 75;
    let total_secs = lba / 75;
    let secs = total_secs % 60;
    let mins = total_secs / 60;
    (mins, secs, frames)
}

/// Generates a standard `.cue` sheet for a raw 2352-byte CD image.
pub fn generate_cue_sheet(bin_filename: &str, disc: &DiscInfo) -> String {
    let mut out = format!("FILE \"{bin_filename}\" BINARY\n");
    if disc.tracks.is_empty() {
        let mode = if disc.has_audio_track() {
            "AUDIO"
        } else {
            "MODE1/2352"
        };
        out.push_str(&format!("  TRACK 01 {mode}\n"));
        out.push_str("    INDEX 01 00:00:00\n");
        return out;
    }

    for t in &disc.tracks {
        let mode = if t.is_data { "MODE1/2352" } else { "AUDIO" };
        let (m, s, f) = lba_to_msf(t.start_lba);
        out.push_str(&format!("  TRACK {:02} {mode}\n", t.number));
        out.push_str(&format!("    INDEX 01 {m:02}:{s:02}:{f:02}\n"));
    }
    out
}

/// Extracts 2048-byte user data payload from a raw 2352-byte CD sector.
/// Supports Mode 1 (offset 16) and Mode 2 Form 1 (offset 24).
pub fn extract_cd_user_data_2048(raw_2352: &[u8]) -> Option<&[u8]> {
    const SYNC: [u8; 12] = [
        0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00,
    ];
    if raw_2352.len() < RAW_CD_SECTOR_SIZE || raw_2352[..12] != SYNC {
        return None;
    }
    let mode = raw_2352[15];
    match mode {
        // Mode 1: 12 sync + 4 header + 2048 data + 4 EDC + 8 zero + 276 ECC
        0x01 => Some(&raw_2352[16..16 + 2048]),
        // Mode 2: 12 sync + 4 header + 8 subheader + 2048 data (Form 1)
        0x02 => {
            let submode = raw_2352[18];
            let is_form2 = (submode & 0x20) != 0;
            if is_form2 {
                None
            } else {
                Some(&raw_2352[24..24 + 2048])
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cue_sheet_generation_formats_msf() {
        let disc = DiscInfo {
            device_path: r"\\.\E:".into(),
            inquiry: InquiryData::default(),
            profile: DiscProfile { code: 0x0008 },
            capabilities: CapabilitiesPage::default(),
            total_sectors: 20_000,
            block_size: 2048,
            capacity_source: "test".into(),
            capacity_is_estimated: false,
            tracks: vec![
                TrackInfo {
                    number: 1,
                    is_data: true,
                    start_lba: 0,
                    end_lba: 4575,
                },
                TrackInfo {
                    number: 2,
                    is_data: false,
                    start_lba: 4575, // 01:01:00
                    end_lba: 20_000,
                },
            ],
            warnings: Vec::new(),
        };
        let cue = generate_cue_sheet("backup.bin", &disc);
        assert!(cue.contains("FILE \"backup.bin\" BINARY"));
        assert!(cue.contains("TRACK 01 MODE1/2352"));
        assert!(cue.contains("INDEX 01 00:00:00"));
        assert!(cue.contains("TRACK 02 AUDIO"));
        assert!(cue.contains("INDEX 01 01:01:00"));
    }

    #[test]
    fn extract_mode1_and_mode2_form1() {
        let mut raw = vec![0u8; 2352];
        raw[..12].copy_from_slice(&[
            0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00,
        ]);
        // Mode 1
        raw[15] = 0x01;
        raw[16] = 0xDE;
        raw[16 + 2047] = 0xAD;
        let data1 = extract_cd_user_data_2048(&raw).unwrap();
        assert_eq!(data1[0], 0xDE);
        assert_eq!(data1[2047], 0xAD);

        // Mode 2 Form 1
        raw[15] = 0x02;
        raw[18] = 0x00;
        raw[24] = 0xBE;
        raw[24 + 2047] = 0xEF;
        let data2 = extract_cd_user_data_2048(&raw).unwrap();
        assert_eq!(data2[0], 0xBE);
        assert_eq!(data2[2047], 0xEF);

        // Mode 2 Form 2 rejected
        raw[18] = 0x20;
        assert!(extract_cd_user_data_2048(&raw).is_none());

        // Broken sync rejected
        raw[0] = 0xFF;
        assert!(extract_cd_user_data_2048(&raw).is_none());
    }

    #[test]
    fn resolve_mode_auto_rules() {
        let mut disc = DiscInfo {
            device_path: r"\\.\E:".into(),
            inquiry: InquiryData::default(),
            profile: DiscProfile { code: 0x0010 }, // DVD-ROM
            capabilities: CapabilitiesPage {
                c2_pointers_supported: true,
                ..Default::default()
            },
            total_sectors: 1000,
            block_size: 2048,
            capacity_source: "test".into(),
            capacity_is_estimated: false,
            tracks: Vec::new(),
            warnings: Vec::new(),
        };
        assert_eq!(
            disc.resolve_read_mode(RequestedMode::Auto, Path::new("movie.iso")),
            ReadMode::Data2048
        );

        disc.profile = DiscProfile { code: 0x0008 }; // CD-ROM
        disc.tracks.push(TrackInfo {
            number: 1,
            is_data: false,
            start_lba: 0,
            end_lba: 1000,
        });
        assert_eq!(
            disc.resolve_read_mode(RequestedMode::Auto, Path::new("cd.iso")),
            ReadMode::RawCd2352C2
        );
    }
}
