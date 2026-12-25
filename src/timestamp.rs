use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Context, Result};

use crate::scsi::atomic_replace_file;

/// Calendar date/time with timezone offset in minutes (east of UTC is positive).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct FileTimestamp {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    pub tz_offset_mins: i16,
}

impl FileTimestamp {
    pub fn is_valid(self) -> bool {
        (1970..=2100).contains(&self.year)
            && (1..=12).contains(&self.month)
            && (1..=31).contains(&self.day)
            && self.hour <= 23
            && self.minute <= 59
            && self.second <= 59
    }

    /// Parses `"YYYY-MM-DD"`, `"YYYY-MM-DD HH:MM"`, `"YYYY-MM-DD HH:MM:SS"`, or ISO-8601 `"YYYY-MM-DDTHH:MM:SS"`.
    /// Date-only strings default to `12:00:00` UTC so timezone shifts never move the day backward.
    pub fn parse_user_date(raw: &str) -> Result<Self> {
        let s = raw.trim().replace('T', " ").replace('t', " ");
        let s = s.trim_end_matches('Z').trim_end_matches('z').trim();
        let (date_part, time_part) = match s.split_once(' ') {
            Some((d, t)) => (d.trim(), Some(t.trim())),
            None => (s, None),
        };
        let dp: Vec<&str> = date_part.split('-').collect();
        if dp.len() != 3 {
            return Err(anyhow!(
                "Invalid date format: '{raw}' (use e.g. 2009-08-14 or 2009-08-14 12:30)"
            ));
        }
        let year: u16 = dp[0].parse().context("Invalid year")?;
        let month: u8 = dp[1].parse().context("Invalid month")?;
        let day: u8 = dp[2].parse().context("Invalid day")?;

        let (hour, minute, second) = if let Some(tp) = time_part {
            let tparts: Vec<&str> = tp.split(':').collect();
            let h: u8 = tparts.first().and_then(|v| v.parse().ok()).unwrap_or(12);
            let m: u8 = tparts.get(1).and_then(|v| v.parse().ok()).unwrap_or(0);
            let sec: u8 = tparts.get(2).and_then(|v| v.parse().ok()).unwrap_or(0);
            (h, m, sec)
        } else {
            (12, 0, 0)
        };

        let ts = Self {
            year,
            month,
            day,
            hour,
            minute,
            second,
            tz_offset_mins: 0,
        };
        if !ts.is_valid() {
            return Err(anyhow!("Date out of valid range: '{raw}'"));
        }
        Ok(ts)
    }

    pub fn to_date_str(self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }

    pub fn to_exif_string(self) -> String {
        format!(
            "{:04}:{:02}:{:02} {:02}:{:02}:{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }

    /// Converts local timestamp + offset to Unix seconds (UTC).
    pub fn to_unix_secs(self) -> i64 {
        let days = days_from_civil(self.year as i64, self.month as u32, self.day as u32);
        let local_secs = days * 86_400
            + (self.hour as i64) * 3_600
            + (self.minute as i64) * 60
            + (self.second as i64);
        local_secs - (self.tz_offset_mins as i64) * 60
    }

    /// Formats timestamp in UTC ISO-8601 (`YYYY-MM-DDTHH:MM:SSZ`) for `ffmpeg -metadata creation_time=...`.
    pub fn to_iso8601_utc(self) -> String {
        let utc = Self::from_unix_secs(self.to_unix_secs());
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
            utc.year, utc.month, utc.day, utc.hour, utc.minute, utc.second
        )
    }

    pub fn from_unix_secs(unix_secs: i64) -> Self {
        let days = unix_secs.div_euclid(86_400);
        let secs_of_day = unix_secs.rem_euclid(86_400);
        let (year, month, day) = civil_from_days(days);
        let hour = (secs_of_day / 3_600) as u8;
        let minute = ((secs_of_day % 3_600) / 60) as u8;
        let second = (secs_of_day % 60) as u8;
        Self {
            year: year.clamp(1970, 2100) as u16,
            month,
            day,
            hour,
            minute,
            second,
            tz_offset_mins: 0,
        }
    }

    pub fn from_system_time(st: SystemTime) -> Option<Self> {
        let secs = st.duration_since(UNIX_EPOCH).ok()?.as_secs() as i64;
        let ts = Self::from_unix_secs(secs);
        ts.is_valid().then_some(ts)
    }
}

/// Howard Hinnant's exact civil-to-days algorithm (days since 1970-01-01).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let d = day as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

/// Inverse civil-from-days algorithm (UTC).
fn civil_from_days(z: i64) -> (i64, u8, u8) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as u8, d as u8)
}

