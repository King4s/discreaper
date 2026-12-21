mod parsers;

pub use parsers::{
    detect_bytes_date, detect_date_from_name, detect_file_internal_date, is_historical_mtime,
};
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::time::SystemTime;

use anyhow::{anyhow, Result};

use crate::fs_probe::iso9660::parse_iso_volume_ts;
use crate::fs_probe::udf::{parse_udf_ts, tag_id};
use crate::fs_probe::{scan_content, DriveSectorReader, ImageSectorReader, SectorReader, SECTOR_2048};
use crate::scsi::mmc::MmcDrive;
use crate::scsi::normalize_drive_path;
use crate::scsi::spti::SptiTransport;
use crate::timestamp::{
    inject_jpeg_exif_if_missing, set_file_timestamps, stamp_path_dates, stamp_video_creation_time,
    FileTimestamp,
};

const MAC_EPOCH_DELTA: i64 = 2_082_844_800; // Seconds between 1904-01-01 and 1970-01-01
const MIN_HISTORICAL_AGE_SECS: i64 = 48 * 3600;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedDate {
    pub timestamp: FileTimestamp,
    pub source: String,
}

#[derive(Debug, Clone, Default)]
pub struct ImageDateIndex {
    pub volume_date: Option<DetectedDate>,
    /// `(start_lba, end_lba_exclusive, timestamp, source_label)`
    pub extent_dates: Vec<(u64, u64, FileTimestamp, String)>,
}

impl ImageDateIndex {
    pub fn lookup_lba(&self, lba: u64) -> Option<DetectedDate> {
        for (start, end, ts, src) in &self.extent_dates {
            if lba >= *start && lba < *end {
                return Some(DetectedDate {
                    timestamp: *ts,
                    source: src.clone(),
                });
            }
        }
        self.volume_date.clone()
    }
}

#[derive(Debug, Clone, Default)]
pub struct AutoStampSummary {
    pub stamped_files: usize,
    pub videos_stamped: usize,
    pub jpegs_exif_added: usize,
    pub unresolved_files: usize,
    pub sources_used: Vec<String>,
    pub errors: Vec<String>,
}

/// Scans an `.iso`/`.bin` image for filesystem volume dates and per-file extent timestamps,
/// falling back to a raw sector scan for ISO 9660 / UDF descriptors if the directory tree is damaged.
pub fn index_image_dates(image_path: &Path, sector_size: u64) -> ImageDateIndex {
    let mut idx = ImageDateIndex::default();
    let Ok(mut reader) = ImageSectorReader::open(image_path, sector_size) else {
        return idx;
    };
    let scan = scan_content(&mut reader, 0, &[], 512);
    let fs_name = if scan.filesystem.is_empty() {
        "disc".to_string()
    } else {
        scan.filesystem.clone()
    };

    for f in &scan.files {
        if let Some(ts) = f.timestamp {
            if ts.year >= 1980 && ts.year <= 2035 {
                let lbl = format!("{fs_name} file");
                for &(start, cnt) in &f.extents {
                    if cnt > 0 {
                        idx.extent_dates.push((start, start + cnt, ts, lbl.clone()));
                    }
                }
            }
        }
    }

    if let Some(ts) = scan.creation_timestamp.filter(|t| t.year >= 1980 && t.year <= 2035) {
        idx.volume_date = Some(DetectedDate {
            timestamp: ts,
            source: format!("{fs_name} volume"),
        });
    } else if let Some(raw_det) = scan_raw_disc_volume_date(&mut reader, 512) {
        idx.volume_date = Some(raw_det);
    }

    idx
}

