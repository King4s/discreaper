use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::date_detect::{
    detect_bytes_date, detect_file_internal_date, index_image_dates, DetectedDate, ImageDateIndex,
};
use crate::disc::extract_cd_user_data_2048;
use crate::mapfile::SectorMap;
use crate::timestamp::{
    inject_jpeg_exif_if_missing, set_file_timestamps, stamp_video_creation_time, FileTimestamp,
};

const SEC: usize = 2048;
const MAX_JPEG: usize = 25 * 1024 * 1024;
const MAX_PNG: usize = 32 * 1024 * 1024;
const MAX_BMFF: u64 = 2 * 1024 * 1024 * 1024;
const MAX_AVI: u64 = 2 * 1024 * 1024 * 1024;
const MAX_MPEG: u64 = 1024 * 1024 * 1024;
const MAX_TIFF: usize = 40 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct CarveOptions {
    pub sector_size: u64,
    #[allow(dead_code)]
    pub only_photo_video: bool,
}

#[derive(Debug, Clone)]
pub struct CarvedFile {
    pub path: PathBuf,
    pub kind: &'static str,
    pub start_lba: u64,
    pub size_bytes: u64,
    pub intact: bool,
    pub detected_date: Option<FileTimestamp>,
    pub date_source: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct CarveSummary {
    pub files: Vec<CarvedFile>,
    pub sectors_scanned: u64,
    pub intact_count: usize,
    pub partial_count: usize,
    pub dates_applied: usize,
    pub disc_date_note: Option<String>,
}

/// Scans raw logical 2048-byte sectors looking for photo & video file signatures
/// even when ISO 9660 / UDF headers are completely destroyed.
pub fn carve_image(
    image_path: &Path,
    map: Option<&SectorMap>,
    out_dir: &Path,
    opts: &CarveOptions,
    mut on_progress: impl FnMut(u64, u64),
) -> Result<CarveSummary> {
    let file_len = fs::metadata(image_path)
        .with_context(|| format!("Could not open {}", image_path.display()))?
        .len();
    let ss = opts.sector_size.max(SEC as u64);
    let total_sectors = file_len / ss;

    let intact_dir = out_dir.join("intact");
    let partial_dir = out_dir.join("partial");
    fs::create_dir_all(&intact_dir)?;
    fs::create_dir_all(&partial_dir)?;

    let mut file = File::open(image_path)?;
    let mut raw = vec![0u8; ss as usize];
    let mut sec = [0u8; SEC];
    let date_index = index_image_dates(image_path, ss);
    let mut summary = CarveSummary {
        disc_date_note: date_index
            .volume_date
            .as_ref()
            .map(|d| format!("{} ({})", d.timestamp.to_date_str(), d.source)),
        ..Default::default()
    };
    let mut lba = 0u64;
    let mut file_idx = 0usize;

    while lba < total_sectors {
        if lba % 512 == 0 {
            on_progress(lba, total_sectors);
        }
        if !read_logical_sector(&mut file, lba, ss, &mut raw, &mut sec) {
            lba += 1;
            continue;
        }
        summary.sectors_scanned += 1;

        let match_res = detect_and_carve(
            &mut file,
            lba,
            total_sectors,
            ss,
            &sec,
            map,
            &date_index,
            &intact_dir,
            &partial_dir,
            &mut file_idx,
        )?;

        if let Some((carved, advance_sectors)) = match_res {
            if carved.intact {
                summary.intact_count += 1;
            } else {
                summary.partial_count += 1;
            }
            if carved.detected_date.is_some() {
                summary.dates_applied += 1;
            }
            summary.files.push(carved);
            lba += advance_sectors.max(1);
        } else {
            lba += 1;
        }
    }

    on_progress(total_sectors, total_sectors);
    Ok(summary)
}

fn read_logical_sector(
    file: &mut File,
    lba: u64,
    ss: u64,
    raw: &mut [u8],
    out: &mut [u8; SEC],
) -> bool {
    if file.seek(SeekFrom::Start(lba * ss)).is_err() {
        return false;
    }
    if ss == SEC as u64 {
        file.read_exact(out).is_ok()
    } else if file.read_exact(raw).is_ok() {
        if let Some(payload) = extract_cd_user_data_2048(raw) {
            out.copy_from_slice(payload);
            true
        } else {
            false
        }
    } else {
        false
    }
}

fn is_range_intact(map: Option<&SectorMap>, start_lba: u64, sectors: u64) -> bool {
    let Some(m) = map else {
        return true;
    };
    let st = m.count_states_in_range(start_lba, sectors);
    st.total > 0 && st.finished == st.total
}

fn apply_carved_date(
    path: &Path,
    kind: &str,
    lba: u64,
    inline_bytes: Option<&[u8]>,
    date_index: &ImageDateIndex,
) -> Option<DetectedDate> {
    let ext = match kind {
        "JPEG" => "jpg",
        "PNG" => "png",
        "AVI" => "avi",
        "MP4" => "mp4",
        "MOV" => "mov",
        "MPEG" => "mpg",
        "CR2" => "cr2",
        "TIFF" => "tif",
        _ => "",
    };
    let det = inline_bytes
        .and_then(|b| detect_bytes_date(b, ext))
        .or_else(|| detect_file_internal_date(path))
        .or_else(|| date_index.lookup_lba(lba))?;

    if kind == "JPEG" && det.source != "EXIF" {
        let _ = inject_jpeg_exif_if_missing(path, det.timestamp, false);
    }
    if matches!(kind, "MP4" | "MOV") && det.source != "MP4/MOV mvhd" {
        let _ = stamp_video_creation_time(path, det.timestamp);
    } else {
        let _ = set_file_timestamps(path, det.timestamp);
    }
    Some(det)
}

#[allow(clippy::too_many_arguments)]
fn detect_and_carve(
    file: &mut File,
    lba: u64,
    total_sectors: u64,
    ss: u64,
    first: &[u8; SEC],
    map: Option<&SectorMap>,
    date_index: &ImageDateIndex,
    intact_dir: &Path,
    partial_dir: &Path,
    file_idx: &mut usize,
) -> Result<Option<(CarvedFile, u64)>> {
    // 1. JPEG: FF D8 FF (E0/E1/DB/EE/FE)
    if first[0] == 0xFF
        && first[1] == 0xD8
        && first[2] == 0xFF
        && matches!(first[3], 0xE0 | 0xE1 | 0xDB | 0xEE | 0xFE | 0xE2)
    {
        if let Some((data, secs, exif_date)) = carve_jpeg(file, lba, total_sectors, ss, first) {
            *file_idx += 1;
            let intact = is_range_intact(map, lba, secs);
            let dir = if intact { intact_dir } else { partial_dir };
            let prefix = exif_date.unwrap_or_else(|| "JPEG".into());
            let path = dir.join(format!("{prefix}_{:04}_lba{lba}.jpg", *file_idx));
            write_all_bytes(&path, &data)?;
            let det = apply_carved_date(&path, "JPEG", lba, Some(&data), date_index);
            return Ok(Some((
                CarvedFile {
                    path,
                    kind: "JPEG",
                    start_lba: lba,
                    size_bytes: data.len() as u64,
                    intact,
                    detected_date: det.as_ref().map(|d| d.timestamp),
                    date_source: det.map(|d| d.source),
                },
                secs,
            )));
        }
    }

    // 2. PNG: 89 50 4E 47 0D 0A 1A 0A
    if first[..8] == [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A] {
        if let Some((data, secs)) = carve_png(file, lba, total_sectors, ss) {
            *file_idx += 1;
            let intact = is_range_intact(map, lba, secs);
            let dir = if intact { intact_dir } else { partial_dir };
            let path = dir.join(format!("PNG_{:04}_lba{lba}.png", *file_idx));
            write_all_bytes(&path, &data)?;
            let det = apply_carved_date(&path, "PNG", lba, Some(&data), date_index);
            return Ok(Some((
                CarvedFile {
                    path,
                    kind: "PNG",
                    start_lba: lba,
                    size_bytes: data.len() as u64,
                    intact,
                    detected_date: det.as_ref().map(|d| d.timestamp),
                    date_source: det.map(|d| d.source),
                },
                secs,
            )));
        }
    }

    // 3. AVI: RIFF <size> AVI
    if &first[0..4] == b"RIFF" && &first[8..12] == b"AVI " {
        let riff_size = u32::from_le_bytes([first[4], first[5], first[6], first[7]]) as u64 + 8;
        if riff_size > 64 && riff_size <= MAX_AVI {
            let secs = riff_size.div_ceil(SEC as u64);
            if lba + secs <= total_sectors {
                *file_idx += 1;
                let intact = is_range_intact(map, lba, secs);
                let dir = if intact { intact_dir } else { partial_dir };
                let path = dir.join(format!("AVI_{:04}_lba{lba}.avi", *file_idx));
                let written = copy_logical_range(file, lba, riff_size, ss, &path)?;
                let det = apply_carved_date(&path, "AVI", lba, None, date_index);
                return Ok(Some((
                    CarvedFile {
                        path,
                        kind: "AVI",
                        start_lba: lba,
                        size_bytes: written,
                        intact,
                        detected_date: det.as_ref().map(|d| d.timestamp),
                        date_source: det.map(|d| d.source),
                    },
                    secs,
                )));
            }
        }
    }

    // 4. MP4 / MOV / 3GP: <size> ftyp
    if &first[4..8] == b"ftyp" {
        if let Some(total_len) = probe_bmff_size(file, lba, total_sectors, ss) {
            let secs = total_len.div_ceil(SEC as u64);
            let ext = if &first[8..12] == b"qt  " { "mov" } else { "mp4" };
            let kind = if ext == "mov" { "MOV" } else { "MP4" };
            *file_idx += 1;
            let intact = is_range_intact(map, lba, secs);
            let dir = if intact { intact_dir } else { partial_dir };
            let path = dir.join(format!("VIDEO_{:04}_lba{lba}.{ext}", *file_idx));
            let written = copy_logical_range(file, lba, total_len, ss, &path)?;
            let det = apply_carved_date(&path, kind, lba, None, date_index);
            return Ok(Some((
                CarvedFile {
                    path,
                    kind,
                    start_lba: lba,
                    size_bytes: written,
                    intact,
                    detected_date: det.as_ref().map(|d| d.timestamp),
                    date_source: det.map(|d| d.source),
                },
                secs,
            )));
        }
    }

    // 5. MPEG / VOB pack header: 00 00 01 BA
    if first[0..4] == [0x00, 0x00, 0x01, 0xBA] {
        let mut secs = 1u64;
        let mut raw = vec![0u8; ss as usize];
        let mut sec = [0u8; SEC];
        while lba + secs < total_sectors && secs * SEC as u64 <= MAX_MPEG {
            if !read_logical_sector(file, lba + secs, ss, &mut raw, &mut sec) {
                break;
            }
            if sec[0..4] != [0x00, 0x00, 0x01, 0xBA] && sec[0..3] != [0x00, 0x00, 0x01] {
                break;
            }
            secs += 1;
        }
        if secs >= 8 {
            let total_len = secs * SEC as u64;
            *file_idx += 1;
            let intact = is_range_intact(map, lba, secs);
            let dir = if intact { intact_dir } else { partial_dir };
            let path = dir.join(format!("MPEG_{:04}_lba{lba}.mpg", *file_idx));
            let written = copy_logical_range(file, lba, total_len, ss, &path)?;
            let det = apply_carved_date(&path, "MPEG", lba, None, date_index);
            return Ok(Some((
                CarvedFile {
                    path,
                    kind: "MPEG",
                    start_lba: lba,
                    size_bytes: written,
                    intact,
                    detected_date: det.as_ref().map(|d| d.timestamp),
                    date_source: det.map(|d| d.source),
                },
                secs,
            )));
        }
    }

    // 6. TIFF / CR2 raw photo
    let is_tiff_le = first[0..4] == [b'I', b'I', 42, 0];
    let is_tiff_be = first[0..4] == [b'M', b'M', 0, 42];
    if is_tiff_le || is_tiff_be {
        let ext = if &first[8..10] == b"CR" { "cr2" } else { "tif" };
        let kind = if ext == "cr2" { "CR2" } else { "TIFF" };
        let max_secs = (MAX_TIFF / SEC) as u64;
        let avail = (total_sectors - lba).min(max_secs).min(512);
        if avail >= 4 {
            *file_idx += 1;
            let intact = is_range_intact(map, lba, avail);
            let dir = if intact { intact_dir } else { partial_dir };
            let path = dir.join(format!("RAW_{:04}_lba{lba}.{ext}", *file_idx));
            let written = copy_logical_range(file, lba, avail * SEC as u64, ss, &path)?;
            let det = apply_carved_date(&path, kind, lba, None, date_index);
            return Ok(Some((
                CarvedFile {
                    path,
                    kind,
                    start_lba: lba,
                    size_bytes: written,
                    intact,
                    detected_date: det.as_ref().map(|d| d.timestamp),
                    date_source: det.map(|d| d.source),
                },
                avail,
            )));
        }
    }

    Ok(None)
}

fn carve_jpeg(
    file: &mut File,
    start_lba: u64,
    total_sectors: u64,
    ss: u64,
    first: &[u8; SEC],
) -> Option<(Vec<u8>, u64, Option<String>)> {
    let mut data = Vec::with_capacity(64 * 1024);
    data.extend_from_slice(first);
    let mut raw = vec![0u8; ss as usize];
    let mut sec = [0u8; SEC];
    let mut secs = 1u64;

    loop {
        // Scan newly appended bytes for EOI marker FF D9 (skipping first 2 bytes SOI)
        let search_from = data.len().saturating_sub(SEC + 1).max(2);
        if let Some(rel) = data[search_from..].windows(2).position(|w| w == [0xFF, 0xD9]) {
            let end = search_from + rel + 2;
            data.truncate(end);
            let exif_date = extract_exif_date(&data);
            return Some((data, secs, exif_date));
        }
        if data.len() >= MAX_JPEG || start_lba + secs >= total_sectors {
            return None;
        }
        if !read_logical_sector(file, start_lba + secs, ss, &mut raw, &mut sec) {
            return None;
        }
        data.extend_from_slice(&sec);
        secs += 1;
    }
}

/// Scans the JPEG header for an EXIF ASCII date `YYYY:MM:DD HH:MM:SS` and returns `YYYY-MM-DD`.
fn extract_exif_date(jpeg: &[u8]) -> Option<String> {
    let limit = jpeg.len().min(32 * 1024);
    for w in jpeg[..limit].windows(19) {
        if w[4] == b':'
            && w[7] == b':'
            && w[10] == b' '
            && w[13] == b':'
            && w[16] == b':'
            && w[0..4].iter().all(|b| b.is_ascii_digit())
            && w[5..7].iter().all(|b| b.is_ascii_digit())
            && w[8..10].iter().all(|b| b.is_ascii_digit())
        {
            return Some(format!(
                "{}-{}-{}",
                std::str::from_utf8(&w[0..4]).ok()?,
                std::str::from_utf8(&w[5..7]).ok()?,
                std::str::from_utf8(&w[8..10]).ok()?
            ));
        }
    }
    None
}

fn carve_png(
    file: &mut File,
    start_lba: u64,
    total_sectors: u64,
    ss: u64,
) -> Option<(Vec<u8>, u64)> {
    let mut data = Vec::with_capacity(64 * 1024);
    let mut raw = vec![0u8; ss as usize];
    let mut sec = [0u8; SEC];
    let mut secs = 0u64;
    let mut off = 8usize;

    loop {
        while data.len() < off + 8 {
            if data.len() >= MAX_PNG || start_lba + secs >= total_sectors {
                return None;
            }
            if !read_logical_sector(file, start_lba + secs, ss, &mut raw, &mut sec) {
                return None;
            }
            data.extend_from_slice(&sec);
            secs += 1;
        }
        let chunk_len = u32::from_be_bytes([
            data[off],
            data[off + 1],
            data[off + 2],
            data[off + 3],
        ]) as usize;
        let ctype = &data[off + 4..off + 8];
        let is_iend = ctype == b"IEND";
        let next_off = off.checked_add(12)?.checked_add(chunk_len)?;
        if next_off > MAX_PNG {
            return None;
        }
        while data.len() < next_off {
            if start_lba + secs >= total_sectors {
                return None;
            }
            if !read_logical_sector(file, start_lba + secs, ss, &mut raw, &mut sec) {
                return None;
            }
            data.extend_from_slice(&sec);
            secs += 1;
        }
        off = next_off;
        if is_iend {
            data.truncate(off);
            return Some((data, secs));
        }
    }
}

fn probe_bmff_size(file: &mut File, start_lba: u64, total_sectors: u64, ss: u64) -> Option<u64> {
    let mut offset = 0u64;
    let max_bytes = (total_sectors - start_lba) * SEC as u64;
    let mut raw = vec![0u8; ss as usize];
    let mut sec = [0u8; SEC];
    let mut saw_moov_or_mdat = false;

    for _ in 0..64 {
        if offset + 8 > max_bytes || offset >= MAX_BMFF {
            break;
        }
        let lba = start_lba + offset / SEC as u64;
        let inner = (offset % SEC as u64) as usize;
        if !read_logical_sector(file, lba, ss, &mut raw, &mut sec) || inner + 8 > SEC {
            break;
        }
        let sz32 = u32::from_be_bytes([sec[inner], sec[inner + 1], sec[inner + 2], sec[inner + 3]]) as u64;
        let kind = &sec[inner + 4..inner + 8];
        let valid = matches!(
            kind,
            b"ftyp" | b"moov" | b"mdat" | b"free" | b"wide" | b"skip" | b"meta" | b"udta" | b"uuid" | b"pdin"
        );
        if !valid || sz32 < 8 {
            break;
        }
        if kind == b"moov" || kind == b"mdat" {
            saw_moov_or_mdat = true;
        }
        offset += sz32;
        if offset >= max_bytes {
            break;
        }
    }

    if saw_moov_or_mdat && offset > 16 {
        Some(offset.min(max_bytes))
    } else {
        None
    }
}

fn copy_logical_range(
    src: &mut File,
    start_lba: u64,
    byte_len: u64,
    ss: u64,
    dst_path: &Path,
) -> io::Result<u64> {
    let mut dst = File::create(dst_path)?;
    let mut raw = vec![0u8; ss as usize];
    let mut sec = [0u8; SEC];
    let mut remaining = byte_len;
    let mut lba = start_lba;
    let mut written = 0u64;

    while remaining > 0 {
        let take = remaining.min(SEC as u64) as usize;
        if !read_logical_sector(src, lba, ss, &mut raw, &mut sec) {
            sec.fill(0);
        }
        dst.write_all(&sec[..take])?;
        written += take as u64;
        remaining -= take as u64;
        lba += 1;
    }
    Ok(written)
}

fn write_all_bytes(path: &Path, data: &[u8]) -> io::Result<()> {
    let mut f = File::create(path)?;
    f.write_all(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn carves_jpeg_with_exif_png_and_avi_from_raw_image() {
        let dir = std::env::temp_dir().join("discreaper_carve_test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let img = dir.join("raw.iso");
        let out = dir.join("carved");

        let mut raw = vec![0u8; 20 * SEC];
        // LBA 2: JPEG with EXIF date
        let mut jpg = vec![0xFF, 0xD8, 0xFF, 0xE1, 0x00, 0x20];
        jpg.extend_from_slice(b"Exif\0\02006:07:14 12:34:56\0payload");
        jpg.extend_from_slice(&[0xFF, 0xD9]);
        raw[2 * SEC..2 * SEC + jpg.len()].copy_from_slice(&jpg);

        // LBA 5: Minimal valid PNG (sig + IEND)
        let mut png = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
        png.extend_from_slice(&0u32.to_be_bytes());
        png.extend_from_slice(b"IEND");
        png.extend_from_slice(&[0xAE, 0x42, 0x60, 0x82]);
        raw[5 * SEC..5 * SEC + png.len()].copy_from_slice(&png);

        // LBA 8: Minimal AVI header (128 bytes total)
        raw[8 * SEC..8 * SEC + 4].copy_from_slice(b"RIFF");
        raw[8 * SEC + 4..8 * SEC + 8].copy_from_slice(&120u32.to_le_bytes());
        raw[8 * SEC + 8..8 * SEC + 12].copy_from_slice(b"AVI ");

        fs::write(&img, &raw).unwrap();

        let summary = carve_image(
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

        assert_eq!(summary.files.len(), 3);
        assert_eq!(summary.intact_count, 3);
        assert!(summary.files[0].path.to_string_lossy().contains("2006-07-14"));
        assert_eq!(summary.files[0].kind, "JPEG");
        assert_eq!(summary.files[1].kind, "PNG");
        assert_eq!(summary.files[2].kind, "AVI");

        let _ = fs::remove_dir_all(&dir);
    }
}