/// Sets both Windows `CreationTime` and `LastWriteTime` on `path`.
#[cfg(windows)]
pub fn set_file_timestamps(path: &Path, ts: FileTimestamp) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, SetFileTime, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES,
        OPEN_EXISTING,
    };

    let unix = ts.to_unix_secs();
    let ticks = (unix.saturating_add(11_644_473_600)).max(0) as u64 * 10_000_000;
    let ft = FILETIME {
        dwLowDateTime: (ticks & 0xFFFF_FFFF) as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_WRITE_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }
    let ok = unsafe { SetFileTime(handle, &ft, std::ptr::null(), &ft) };
    unsafe {
        CloseHandle(handle);
    }
    if ok == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(unix)]
fn set_unix_utimensat(path: &Path, unix_secs: i64) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid path"))?;
    let ts = libc::timespec {
        tv_sec: unix_secs as libc::time_t,
        tv_nsec: 0,
    };
    let times = [ts, ts];
    let rc = unsafe { libc::utimensat(libc::AT_FDCWD, c_path.as_ptr(), times.as_ptr(), 0) };
    if rc != 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(target_os = "macos")]
pub fn set_file_timestamps(path: &Path, ts: FileTimestamp) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let unix = ts.to_unix_secs();
    if let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) {
        #[repr(C)]
        struct TimeAttrs {
            crtime: libc::timespec,
            modtime: libc::timespec,
        }
        let mut attrlist: libc::attrlist = unsafe { std::mem::zeroed() };
        attrlist.bitmapcount = libc::ATTR_BIT_MAP_COUNT;
        attrlist.commonattr = libc::ATTR_CMN_CRTIME | libc::ATTR_CMN_MODTIME;
        let t = libc::timespec {
            tv_sec: unix as libc::time_t,
            tv_nsec: 0,
        };
        let mut attrs = TimeAttrs {
            crtime: t,
            modtime: t,
        };
        let rc = unsafe {
            libc::setattrlist(
                c_path.as_ptr(),
                &mut attrlist as *mut _ as *mut libc::c_void,
                &mut attrs as *mut _ as *mut libc::c_void,
                std::mem::size_of::<TimeAttrs>(),
                0,
            )
        };
        if rc == 0 {
            return Ok(());
        }
    }
    set_unix_utimensat(path, unix)
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn set_file_timestamps(path: &Path, ts: FileTimestamp) -> std::io::Result<()> {
    set_unix_utimensat(path, ts.to_unix_secs())
}

#[cfg(not(any(windows, unix)))]
pub fn set_file_timestamps(_path: &Path, _ts: FileTimestamp) -> std::io::Result<()> {
    Ok(())
}

/// Checks if a JPEG already contains an EXIF `YYYY:MM:DD HH:MM:SS` timestamp in its header.
fn jpeg_has_exif_date(data: &[u8]) -> bool {
    let limit = data.len().min(64 * 1024);
    data[..limit].windows(19).any(|w| {
        w[4] == b':'
            && w[7] == b':'
            && w[10] == b' '
            && w[13] == b':'
            && w[16] == b':'
            && w[0..4].iter().all(|b| b.is_ascii_digit())
            && w[5..7].iter().all(|b| b.is_ascii_digit())
            && w[8..10].iter().all(|b| b.is_ascii_digit())
    })
}