/// Probes a live optical drive (`E:` or `\\.\E:`) for its original ISO 9660 / UDF disc date.
pub fn detect_live_disc_date(drive: &str) -> Result<Option<DetectedDate>> {
    let dev = normalize_drive_path(drive)?;
    let transport = SptiTransport::open(&dev).map_err(|e| anyhow!(e))?;
    let mut mmc = MmcDrive::new(transport);
    let ses = mmc.read_last_session_start().unwrap_or(0) as u64;
    let mut reader = DriveSectorReader { drive: &mut mmc };

    let scan = scan_content(&mut reader, ses, &[], 256);
    if let Some(ts) = scan.creation_timestamp.filter(|t| t.year >= 1980 && t.year <= 2035) {
        return Ok(Some(DetectedDate {
            timestamp: ts,
            source: format!("{} volume", scan.filesystem),
        }));
    }
    if let Some(earliest) = scan
        .files
        .iter()
        .filter_map(|f| f.timestamp)
        .filter(|t| t.year >= 1980 && t.year <= 2035)
        .min()
    {
        return Ok(Some(DetectedDate {
            timestamp: earliest,
            source: format!("{} file", scan.filesystem),
        }));
    }
    Ok(scan_raw_disc_volume_date_fast(&mut reader, 300))
}

fn scan_raw_disc_volume_date_fast<R: SectorReader>(
    reader: &mut R,
    max_lba: u64,
) -> Option<DetectedDate> {
    let mut sec = [0u8; SECTOR_2048];
    // Fast probe of standard ISO 9660 (16..32) and UDF AVDP/VDS (256..280) locations first
    for lba in (16..32u64).chain(256..280u64) {
        if reader.read_sector_2048(lba, &mut sec).is_ok() {
            if let Some(det) = parse_volume_sector_date(&sec) {
                return Some(det);
            }
        }
    }
    scan_raw_disc_volume_date(reader, max_lba)
}

fn scan_raw_disc_volume_date<R: SectorReader>(
    reader: &mut R,
    max_lba: u64,
) -> Option<DetectedDate> {
    let mut sec = [0u8; SECTOR_2048];
    for lba in 0..max_lba {
        if reader.read_sector_2048(lba, &mut sec).is_err() {
            continue;
        }
        if let Some(det) = parse_volume_sector_date(&sec) {
            return Some(det);
        }
    }
    None
}

fn parse_volume_sector_date(sec: &[u8; SECTOR_2048]) -> Option<DetectedDate> {
    // ISO 9660 PVD (1) / SVD Joliet (2)
    if (sec[0] == 1 || sec[0] == 2) && &sec[1..6] == b"CD001" {
        if let Some(ts) = parse_iso_volume_ts(&sec[813..830])
            .or_else(|| parse_iso_volume_ts(&sec[830..847]))
            .filter(|t| t.year >= 1980 && t.year <= 2035)
        {
            return Some(DetectedDate {
                timestamp: ts,
                source: "ISO 9660 volume".into(),
            });
        }
    }
    // UDF Primary Volume Descriptor (Tag 1)
    let tid = tag_id(sec);
    if tid == 1 {
        if let Some(ts) = parse_udf_ts(&sec[376..388]).filter(|t| t.year >= 1980 && t.year <= 2035) {
            return Some(DetectedDate {
                timestamp: ts,
                source: "UDF PVD".into(),
            });
        }
    }
    // UDF File Set Descriptor (Tag 256)
    if tid == 256 {
        if let Some(ts) = parse_udf_ts(&sec[16..28]).filter(|t| t.year >= 1980 && t.year <= 2035) {
            return Some(DetectedDate {
                timestamp: ts,
                source: "UDF FSD".into(),
            });
        }
    }
    None
}

/// Inspects raw file header bytes for embedded timestamps (pure Rust, no external tools).

