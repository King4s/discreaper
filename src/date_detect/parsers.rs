use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::timestamp::FileTimestamp;
use super::{DetectedDate, MAC_EPOCH_DELTA, MIN_HISTORICAL_AGE_SECS};
pub fn detect_bytes_date(data: &[u8], ext: &str) -> Option<DetectedDate> {
    let ext_l = ext.to_ascii_lowercase();
    match ext_l.as_str() {
        "jpg" | "jpeg" | "jpe" | "tif" | "tiff" | "cr2" => detect_exif_date(data),
        "png" => detect_png_time(data),
        "avi" => detect_avi_idit(data),
        "mp4" | "mov" | "m4v" | "3gp" => detect_bmff_mvhd_slice(data),
        "mpg" | "mpeg" | "vob" | "m2v" | "mts" | "m2ts" | "dat" => {
            detect_mpeg_mdpm(data).or_else(|| detect_dvd_nav_ascii_date(data))
        }
        "ifo" => detect_ascii_date(data, 1995, 2030, "DVD IFO"),
        _ => None,
    }
}

/// Inspects a file on disk for embedded metadata dates (pure Rust + `ffprobe` fallback for video).
pub fn detect_file_internal_date(path: &Path) -> Option<DetectedDate> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();

    // BMFF containers often place `moov` after `mdat`, so seek boxes instead of only reading head.
    if matches!(ext.as_str(), "mp4" | "mov" | "m4v" | "3gp") {
        if let Some(det) = detect_bmff_mvhd_file(path) {
            return Some(det);
        }
        return detect_ffprobe_date(path);
    }

    let max_read: usize = if matches!(ext.as_str(), "mpg" | "mpeg" | "vob" | "m2v" | "mts" | "m2ts" | "dat") {
        2 * 1024 * 1024
    } else if ext == "ifo" {
        256 * 1024
    } else {
        64 * 1024
    };

    if let Ok(mut f) = File::open(path) {
        let mut buf = vec![0u8; max_read];
        if let Ok(n) = read_up_to(&mut f, &mut buf) {
            if let Some(det) = detect_bytes_date(&buf[..n], &ext) {
                return Some(det);
            }
        }
    }

    if matches!(ext.as_str(), "mkv" | "avi" | "mpg" | "mpeg" | "vob" | "mts" | "m2ts") {
        return detect_ffprobe_date(path);
    }
    None
}

fn read_up_to(f: &mut File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut total = 0usize;
    while total < buf.len() {
        let n = f.read(&mut buf[total..])?;
        if n == 0 {
            break;
        }
        total += n;
    }
    Ok(total)
}

fn detect_exif_date(data: &[u8]) -> Option<DetectedDate> {
    let limit = data.len().min(64 * 1024);
    for w in data[..limit].windows(19) {
        if w[4] == b':'
            && w[7] == b':'
            && w[10] == b' '
            && w[13] == b':'
            && w[16] == b':'
            && w[0..4].iter().all(|b| b.is_ascii_digit())
            && w[5..7].iter().all(|b| b.is_ascii_digit())
            && w[8..10].iter().all(|b| b.is_ascii_digit())
            && w[11..13].iter().all(|b| b.is_ascii_digit())
            && w[14..16].iter().all(|b| b.is_ascii_digit())
            && w[17..19].iter().all(|b| b.is_ascii_digit())
        {
            let year: u16 = std::str::from_utf8(&w[0..4]).ok()?.parse().ok()?;
            let month: u8 = std::str::from_utf8(&w[5..7]).ok()?.parse().ok()?;
            let day: u8 = std::str::from_utf8(&w[8..10]).ok()?.parse().ok()?;
            let hour: u8 = std::str::from_utf8(&w[11..13]).ok()?.parse().ok()?;
            let minute: u8 = std::str::from_utf8(&w[14..16]).ok()?.parse().ok()?;
            let second: u8 = std::str::from_utf8(&w[17..19]).ok()?.parse().ok()?;
            let ts = FileTimestamp {
                year,
                month,
                day,
                hour,
                minute,
                second,
                tz_offset_mins: 0,
            };
            if ts.is_valid() && (1980..=2035).contains(&year) {
                return Some(DetectedDate {
                    timestamp: ts,
                    source: "EXIF".into(),
                });
            }
        }
    }
    None
}