/// Builds a minimal, spec-compliant EXIF APP1 segment (Little-Endian TIFF) with
/// `DateTime` (0x0132), `DateTimeOriginal` (0x9003), and `CreateDate` (0x9004).
fn build_exif_app1(ts: FileTimestamp) -> Vec<u8> {
    let dt_str = format!("{}\0", ts.to_exif_string());
    let dt_bytes = dt_str.as_bytes(); // 20 bytes
    let mut tiff = Vec::with_capacity(112);

    // TIFF Header (8 bytes)
    tiff.extend_from_slice(b"II"); // Little-endian
    tiff.extend_from_slice(&42u16.to_le_bytes());
    tiff.extend_from_slice(&8u32.to_le_bytes()); // Offset to IFD0

    // IFD0 at offset 8: 2 entries (0x0132 DateTime, 0x8769 ExifIFD) + 4-byte next IFD
    let ifd0_size = 2 + 2 * 12 + 4; // 30 -> ends at offset 38
    let exif_ifd_off = (8 + ifd0_size) as u32; // 38
    let exif_ifd_size = 2 + 2 * 12 + 4; // 30 -> ends at offset 68
    let dt_off = exif_ifd_off + exif_ifd_size as u32; // 68

    tiff.extend_from_slice(&2u16.to_le_bytes());
    // Tag 0x0132: DateTime (ASCII, count=20)
    tiff.extend_from_slice(&0x0132u16.to_le_bytes());
    tiff.extend_from_slice(&2u16.to_le_bytes());
    tiff.extend_from_slice(&20u32.to_le_bytes());
    tiff.extend_from_slice(&dt_off.to_le_bytes());
    // Tag 0x8769: ExifIFD pointer (LONG, count=1)
    tiff.extend_from_slice(&0x8769u16.to_le_bytes());
    tiff.extend_from_slice(&4u16.to_le_bytes());
    tiff.extend_from_slice(&1u32.to_le_bytes());
    tiff.extend_from_slice(&exif_ifd_off.to_le_bytes());
    tiff.extend_from_slice(&0u32.to_le_bytes()); // next IFD = 0

    // ExifIFD at offset 38: 2 entries (0x9003 DateTimeOriginal, 0x9004 CreateDate)
    tiff.extend_from_slice(&2u16.to_le_bytes());
    for tag in [0x9003u16, 0x9004u16] {
        tiff.extend_from_slice(&tag.to_le_bytes());
        tiff.extend_from_slice(&2u16.to_le_bytes());
        tiff.extend_from_slice(&20u32.to_le_bytes());
        tiff.extend_from_slice(&dt_off.to_le_bytes());
    }
    tiff.extend_from_slice(&0u32.to_le_bytes());
    // Shared ASCII timestamp at offset 68
    tiff.extend_from_slice(dt_bytes);

    let payload_len = 6 + tiff.len(); // "Exif\0\0" + tiff
    let seg_len = (payload_len + 2) as u16;
    let mut app1 = Vec::with_capacity(payload_len + 4);
    app1.extend_from_slice(&[0xFF, 0xE1]);
    app1.extend_from_slice(&seg_len.to_be_bytes());
    app1.extend_from_slice(b"Exif\0\0");
    app1.extend_from_slice(&tiff);
    app1
}

/// Inserts an EXIF `DateTimeOriginal` APP1 segment into a JPEG if missing (or when `overwrite` is true).
/// Returns `Ok(true)` if the file was updated, `Ok(false)` if left untouched.
pub fn inject_jpeg_exif_if_missing(
    path: &Path,
    ts: FileTimestamp,
    overwrite: bool,
) -> Result<bool> {
    let data = fs::read(path)?;
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return Ok(false);
    }
    if !overwrite && jpeg_has_exif_date(&data) {
        return Ok(false);
    }

    let app1 = build_exif_app1(ts);
    let mut out = Vec::with_capacity(data.len() + app1.len());
    out.extend_from_slice(&data[..2]);
    out.extend_from_slice(&app1);
    out.extend_from_slice(&data[2..]);

    let tmp = path.with_extension("jpg.exif.tmp");
    {
        let mut f = File::create(&tmp)?;
        f.write_all(&out)?;
        f.sync_all()?;
    }
    atomic_replace_file(&tmp, path)?;
    Ok(true)
}

/// Losslessly stamps `creation_time` into an MP4/MOV/M4V/MKV via `ffmpeg -c copy`,
/// then sets Windows `CreationTime` / `LastWriteTime`.
pub fn stamp_video_creation_time(path: &Path, ts: FileTimestamp) -> Result<()> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("mp4")
        .to_ascii_lowercase();
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("video");
    let tmp = path.with_file_name(format!("{stem}.stamp_tmp.{ext}"));
    let meta = format!("creation_time={}", ts.to_iso8601_utc());

    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(path)
        .args(["-c", "copy", "-map", "0", "-metadata", &meta]);
    if matches!(ext.as_str(), "mp4" | "mov" | "m4v") {
        cmd.args(["-movflags", "+faststart"]);
    }
    cmd.arg(&tmp);

    let out = cmd
        .output()
        .context("Could not start ffmpeg for date stamping")?;
    if !out.status.success() {
        let _ = fs::remove_file(&tmp);
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(anyhow!("ffmpeg date stamping failed: {}", stderr.trim()));
    }
    atomic_replace_file(&tmp, path)?;
    set_file_timestamps(path, ts)?;
    Ok(())
}