/// Searches a folder (and parent) for any reliable fallback date: sibling ISO/BIN, IFO, folder name,
/// or internal/historical dates from sibling files.
pub fn detect_folder_fallback_date(dir: &Path) -> Option<DetectedDate> {
    let mut search_dirs = vec![dir.to_path_buf()];
    if let Some(parent) = dir.parent() {
        search_dirs.push(parent.to_path_buf());
    }

    // 1. Sibling .iso / .bin (up to 4 candidates)
    let mut checked_isos = 0usize;
    for d in &search_dirs {
        if let Ok(rd) = fs::read_dir(d) {
            for e in rd.flatten() {
                if checked_isos >= 4 {
                    break;
                }
                let p = e.path();
                let ext = p.extension().and_then(|x| x.to_str()).unwrap_or("");
                if ext.eq_ignore_ascii_case("iso") || ext.eq_ignore_ascii_case("bin") {
                    checked_isos += 1;
                    let ss = if ext.eq_ignore_ascii_case("bin") { 2352 } else { 2048 };
                    if let Some(det) = index_image_dates(&p, ss).volume_date {
                        return Some(det);
                    }
                }
            }
        }
    }

    // 2. .IFO files in dir or dir/VIDEO_TS
    let mut ifo_dirs = vec![dir.to_path_buf(), dir.join("VIDEO_TS")];
    if let Some(parent) = dir.parent() {
        ifo_dirs.push(parent.join("VIDEO_TS"));
    }
    for d in &ifo_dirs {
        if let Ok(rd) = fs::read_dir(d) {
            for e in rd.flatten() {
                let p = e.path();
                if p.extension()
                    .and_then(|x| x.to_str())
                    .is_some_and(|x| x.eq_ignore_ascii_case("ifo"))
                {
                    if let Some(det) = detect_file_internal_date(&p) {
                        return Some(det);
                    }
                }
            }
        }
    }

    // 3. Date embedded in folder or parent folder name
    for d in &search_dirs {
        if let Some(name) = d.file_name().and_then(|n| n.to_str()) {
            if let Some(det) = detect_date_from_name(name) {
                return Some(DetectedDate {
                    timestamp: det.timestamp,
                    source: "folder name".into(),
                });
            }
        }
    }

    // 4. Up to 64 files in dir for earliest internal date or genuine historical mtime
    let mut files = Vec::new();
    collect_files_limited(dir, 64, &mut files);
    let mut best: Option<DetectedDate> = None;
    for p in files {
        let candidate = detect_file_internal_date(&p).or_else(|| {
            p.metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(FileTimestamp::from_system_time)
                .filter(|&t| is_historical_mtime(t))
                .map(|t| DetectedDate {
                    timestamp: t,
                    source: "historical file date".into(),
                })
        });
        if let Some(det) = candidate {
            if best.as_ref().is_none_or(|b| det.timestamp < b.timestamp) {
                best = Some(DetectedDate {
                    timestamp: det.timestamp,
                    source: format!("sibling file ({})", det.source),
                });
            }
        }
    }
    best
}

/// Automatically detects and stamps timestamps on a file or directory (videos get `creation_time`,
/// JPEGs get EXIF `DateTimeOriginal`, all files get Windows `CreationTime`/`LastWriteTime`).
pub fn auto_stamp_path_dates(
    target: &Path,
    manual_override: Option<FileTimestamp>,
    source_disc_or_iso: Option<&str>,
    overwrite_exif: bool,
) -> Result<AutoStampSummary> {
    if let Some(ts) = manual_override {
        let s = stamp_path_dates(target, ts, overwrite_exif)?;
        return Ok(AutoStampSummary {
            stamped_files: s.files_touched,
            videos_stamped: s.videos_stamped,
            jpegs_exif_added: s.jpegs_exif_added,
            unresolved_files: 0,
            sources_used: vec![format!("{} (manual)", ts.to_date_str())],
            errors: s.errors,
        });
    }

    let mut summary = AutoStampSummary::default();
    let source_date: Option<DetectedDate> = match source_disc_or_iso.map(str::trim) {
        Some(s) if !s.is_empty() => {
            let is_drive = s.starts_with(r"\\.\") || (s.len() <= 3 && s.ends_with(':'));
            if is_drive {
                detect_live_disc_date(s).ok().flatten()
            } else {
                let p = Path::new(s);
                let ss = if p
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("bin"))
                {
                    2352u64
                } else {
                    2048u64
                };
                index_image_dates(p, ss).volume_date
            }
        }
        _ => None,
    };

    let base_dir = if target.is_dir() {
        target
    } else {
        target.parent().unwrap_or_else(|| Path::new("."))
    };
    let folder_fallback = detect_folder_fallback_date(base_dir);

    let mut files = Vec::new();
    collect_files_all(target, &mut files);

    for p in files {
        let det = detect_file_internal_date(&p)
            .or_else(|| source_date.clone())
            .or_else(|| p.file_name().and_then(|n| n.to_str()).and_then(detect_date_from_name))
            .or_else(|| folder_fallback.clone())
            .or_else(|| {
                p.metadata()
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(FileTimestamp::from_system_time)
                    .filter(|&t| is_historical_mtime(t))
                    .map(|t| DetectedDate {
                        timestamp: t,
                        source: "historical file date".into(),
                    })
            });

        let Some(det) = det else {
            summary.unresolved_files += 1;
            continue;
        };

        let label = format!("{} ({})", det.timestamp.to_date_str(), det.source);
        if summary.sources_used.len() < 5 && !summary.sources_used.contains(&label) {
            summary.sources_used.push(label);
        }

        let ext = p
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();

        if matches!(ext.as_str(), "mp4" | "mov" | "m4v" | "mkv") {
            match stamp_video_creation_time(&p, det.timestamp) {
                Ok(()) => summary.videos_stamped += 1,
                Err(e) => summary.errors.push(format!("{}: {e}", p.display())),
            }
        } else if matches!(ext.as_str(), "jpg" | "jpeg") {
            match inject_jpeg_exif_if_missing(&p, det.timestamp, overwrite_exif) {
                Ok(true) => summary.jpegs_exif_added += 1,
                Ok(false) => {}
                Err(e) => summary.errors.push(format!("{}: {e}", p.display())),
            }
            let _ = set_file_timestamps(&p, det.timestamp);
        } else {
            let _ = set_file_timestamps(&p, det.timestamp);
        }
        summary.stamped_files += 1;
    }

    Ok(summary)
}