fn detect_png_time(data: &[u8]) -> Option<DetectedDate> {
    if data.len() < 8 || data[..8] != [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A] {
        return None;
    }
    let limit = data.len().min(64 * 1024);
    let mut off = 8usize;
    while off + 12 <= limit {
        let len = u32::from_be_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]]) as usize;
        let kind = &data[off + 4..off + 8];
        if kind == b"tIME" && len == 7 && off + 8 + 7 <= limit {
            let p = &data[off + 8..off + 15];
            let ts = FileTimestamp {
                year: u16::from_be_bytes([p[0], p[1]]),
                month: p[2],
                day: p[3],
                hour: p[4],
                minute: p[5],
                second: p[6],
                tz_offset_mins: 0,
            };
            if ts.is_valid() && (1980..=2035).contains(&ts.year) {
                return Some(DetectedDate {
                    timestamp: ts,
                    source: "PNG tIME".into(),
                });
            }
        }
        if kind == b"IEND" {
            break;
        }
        off = off.checked_add(12)?.checked_add(len)?;
    }
    None
}

fn detect_avi_idit(data: &[u8]) -> Option<DetectedDate> {
    let limit = data.len().min(64 * 1024);
    let slice = &data[..limit];
    for pos in 0..slice.len().saturating_sub(12) {
        if &slice[pos..pos + 4] == b"IDIT" {
            let len = u32::from_le_bytes([
                slice[pos + 4],
                slice[pos + 5],
                slice[pos + 6],
                slice[pos + 7],
            ]) as usize;
            if len == 0 || len > 64 || pos + 8 + len > slice.len() {
                continue;
            }
            let raw = String::from_utf8_lossy(&slice[pos + 8..pos + 8 + len]);
            let trimmed = raw.trim_matches(|c: char| c == '\0' || c.is_whitespace());
            if let Some(ts) = parse_ctime_date(trimmed)
                .or_else(|| parse_flexible_ascii_date(trimmed, 1980, 2035))
            {
                return Some(DetectedDate {
                    timestamp: ts,
                    source: "AVI IDIT".into(),
                });
            }
        }
    }
    None
}

fn parse_ctime_date(s: &str) -> Option<FileTimestamp> {
    // e.g. "Mon Aug 14 14:22:10 2006"
    let parts: Vec<&str> = s.split_whitespace().collect();
    if parts.len() < 5 {
        return None;
    }
    let month = match parts[1].to_ascii_lowercase().as_str() {
        "jan" => 1,
        "feb" => 2,
        "mar" => 3,
        "apr" => 4,
        "may" => 5,
        "jun" => 6,
        "jul" => 7,
        "aug" => 8,
        "sep" => 9,
        "oct" => 10,
        "nov" => 11,
        "dec" => 12,
        _ => return None,
    };
    let day: u8 = parts[2].parse().ok()?;
    let tp: Vec<&str> = parts[3].split(':').collect();
    let hour: u8 = tp.first()?.parse().ok()?;
    let minute: u8 = tp.get(1)?.parse().ok()?;
    let second: u8 = tp.get(2).and_then(|v| v.parse().ok()).unwrap_or(0);
    let year: u16 = parts[4].parse().ok()?;
    let ts = FileTimestamp {
        year,
        month,
        day,
        hour,
        minute,
        second,
        tz_offset_mins: 0,
    };
    (ts.is_valid() && (1980..=2035).contains(&year)).then_some(ts)
}

fn detect_bmff_mvhd_file(path: &Path) -> Option<DetectedDate> {
    let mut f = File::open(path).ok()?;
    let file_len = f.metadata().ok()?.len();
    let mut pos = 0u64;
    let mut hdr = [0u8; 16];

    while pos + 8 <= file_len {
        f.seek(SeekFrom::Start(pos)).ok()?;
        if f.read_exact(&mut hdr[..8]).is_err() {
            break;
        }
        let sz32 = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as u64;
        let kind = [hdr[4], hdr[5], hdr[6], hdr[7]];
        let (box_size, header_len) = if sz32 == 1 {
            if f.read_exact(&mut hdr[8..16]).is_err() {
                break;
            }
            (u64::from_be_bytes(hdr[8..16].try_into().ok()?), 16u64)
        } else if sz32 == 0 {
            (file_len - pos, 8u64)
        } else {
            (sz32, 8u64)
        };
        if box_size < header_len || pos + box_size > file_len {
            break;
        }
        if &kind == b"moov" {
            let payload_len = (box_size - header_len).min(8 * 1024 * 1024) as usize;
            let mut moov = vec![0u8; payload_len];
            f.read_exact(&mut moov).ok()?;
            return parse_moov_for_mvhd(&moov);
        }
        pos += box_size;
    }
    None
}

fn detect_bmff_mvhd_slice(data: &[u8]) -> Option<DetectedDate> {
    let mut pos = 0usize;
    while pos + 8 <= data.len() {
        let sz = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        let kind = &data[pos + 4..pos + 8];
        if sz < 8 || pos + sz > data.len() {
            break;
        }
        if kind == b"moov" {
            return parse_moov_for_mvhd(&data[pos + 8..pos + sz]);
        }
        pos += sz;
    }
    None
}