#[derive(Debug, Clone, Default)]
pub struct StampSummary {
    pub videos_stamped: usize,
    pub jpegs_exif_added: usize,
    pub files_touched: usize,
    pub errors: Vec<String>,
}

/// Recursively stamps a file or directory with `ts` (MP4/MOV/MKV metadata + JPEG EXIF + Windows file dates).
pub fn stamp_path_dates(
    target: &Path,
    ts: FileTimestamp,
    overwrite_exif: bool,
) -> Result<StampSummary> {
    let mut files = Vec::new();
    collect_files(target, &mut files);
    let mut summary = StampSummary::default();

    for p in files {
        let ext = p
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();

        if matches!(ext.as_str(), "mp4" | "mov" | "m4v" | "mkv") {
            match stamp_video_creation_time(&p, ts) {
                Ok(()) => summary.videos_stamped += 1,
                Err(e) => summary
                    .errors
                    .push(format!("{}: {e}", p.display())),
            }
        } else if matches!(ext.as_str(), "jpg" | "jpeg") {
            match inject_jpeg_exif_if_missing(&p, ts, overwrite_exif) {
                Ok(true) => summary.jpegs_exif_added += 1,
                Ok(false) => {}
                Err(e) => summary.errors.push(format!("{}: {e}", p.display())),
            }
            let _ = set_file_timestamps(&p, ts);
        } else {
            let _ = set_file_timestamps(&p, ts);
        }
        summary.files_touched += 1;
    }

    Ok(summary)
}

fn collect_files(path: &Path, out: &mut Vec<std::path::PathBuf>) {
    if path.is_file() {
        out.push(path.to_path_buf());
        return;
    }
    if let Ok(rd) = fs::read_dir(path) {
        for entry in rd.flatten() {
            collect_files(&entry.path(), out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_and_unix_roundtrip_and_leap_years() {
        let ts = FileTimestamp {
            year: 1970,
            month: 1,
            day: 1,
            hour: 0,
            minute: 0,
            second: 0,
            tz_offset_mins: 0,
        };
        assert_eq!(ts.to_unix_secs(), 0);
        assert_eq!(ts.to_iso8601_utc(), "1970-01-01T00:00:00Z");

        let leap = FileTimestamp::parse_user_date("2004-02-29 09:30:15").unwrap();
        assert_eq!(FileTimestamp::from_unix_secs(leap.to_unix_secs()), leap);

        let tz = FileTimestamp {
            year: 2010,
            month: 8,
            day: 14,
            hour: 10,
            minute: 0,
            second: 0,
            tz_offset_mins: 120, // UTC+2
        };
        assert_eq!(tz.to_iso8601_utc(), "2010-08-14T08:00:00Z");
    }

    #[test]
    fn injects_exif_date_only_when_missing() {
        let dir = std::env::temp_dir().join("discreaper_exif_test");
        let _ = fs::create_dir_all(&dir);
        let p = dir.join("test.jpg");
        fs::write(&p, [0xFF, 0xD8, 0xFF, 0xD9]).unwrap();

        let ts = FileTimestamp::parse_user_date("2008-05-17").unwrap();
        assert!(inject_jpeg_exif_if_missing(&p, ts, false).unwrap());
        let after = fs::read(&p).unwrap();
        assert!(after.starts_with(&[0xFF, 0xD8, 0xFF, 0xE1]));
        assert!(after.windows(6).any(|w| w == b"Exif\0\0"));
        assert!(jpeg_has_exif_date(&after));

        // Second call without overwrite does NOT touch it
        assert!(!inject_jpeg_exif_if_missing(&p, ts, false).unwrap());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_file_timestamps_updates_mtime() {
        let dir = std::env::temp_dir().join("discreaper_ts_test");
        let _ = fs::create_dir_all(&dir);
        let p = dir.join("sample.bin");
        fs::write(&p, b"hello").unwrap();

        let target = FileTimestamp::parse_user_date("2011-06-15 12:30:00").unwrap();
        set_file_timestamps(&p, target).unwrap();
        let meta = fs::metadata(&p).unwrap();
        let secs = meta
            .modified()
            .unwrap()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        assert_eq!(secs, target.to_unix_secs());
        let _ = fs::remove_dir_all(&dir);
    }
}