fn collect_files_limited(dir: &Path, limit: usize, out: &mut Vec<PathBuf>) {
    if out.len() >= limit {
        return;
    }
    if dir.is_file() {
        out.push(dir.to_path_buf());
        return;
    }
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            if out.len() >= limit {
                break;
            }
            collect_files_limited(&e.path(), limit, out);
        }
    }
}

fn collect_files_all(path: &Path, out: &mut Vec<PathBuf>) {
    if path.is_file() {
        out.push(path.to_path_buf());
        return;
    }
    if let Ok(rd) = fs::read_dir(path) {
        for e in rd.flatten() {
            collect_files_all(&e.path(), out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::carver::{carve_image, CarveOptions};

    #[test]
    fn detects_png_time_and_avi_idit_and_filename_dates() {
        // PNG with tIME chunk (2007-06-21 15:40:05)
        let mut png = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
        png.extend_from_slice(&7u32.to_be_bytes());
        png.extend_from_slice(b"tIME");
        png.extend_from_slice(&2007u16.to_be_bytes());
        png.extend_from_slice(&[6, 21, 15, 40, 5]);
        png.extend_from_slice(&[0, 0, 0, 0]); // CRC placeholder
        let pdet = detect_bytes_date(&png, "png").expect("PNG tIME");
        assert_eq!(pdet.timestamp.to_date_str(), "2007-06-21");
        assert_eq!(pdet.source, "PNG tIME");

        // AVI with IDIT chunk
        let idit = b"Mon Aug 14 14:22:10 2006\0";
        let mut avi = b"RIFF\x40\x00\x00\x00AVI ".to_vec();
        avi.extend_from_slice(b"IDIT");
        avi.extend_from_slice(&(idit.len() as u32).to_le_bytes());
        avi.extend_from_slice(idit);
        let adet = detect_bytes_date(&avi, "avi").expect("AVI IDIT");
        assert_eq!(adet.timestamp.to_date_str(), "2006-08-14");
        assert_eq!(adet.source, "AVI IDIT");

        // Filenames
        assert_eq!(
            detect_date_from_name("IMG_20110409_1234.jpg").unwrap().timestamp.to_date_str(),
            "2011-04-09"
        );
        assert_eq!(
            detect_date_from_name("summer_2009-07-03_clip.mp4").unwrap().timestamp.to_date_str(),
            "2009-07-03"
        );
        assert!(detect_date_from_name("clip_0001.mpg").is_none());
    }

    #[test]
    fn detects_mp4_mvhd_v0_creation_time() {
        let target = FileTimestamp::parse_user_date("2012-03-18 09:15:00").unwrap();
        let mac_secs = (target.to_unix_secs() + MAC_EPOCH_DELTA) as u32;
        let mut mvhd = vec![0u8; 20];
        mvhd[0..4].copy_from_slice(&20u32.to_be_bytes());
        mvhd[4..8].copy_from_slice(b"mvhd");
        mvhd[8] = 0; // version 0
        mvhd[12..16].copy_from_slice(&mac_secs.to_be_bytes());

        let mut moov = Vec::new();
        moov.extend_from_slice(&((8 + mvhd.len()) as u32).to_be_bytes());
        moov.extend_from_slice(b"moov");
        moov.extend_from_slice(&mvhd);

        let det = detect_bytes_date(&moov, "mp4").expect("MP4 mvhd");
        assert_eq!(det.timestamp.to_date_str(), "2012-03-18");
        assert_eq!(det.source, "MP4/MOV mvhd");
    }

    #[test]
    fn detects_mpeg_mdpm_camcorder_date() {
        let mut buf = vec![0u8; 64];
        buf[0..4].copy_from_slice(&[0x00, 0x00, 0x01, 0xB2]); // user_data start code
        buf[4..8].copy_from_slice(b"MDPM");
        buf[8] = 2; // 2 entries
        // tag 0x18: [tz, 0x20, 0x08, 0x09] -> 2008-09
        buf[9..14].copy_from_slice(&[0x18, 0x00, 0x20, 0x08, 0x09]);
        // tag 0x19: [0x15, 0x14, 0x30, 0x45] -> day 15, 14:30:45
        buf[14..19].copy_from_slice(&[0x19, 0x15, 0x14, 0x30, 0x45]);

        let det = detect_bytes_date(&buf, "vob").expect("Camcorder MDPM");
        assert_eq!(det.timestamp.to_date_str(), "2008-09-15");
        assert_eq!(det.source, "Camcorder MDPM");
    }

    #[test]
    fn historical_mtime_rejects_now_and_accepts_old_date() {
        let now_ts = FileTimestamp::from_system_time(SystemTime::now()).unwrap();
        assert!(!is_historical_mtime(now_ts));
        let old = FileTimestamp::parse_user_date("2010-05-01").unwrap();
        assert!(is_historical_mtime(old));
    }

    #[test]
    fn carve_auto_applies_iso9660_volume_date_to_carved_mpeg() {
        let dir = std::env::temp_dir().join("discreaper_carve_autodate_test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let img = dir.join("dvd.iso");
        let out = dir.join("out");

        let mut raw = vec![0u8; 32 * SECTOR_2048];
        // LBA 16: ISO 9660 PVD with creation date 2009-04-12 11:20:00
        let pvd = &mut raw[16 * SECTOR_2048..17 * SECTOR_2048];
        pvd[0] = 1;
        pvd[1..6].copy_from_slice(b"CD001");
        pvd[813..829].copy_from_slice(b"2009041211200000");
        pvd[829] = 0;

        // LBA 18..28: 10 MPEG pack sectors
        for lba in 18..28 {
            let s = &mut raw[lba * SECTOR_2048..(lba + 1) * SECTOR_2048];
            s[0..4].copy_from_slice(&[0x00, 0x00, 0x01, 0xBA]);
        }
        fs::write(&img, &raw).unwrap();

        let sum = carve_image(
            &img,
            None,
            &out,
            &CarveOptions {
                sector_size: 2048,
                only_photo_video: true,
            },
            |_, _| {},
        )
        .unwrap();

        assert_eq!(sum.files.len(), 1);
        assert_eq!(sum.dates_applied, 1);
        assert_eq!(sum.files[0].detected_date.unwrap().to_date_str(), "2009-04-12");
        let mtime = FileTimestamp::from_system_time(
            fs::metadata(&sum.files[0].path).unwrap().modified().unwrap(),
        )
        .unwrap();
        assert_eq!(mtime.year, 2009);

        let _ = fs::remove_dir_all(&dir);
    }
}