fn parse_moov_for_mvhd(moov: &[u8]) -> Option<DetectedDate> {
    let mut pos = 0usize;
    while pos + 8 <= moov.len() {
        let sz = u32::from_be_bytes([moov[pos], moov[pos + 1], moov[pos + 2], moov[pos + 3]]) as usize;
        let kind = &moov[pos + 4..pos + 8];
        if sz < 8 || pos + sz > moov.len() {
            break;
        }
        if kind == b"mvhd" {
            let p = &moov[pos + 8..pos + sz];
            if p.is_empty() {
                return None;
            }
            let mac_secs = match p[0] {
                0 if p.len() >= 12 => u32::from_be_bytes([p[4], p[5], p[6], p[7]]) as i64,
                1 if p.len() >= 16 => u64::from_be_bytes(p[4..12].try_into().ok()?) as i64,
                _ => return None,
            };
            if mac_secs <= MAC_EPOCH_DELTA {
                return None;
            }
            let ts = FileTimestamp::from_unix_secs(mac_secs - MAC_EPOCH_DELTA);
            if ts.is_valid() && (1980..=2035).contains(&ts.year) {
                return Some(DetectedDate {
                    timestamp: ts,
                    source: "MP4/MOV mvhd".into(),
                });
            }
        }
        pos += sz;
    }
    None
}

fn bcd_byte(b: u8) -> Option<u8> {
    let v = discreaper_verified::calendar::bcd_decode(b);
    (v >= 0).then_some(v as u8)
}

/// Scans MPEG-2/VOB/MTS bytes for Sony/Panasonic/Canon/JVC camcorder `MDPM` user data packets.
fn detect_mpeg_mdpm(data: &[u8]) -> Option<DetectedDate> {
    for i in 0..data.len().saturating_sub(24) {
        if data[i] == 0x00 && data[i + 1] == 0x00 && data[i + 2] == 0x01 && data[i + 3] == 0xB2 {
            let end = (i + 128).min(data.len());
            let payload = &data[i + 4..end];
            if let Some(mpos) = payload.windows(4).position(|w| w == b"MDPM") {
                let start = mpos + 4;
                if start >= payload.len() {
                    continue;
                }
                let cnt = payload[start] as usize;
                let mut rec_off = start + 1;
                let mut y_m: Option<(u16, u8)> = None;
                let mut d_hms: Option<(u8, u8, u8, u8)> = None;

                for _ in 0..cnt.min(20) {
                    if rec_off + 5 > payload.len() {
                        break;
                    }
                    let tag = payload[rec_off];
                    let (b1, b2, b3, b4) = (
                        payload[rec_off + 1],
                        payload[rec_off + 2],
                        payload[rec_off + 3],
                        payload[rec_off + 4],
                    );
                    if tag == 0x18 {
                        let yh = bcd_byte(b2);
                        let yl = bcd_byte(b3);
                        let mo = bcd_byte(b4);
                        if let (Some(yh), Some(yl), Some(mo)) = (yh, yl, mo) {
                            let _tz = b1;
                            y_m = Some((yh as u16 * 100 + yl as u16, mo));
                        }
                    } else if tag == 0x19 {
                        if let (Some(d), Some(h), Some(mi), Some(s)) =
                            (bcd_byte(b1), bcd_byte(b2), bcd_byte(b3), bcd_byte(b4))
                        {
                            d_hms = Some((d, h, mi, s));
                        }
                    }
                    rec_off += 5;
                }

                if let (Some((year, month)), Some((day, hour, minute, second))) = (y_m, d_hms) {
                    let ts = FileTimestamp {
                        year,
                        month,
                        day,
                        hour,
                        minute,
                        second,
                        tz_offset_mins: 0,
                    };
                    if ts.is_valid() && (1995..=2035).contains(&year) {
                        return Some(DetectedDate {
                            timestamp: ts,
                            source: "Camcorder MDPM".into(),
                        });
                    }
                }
            }
        }
    }
    None
}

fn detect_dvd_nav_ascii_date(data: &[u8]) -> Option<DetectedDate> {
    for i in 0..data.len().saturating_sub(24) {
        if data[i] == 0x00 && data[i + 1] == 0x00 && data[i + 2] == 0x01 && data[i + 3] == 0xBF {
            let end = (i + 1024).min(data.len());
            if let Some(det) = detect_ascii_date(&data[i + 4..end], 1995, 2030, "DVD NAV/RDI") {
                return Some(det);
            }
        }
    }
    None
}

