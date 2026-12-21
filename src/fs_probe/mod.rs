pub mod entropy;
pub mod iso9660;
pub mod udf;

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::disc::{extract_cd_user_data_2048, DiscInfo, TrackInfo};
use crate::scsi::mmc::MmcDrive;
use crate::scsi::ScsiTransport;
use crate::timestamp::FileTimestamp;

pub const SECTOR_2048: usize = 2048;

/// Unified 2048-byte sector reader used for raw drive probing and image analysis.
pub trait SectorReader {
    fn read_sector_2048(&mut self, lba: u64, out: &mut [u8]) -> Result<(), String>;
}

/// Reads 2048-byte data sectors directly over SPTI with a short timeout so scratched dirs fail fast.
pub struct DriveSectorReader<'a, T: ScsiTransport> {
    pub drive: &'a mut MmcDrive<T>,
}

impl<'a, T: ScsiTransport> SectorReader for DriveSectorReader<'a, T> {
    fn read_sector_2048(&mut self, lba: u64, out: &mut [u8]) -> Result<(), String> {
        if out.len() < SECTOR_2048 {
            return Err("Output buffer smaller than 2048 bytes".into());
        }
        let lba32 = u32::try_from(lba).map_err(|_| "LBA exceeds u32".to_string())?;
        self.drive
            .read_data_sectors(lba32, 1, false, &mut out[..SECTOR_2048], 8)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

/// Reads 2048-byte logical sectors from a dumped `.iso` (2048 B/s) or `.bin` (2352 B/s).
pub struct ImageSectorReader {
    file: File,
    sector_size: u64,
    scratch: Vec<u8>,
}

impl ImageSectorReader {
    pub fn open(path: &Path, sector_size: u64) -> std::io::Result<Self> {
        let file = File::open(path)?;
        Ok(Self {
            file,
            sector_size: sector_size.max(SECTOR_2048 as u64),
            scratch: vec![0u8; sector_size.max(SECTOR_2048 as u64) as usize],
        })
    }
}

impl SectorReader for ImageSectorReader {
    fn read_sector_2048(&mut self, lba: u64, out: &mut [u8]) -> Result<(), String> {
        if out.len() < SECTOR_2048 {
            return Err("Output buffer smaller than 2048 bytes".into());
        }
        let off = lba
            .checked_mul(self.sector_size)
            .ok_or_else(|| "Offset overflow".to_string())?;
        self.file
            .seek(SeekFrom::Start(off))
            .map_err(|e| e.to_string())?;
        if self.sector_size == SECTOR_2048 as u64 {
            self.file
                .read_exact(&mut out[..SECTOR_2048])
                .map_err(|e| e.to_string())
        } else {
            self.file
                .read_exact(&mut self.scratch[..self.sector_size as usize])
                .map_err(|e| e.to_string())?;
            if let Some(payload) = extract_cd_user_data_2048(&self.scratch) {
                out[..SECTOR_2048].copy_from_slice(payload);
                Ok(())
            } else {
                Err(format!("Invalid/non-data raw CD sector at LBA {lba}"))
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileCategory {
    Photo,
    Video,
    Audio,
    Archive,
    Encrypted,
    Other,
}

impl FileCategory {
    pub fn tag(self) -> &'static str {
        match self {
            Self::Photo => "IMG ",
            Self::Video => "VID ",
            Self::Audio => "AUD ",
            Self::Archive => "ARC ",
            Self::Encrypted => "ENC ",
            Self::Other => "FILE",
        }
    }
}

#[derive(Debug, Clone)]
pub struct DiscFile {
    pub path: String,
    pub size_bytes: u64,
    /// `(start_lba, sector_count)` extents on disc/image.
    pub extents: Vec<(u64, u64)>,
    pub category: FileCategory,
    pub timestamp: Option<FileTimestamp>,
}

impl DiscFile {
    #[allow(dead_code)]
    pub fn total_sectors(&self) -> u64 {
        self.extents.iter().map(|(_, c)| *c).sum()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentVerdict {
    DumpMedia,
    EncryptedOrArchive,
    SkipMusic,
    OtherData,
    Unknown,
}

impl ContentVerdict {
    pub fn label(self) -> &'static str {
        match self {
            Self::DumpMedia => "DUMP (photos/videos found)",
            Self::EncryptedOrArchive => "DUMP (encrypted data / archives found!)",
            Self::SkipMusic => "SKIP (music only)",
            Self::OtherData => "SKIP (no photos/videos/encrypted data)",
            Self::Unknown => "UNKNOWN (filesystem unreadable)",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ContentScan {
    pub filesystem: String,
    pub volume_label: String,
    pub creation_date: Option<String>,
    pub creation_timestamp: Option<FileTimestamp>,
    pub publisher_or_app: Option<String>,
    pub is_dvd_video: bool,
    pub is_vcd_svcd: bool,
    pub files: Vec<DiscFile>,
    pub photo_count: usize,
    pub video_count: usize,
    pub audio_count: usize,
    pub archive_count: usize,
    pub encrypted_count: usize,
    pub other_count: usize,
    pub crypto_hits: Vec<String>,
    pub top_extensions: Vec<(String, usize)>,
    pub scan_errors: usize,
    pub verdict: ContentVerdict,
    pub verdict_reason: String,
}

impl Default for ContentVerdict {
    fn default() -> Self {
        Self::Unknown
    }
}

pub fn classify_path(path: &str) -> FileCategory {
    let lower = path.to_ascii_lowercase();
    let ext = lower
        .rsplit('.')
        .next()
        .filter(|e| *e != lower && !e.contains('/') && !e.contains('\\'))
        .unwrap_or("");

    if matches!(
        ext,
        "jpg" | "jpeg" | "jpe" | "png" | "gif" | "bmp" | "tif" | "tiff" | "webp" | "heic"
            | "cr2" | "cr3" | "nef" | "nrw" | "arw" | "dng" | "orf" | "rw2" | "raf" | "sr2"
            | "psd"
    ) {
        return FileCategory::Photo;
    }
    if matches!(
        ext,
        "mp4" | "m4v" | "avi" | "mov" | "mpg" | "mpeg" | "m2v" | "vob" | "wmv" | "asf"
            | "mkv" | "mts" | "m2ts" | "ts" | "3gp" | "3g2" | "flv" | "webm" | "dv" | "divx"
            | "dat"
    ) {
        // Only treat `.dat` as video inside VCD/SVCD folders
        if ext == "dat" && !lower.contains("mpegav/") && !lower.contains("mpeg2/") {
            return FileCategory::Other;
        }
        return FileCategory::Video;
    }
    if matches!(
        ext,
        "mp3" | "flac" | "wav" | "wma" | "m4a" | "aac" | "ogg" | "opus" | "ape" | "aif" | "aiff"
            | "cda"
    ) {
        return FileCategory::Audio;
    }
    if matches!(
        ext,
        "tc" | "hc" | "gpg" | "pgp" | "asc" | "axx" | "aes" | "enc" | "crypt" | "crypted"
            | "locked" | "kdb" | "kdbx" | "age" | "pfx" | "p12" | "pgd" | "bc" | "nc" | "cpt"
            | "safe" | "vault"
    ) {
        return FileCategory::Encrypted;
    }
    if matches!(
        ext,
        "zip" | "rar" | "7z" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "cab" | "ace" | "arj"
            | "iso" | "nrg" | "mdf" | "dmg" | "vhd" | "vhdx"
    ) {
        return FileCategory::Archive;
    }
    FileCategory::Other
}

/// Scans ISO 9660/Joliet (multisession aware) and UDF without mounting through Windows.
pub fn scan_content<R: SectorReader>(
    reader: &mut R,
    session_start_lba: u64,
    tracks: &[TrackInfo],
    max_dir_sectors: usize,
) -> ContentScan {
    // Immediate Audio-CD detection from TOC
    if !tracks.is_empty() && tracks.iter().all(|t| !t.is_data) {
        return ContentScan {
            filesystem: "Audio CD (CD-DA)".into(),
            volume_label: "AUDIO_CD".into(),
            audio_count: tracks.len(),
            verdict: ContentVerdict::SkipMusic,
            verdict_reason: format!("Pure audio CD ({} audio tracks, 0 data tracks)", tracks.len()),
            ..Default::default()
        };
    }

    let iso_res = iso9660::scan_iso9660(reader, session_start_lba, max_dir_sectors);
    let need_udf = match &iso_res {
        None => true,
        Some(s) => s.files.is_empty() || s.files.iter().all(|f| f.path.eq_ignore_ascii_case("readme.txt")),
    };
    let udf_res = if need_udf {
        udf::scan_udf(reader, max_dir_sectors)
    } else {
        None
    };

    let mut scan = match (iso_res, udf_res) {
        (Some(mut iso), Some(mut udf)) => {
            if udf.files.len() >= iso.files.len() && !udf.files.is_empty() {
                if udf.creation_timestamp.is_none() {
                    udf.creation_timestamp = iso.creation_timestamp;
                    udf.creation_date = iso.creation_date.clone();
                }
                udf
            } else {
                if iso.creation_timestamp.is_none() {
                    iso.creation_timestamp = udf.creation_timestamp;
                    iso.creation_date = udf.creation_date.clone();
                }
                iso
            }
        }
        (Some(iso), None) => iso,
        (None, Some(udf)) => udf,
        (None, None) => {
            if let Some(hint) = entropy::inspect_raw_encrypted_disc(reader) {
                return ContentScan {
                    filesystem: "Raw/unknown (possible encryption)".into(),
                    crypto_hits: vec![hint.label()],
                    verdict: ContentVerdict::EncryptedOrArchive,
                    verdict_reason: format!("Possible encrypted raw disc: {}", hint.label()),
                    ..Default::default()
                };
            }
            return ContentScan {
                filesystem: "Unknown/unreadable".into(),
                verdict: ContentVerdict::Unknown,
                verdict_reason: "Neither ISO 9660 nor UDF could be read (possibly scratched header)".into(),
                ..Default::default()
            };
        }
    };

    entropy::inspect_suspicious_files(reader, &mut scan);
    finalize_scan(&mut scan);
    scan
}

pub(crate) fn finalize_scan(scan: &mut ContentScan) {
    scan.photo_count = 0;
    scan.video_count = 0;
    scan.audio_count = 0;
    scan.archive_count = 0;
    scan.encrypted_count = 0;
    scan.other_count = 0;
    scan.is_dvd_video = false;
    scan.is_vcd_svcd = false;

    let mut ext_counts: HashMap<String, usize> = HashMap::new();

    for f in &scan.files {
        let lower = f.path.to_ascii_lowercase();
        let ext = lower
            .rsplit('.')
            .next()
            .filter(|e| *e != lower && !e.contains('/') && !e.contains('\\') && e.len() <= 8)
            .map(|e| format!(".{e}"))
            .unwrap_or_else(|| "(none)".into());
        *ext_counts.entry(ext).or_insert(0) += 1;

        if lower.starts_with("video_ts/") || lower.contains("/video_ts/") {
            scan.is_dvd_video = true;
        }
        if lower.starts_with("mpegav/")
            || lower.starts_with("mpeg2/")
            || lower.contains("/mpegav/")
            || lower.contains("/mpeg2/")
        {
            scan.is_vcd_svcd = true;
        }
        match f.category {
            FileCategory::Photo => scan.photo_count += 1,
            FileCategory::Video => scan.video_count += 1,
            FileCategory::Audio => scan.audio_count += 1,
            FileCategory::Archive => scan.archive_count += 1,
            FileCategory::Encrypted => scan.encrypted_count += 1,
            FileCategory::Other => scan.other_count += 1,
        }
    }

    let mut top: Vec<(String, usize)> = ext_counts.into_iter().collect();
    top.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    top.truncate(8);
    scan.top_extensions = top;

    if scan.is_dvd_video {
        scan.verdict = ContentVerdict::DumpMedia;
        scan.verdict_reason = format!(
            "DVD-Video found ({} video files, {} photos)",
            scan.video_count, scan.photo_count
        );
    } else if scan.is_vcd_svcd {
        scan.verdict = ContentVerdict::DumpMedia;
        scan.verdict_reason = format!(
            "VCD/SVCD video found ({} video files)",
            scan.video_count
        );
    } else if scan.photo_count > 0 || scan.video_count > 0 {
        scan.verdict = ContentVerdict::DumpMedia;
        let extra = if scan.encrypted_count > 0 || scan.archive_count > 0 {
            format!(" + {} encrypted, {} archives", scan.encrypted_count, scan.archive_count)
        } else {
            String::new()
        };
        scan.verdict_reason = format!(
            "{} photos, {} videos{extra} ({} audio, {} other)",
            scan.photo_count, scan.video_count, scan.audio_count, scan.other_count
        );
    } else if scan.encrypted_count > 0 || scan.archive_count > 0 || !scan.crypto_hits.is_empty() {
        scan.verdict = ContentVerdict::EncryptedOrArchive;
        scan.verdict_reason = format!(
            "Possible hidden/encrypted media ({} encrypted, {} archives, {} hits) - DO NOT SKIP!",
            scan.encrypted_count,
            scan.archive_count,
            scan.crypto_hits.len()
        );
    } else if scan.audio_count > 0 {
        scan.verdict = ContentVerdict::SkipMusic;
        scan.verdict_reason = format!(
            "Music only ({} audio files, 0 photos/videos/encrypted)",
            scan.audio_count
        );
    } else if scan.other_count > 0 {
        scan.verdict = ContentVerdict::OtherData;
        scan.verdict_reason = format!(
            "No photos/videos/encrypted data ({} other files)",
            scan.other_count
        );
    } else {
        scan.verdict = ContentVerdict::Unknown;
        scan.verdict_reason = "No files could be read from the filesystem".into();
    }
}

/// Computes a stable 16-hex-char SHA-256 fingerprint for auto-resume across drives and sessions.
pub fn compute_disc_fingerprint<R: SectorReader>(
    disc: &DiscInfo,
    reader: &mut R,
    session_start_lba: u64,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(disc.profile.code.to_be_bytes());
    hasher.update(disc.total_sectors.to_be_bytes());
    hasher.update(session_start_lba.to_be_bytes());
    for t in &disc.tracks {
        hasher.update([t.number, u8::from(t.is_data)]);
        hasher.update(t.start_lba.to_be_bytes());
        hasher.update(t.end_lba.to_be_bytes());
    }

    let mut sec = [0u8; SECTOR_2048];
    for lba in [session_start_lba + 16, 16, 256] {
        if reader.read_sector_2048(lba, &mut sec).is_ok() {
            hasher.update(lba.to_be_bytes());
            hasher.update(sec);
        }
    }

    let digest = hasher.finalize();
    let mut hex = String::with_capacity(16);
    for b in &digest[..8] {
        hex.push_str(&format!("{b:02x}"));
    }
    hex
}