fn detect_ascii_date(data: &[u8], min_yr: u16, max_yr: u16, source: &str) -> Option<DetectedDate> {
    for w in data.windows(10) {
        if matches!(w[4], b'-' | b'/') && w[7] == w[4] {
            if let Ok(s) = std::str::from_utf8(w) {
                if let Some(ts) = parse_flexible_ascii_date(s, min_yr, max_yr) {
                    return Some(DetectedDate {
                        timestamp: ts,
                        source: source.into(),
                    });
                }
            }
        }
    }
    None
}

fn parse_flexible_ascii_date(s: &str, min_yr: u16, max_yr: u16) -> Option<FileTimestamp> {
    let b = s.as_bytes();
    if b.len() < 10 {
        return None;
    }
    let sep = b[4];
    if !matches!(sep, b'-' | b'/' | b'_' | b'.' | b':') || b[7] != sep {
        return None;
    }
    if !b[0..4].iter().all(|c| c.is_ascii_digit())
        || !b[5..7].iter().all(|c| c.is_ascii_digit())
        || !b[8..10].iter().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let year: u16 = s[0..4].parse().ok()?;
    let month: u8 = s[5..7].parse().ok()?;
    let day: u8 = s[8..10].parse().ok()?;
    let ts = FileTimestamp {
        year,
        month,
        day,
        hour: 12,
        minute: 0,
        second: 0,
        tz_offset_mins: 0,
    };
    (ts.is_valid() && (min_yr..=max_yr).contains(&year)).then_some(ts)
}

fn detect_ffprobe_date(path: &Path) -> Option<DetectedDate> {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "quiet",
            "-show_entries",
            "format_tags=creation_time,date",
            "-of",
            "default=nw=1:nk=1",
        ])
        .arg(path)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(ts) = FileTimestamp::parse_user_date(trimmed) {
            if (1980..=2035).contains(&ts.year) {
                return Some(DetectedDate {
                    timestamp: ts,
                    source: "ffprobe metadata".into(),
                });
            }
        }
    }
    None
}

/// Extracts a calendar date (`YYYY-MM-DD`, `YYYY_MM_DD`, `YYYY.MM.DD`, or `YYYYMMDD`) from a file or folder name.
pub fn detect_date_from_name(name: &str) -> Option<DetectedDate> {
    let bytes = name.as_bytes();
    // Separated formats: YYYY-MM-DD, YYYY_MM_DD, YYYY.MM.DD
    for i in 0..bytes.len().saturating_sub(9) {
        let prev_ok = i == 0 || !bytes[i - 1].is_ascii_digit();
        let next_ok = i + 10 == bytes.len() || !bytes[i + 10].is_ascii_digit();
        if prev_ok && next_ok && matches!(bytes[i + 4], b'-' | b'_' | b'.') {
            if let Ok(s) = std::str::from_utf8(&bytes[i..i + 10]) {
                if let Some(ts) = parse_flexible_ascii_date(s, 1985, 2025) {
                    return Some(DetectedDate {
                        timestamp: ts,
                        source: "filename".into(),
                    });
                }
            }
        }
    }
    // Compact 8-digit YYYYMMDD
    for i in 0..bytes.len().saturating_sub(7) {
        let prev_ok = i == 0 || !bytes[i - 1].is_ascii_digit();
        let next_ok = i + 8 == bytes.len() || !bytes[i + 8].is_ascii_digit();
        if prev_ok && next_ok && bytes[i..i + 8].iter().all(|b| b.is_ascii_digit()) {
            let s = std::str::from_utf8(&bytes[i..i + 8]).ok()?;
            let year: u16 = s[0..4].parse().ok()?;
            let month: u8 = s[4..6].parse().ok()?;
            let day: u8 = s[6..8].parse().ok()?;
            let ts = FileTimestamp {
                year,
                month,
                day,
                hour: 12,
                minute: 0,
                second: 0,
                tz_offset_mins: 0,
            };
            if ts.is_valid() && (1985..=2025).contains(&year) {
                return Some(DetectedDate {
                    timestamp: ts,
                    source: "filename".into(),
                });
            }
        }
    }
    None
}

/// Returns `true` only if `ts` is from 1985+ and at least 48 hours older than the current clock,
/// preventing freshly dumped/copied "today" dates from being treated as original recording dates.
pub fn is_historical_mtime(ts: FileTimestamp) -> bool {
    if ts.year < 1985 {
        return false;
    }
    let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
        return false;
    };
    let now_secs = (now.as_secs() as i64).clamp(0, 10_000_000_000);
    let ts_secs = ts.to_unix_secs().clamp(-10_000_000_000, 10_000_000_000);
    discreaper_verified::calendar::is_historical_age(ts_secs, now_secs, MIN_HISTORICAL_AGE_SECS)
}
