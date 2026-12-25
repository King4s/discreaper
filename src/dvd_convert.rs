use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{anyhow, Context, Result};

use crate::date_detect::{
    detect_bytes_date, detect_date_from_name, detect_file_internal_date,
    detect_folder_fallback_date, index_image_dates, is_historical_mtime,
};
use crate::fs_probe::{scan_content, ImageSectorReader, SectorReader, SECTOR_2048};
use crate::timestamp::{set_file_timestamps, FileTimestamp};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoPreset {
    /// Universal H.264 + deinterlace + AAC 192k + faststart MP4 (Google Photos / iCloud / TV).
    CloudMp4,
    /// Bob deinterlace (50/60fps) for silky-smooth old interlaced camcorder DVDs.
    Smooth50Mp4,
    /// Fast lossless stream copy remux into MKV (no re-encoding).
    LosslessMkv,
}

impl VideoPreset {
    pub fn ext(self) -> &'static str {
        match self {
            Self::CloudMp4 | Self::Smooth50Mp4 => "mp4",
            Self::LosslessMkv => "mkv",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::CloudMp4 => "Cloud MP4 (H.264 25fps - Google Photos / iCloud / TV)",
            Self::Smooth50Mp4 => "Smooth 50/60fps MP4 (bob deinterlace for camcorder DVDs)",
            Self::LosslessMkv => "Lossless Remux (.mkv - fast stream copy, no re-encoding)",
        }
    }
}

#[derive(Debug, Clone)]
pub enum TitleSource {
    /// `(start_lba, sector_count, byte_len)` slices inside an `.iso` or `.bin` image.
    IsoExtents(Vec<(u64, u64, u64)>),
    /// Sequential host files (e.g. from a mounted DVD or `VIDEO_TS` folder).
    HostFiles(Vec<PathBuf>),
}

#[derive(Debug, Clone)]
pub struct TitleSet {
    pub id: String,
    pub display_name: String,
    pub part_count: usize,
    pub total_bytes: u64,
    #[allow(dead_code)]
    pub is_menu: bool,
    pub timestamp: Option<FileTimestamp>,
    pub date_source: Option<String>,
    pub source: TitleSource,
}

/// Verifies `ffmpeg` is available on PATH and returns its first version line.
pub fn check_ffmpeg() -> Result<String> {
    let out = Command::new("ffmpeg")
        .arg("-version")
        .output()
        .map_err(|_| {
            anyhow!(
                "ffmpeg was not found on PATH.\nInstall it with: {}",
                crate::platform::ffmpeg_install_hint()
            )
        })?;
    if !out.status.success() {
        return Err(anyhow!("ffmpeg returned an error during version check."));
    }
    let first = String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .unwrap_or("ffmpeg")
        .to_string();
    Ok(first)
}

/// Discovers DVD-Video `VTS_XX_Y.VOB` title sets, VCD/SVCD `AVSEQ*.DAT/.MPG`,
/// or loose `.vob`/`.mpg` files from either an `.iso`/`.bin` image or a host directory.
pub fn discover_titles(input: &Path, include_menus: bool) -> Result<(String, Vec<TitleSet>)> {
    if input.is_dir() {
        let mut raw = Vec::new();
        collect_host_files(input, &mut raw);
        let label = input
            .file_name()
            .and_then(|n| n.to_str())
            .map(sanitize_name)
            .unwrap_or_else(|| "DVD".into());
        let mut titles = group_host_titles(raw, include_menus);
        let folder_fb = detect_folder_fallback_date(input);
        for t in &mut titles {
            let mut found = None;
            if let TitleSource::HostFiles(paths) = &t.source {
                if let Some(first) = paths.first() {
                    found = detect_file_internal_date(first).or_else(|| {
                        first
                            .file_name()
                            .and_then(|n| n.to_str())
                            .and_then(detect_date_from_name)
                    });
                }
            }
            if found.is_none() {
                found = detect_date_from_name(&t.display_name)
                    .or_else(|| folder_fb.clone());
            }
            if let Some(det) = found {
                t.timestamp = Some(det.timestamp);
                t.date_source = Some(det.source);
            } else if let Some(ts) = t.timestamp.filter(|&m| is_historical_mtime(m)) {
                t.timestamp = Some(ts);
                t.date_source = Some("file date".into());
            } else {
                t.timestamp = None;
                t.date_source = None;
            }
        }
        Ok((label, titles))
    } else {
        let ss = if input
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("bin"))
        {
            2352u64
        } else {
            2048u64
        };
        let mut reader = ImageSectorReader::open(input, ss)
            .with_context(|| format!("Could not open image {}", input.display()))?;
        let scan = scan_content(&mut reader, 0, &[], 512);
        let date_index = index_image_dates(input, ss);
        let label = if !scan.volume_label.trim().is_empty() {
            sanitize_name(&scan.volume_label)
        } else {
            input
                .file_stem()
                .and_then(|n| n.to_str())
                .map(sanitize_name)
                .unwrap_or_else(|| "DVD".into())
        };
        let fs_label = if scan.filesystem.is_empty() {
            "disc".to_string()
        } else {
            scan.filesystem.clone()
        };
        let entries: Vec<(String, u64, Vec<(u64, u64)>, Option<FileTimestamp>)> = scan
            .files
            .into_iter()
            .map(|f| (f.path, f.size_bytes, f.extents, f.timestamp.or(scan.creation_timestamp)))
            .collect();
        let mut titles = group_iso_titles(entries, include_menus);
        let mut sec_buf = [0u8; SECTOR_2048];
        for t in &mut titles {
            // Check first 512 KiB of the title VOB for camcorder shooting date (MDPM / NAV)
            let mut cam_det = None;
            if let TitleSource::IsoExtents(exts) = &t.source {
                if let Some(&(start_lba, cnt, _)) = exts.first() {
                    let probe_secs = cnt.min(256);
                    let mut head = Vec::with_capacity(probe_secs as usize * SECTOR_2048);
                    for off in 0..probe_secs {
                        if reader.read_sector_2048(start_lba + off, &mut sec_buf).is_ok() {
                            head.extend_from_slice(&sec_buf);
                        }
                    }
                    cam_det = detect_bytes_date(&head, "vob");
                }
            }
            if let Some(det) = cam_det {
                t.timestamp = Some(det.timestamp);
                t.date_source = Some(det.source);
            } else if t.timestamp.is_some() {
                t.date_source = Some(fs_label.clone());
            } else if let Some(det) = date_index.volume_date.clone() {
                t.timestamp = Some(det.timestamp);
                t.date_source = Some(det.source);
            }
        }
        Ok((label, titles))
    }
}

fn collect_host_files(dir: &Path, out: &mut Vec<(String, PathBuf, u64, Option<FileTimestamp>)>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_host_files(&p, out);
        } else if let Ok(meta) = p.metadata() {
            let name = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string();
            let rel = p.to_string_lossy().replace('\\', "/");
            let mtime = meta.modified().ok().and_then(FileTimestamp::from_system_time);
            if !name.is_empty() {
                out.push((rel, p, meta.len(), mtime));
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct GroupKey {
    is_menu: bool,
    group_id: String,
    part_num: u32,
}

fn classify_video_file(path: &str) -> Option<(GroupKey, String)> {
    let norm = path.replace('\\', "/");
    let fname = norm.rsplit('/').next()?.to_ascii_uppercase();
    let upper_path = norm.to_ascii_uppercase();

    // DVD-Video main/menu VOB: VTS_XX_Y.VOB
    if fname.starts_with("VTS_") && fname.ends_with(".VOB") && fname.len() == 12 {
        let title_str = &fname[4..6];
        let part_str = &fname[7..8];
        if let (Ok(t_num), Ok(p_num)) = (title_str.parse::<u32>(), part_str.parse::<u32>()) {
            let is_menu = p_num == 0;
            let gid = if is_menu {
                format!("VTS_{t_num:02}_MENU")
            } else {
                format!("VTS_{t_num:02}")
            };
            let display = if is_menu {
                format!("Menu (Title {t_num:02})")
            } else {
                format!("Title {t_num:02}")
            };
            return Some((
                GroupKey {
                    is_menu,
                    group_id: gid,
                    part_num: p_num,
                },
                display,
            ));
        }
    }

    // DVD root menu VIDEO_TS.VOB
    if fname == "VIDEO_TS.VOB" {
        return Some((
            GroupKey {
                is_menu: true,
                group_id: "VIDEO_TS_MENU".into(),
                part_num: 0,
            },
            "Main Menu".into(),
        ));
    }

    // VCD / SVCD video tracks
    if (upper_path.contains("MPEGAV/") || upper_path.contains("MPEG2/"))
        && (fname.ends_with(".DAT") || fname.ends_with(".MPG") || fname.ends_with(".MPEG"))
    {
        let stem = fname.split('.').next().unwrap_or(&fname);
        let safe = sanitize_name(stem);
        return Some((
            GroupKey {
                is_menu: false,
                group_id: safe.clone(),
                part_num: 1,
            },
            format!("VCD {safe}"),
        ));
    }

    // Loose VOB / MPEG / MPG files
    if fname.ends_with(".VOB") || fname.ends_with(".MPG") || fname.ends_with(".MPEG") {
        let stem = fname.rsplit_once('.').map(|(b, _)| b).unwrap_or(&fname);
        let safe = sanitize_name(stem);
        return Some((
            GroupKey {
                is_menu: false,
                group_id: safe.clone(),
                part_num: 1,
            },
            safe,
        ));
    }

    None
}

pub fn group_iso_titles(
    files: Vec<(String, u64, Vec<(u64, u64)>, Option<FileTimestamp>)>,
    include_menus: bool,
) -> Vec<TitleSet> {
    let mut map: BTreeMap<
        (bool, String),
        (String, Vec<(u32, u64, Vec<(u64, u64)>, Option<FileTimestamp>)>),
    > = BTreeMap::new();

    for (path, size_bytes, extents, ts) in files {
        let Some((key, display)) = classify_video_file(&path) else {
            continue;
        };
        if key.is_menu && !include_menus {
            continue;
        }
        if size_bytes == 0 || extents.is_empty() {
            continue;
        }
        let entry = map
            .entry((key.is_menu, key.group_id))
            .or_insert_with(|| (display, Vec::new()));
        entry.1.push((key.part_num, size_bytes, extents, ts));
    }

    let mut out = Vec::new();
    for ((is_menu, id), (display_name, mut parts)) in map {
        parts.sort_by_key(|(pn, _, _, _)| *pn);
        let mut flat_exts = Vec::new();
        let mut total_bytes = 0u64;
        let mut best_ts: Option<FileTimestamp> = None;
        for (_, sz, exts, ts) in &parts {
            if best_ts.is_none() {
                best_ts = *ts;
            }
            let mut rem = *sz;
            total_bytes += sz;
            for &(start, cnt) in exts {
                let take = rem.min(cnt * SECTOR_2048 as u64);
                flat_exts.push((start, cnt, take));
                rem = rem.saturating_sub(take);
            }
        }
        out.push(TitleSet {
            id,
            display_name,
            part_count: parts.len(),
            total_bytes,
            is_menu,
            timestamp: best_ts,
            date_source: None,
            source: TitleSource::IsoExtents(flat_exts),
        });
    }
    out
}

fn group_host_titles(
    files: Vec<(String, PathBuf, u64, Option<FileTimestamp>)>,
    include_menus: bool,
) -> Vec<TitleSet> {
    let mut map: BTreeMap<(bool, String), (String, Vec<(u32, PathBuf, u64, Option<FileTimestamp>)>)> =
        BTreeMap::new();

    for (rel, path, size_bytes, ts) in files {
        let Some((key, display)) = classify_video_file(&rel) else {
            continue;
        };
        if key.is_menu && !include_menus {
            continue;
        }
        if size_bytes == 0 {
            continue;
        }
        let entry = map
            .entry((key.is_menu, key.group_id))
            .or_insert_with(|| (display, Vec::new()));
        entry.1.push((key.part_num, path, size_bytes, ts));
    }

    let mut out = Vec::new();
    for ((is_menu, id), (display_name, mut parts)) in map {
        parts.sort_by_key(|(pn, _, _, _)| *pn);
        let total_bytes: u64 = parts.iter().map(|(_, _, sz, _)| *sz).sum();
        let best_ts = parts.iter().find_map(|(_, _, _, ts)| *ts);
        let host_files: Vec<PathBuf> = parts.iter().map(|(_, p, _, _)| p.clone()).collect();
        out.push(TitleSet {
            id,
            display_name,
            part_count: host_files.len(),
            total_bytes,
            is_menu,
            timestamp: best_ts,
            date_source: None,
            source: TitleSource::HostFiles(host_files),
        });
    }
    out
}

/// Streams a `TitleSet` into `ffmpeg` stdin with fault-tolerant flags, producing Cloud-ready MP4/MKV.
pub fn convert_title_set(
    input_iso: Option<&Path>,
    title: &TitleSet,
    out_file: &Path,
    preset: VideoPreset,
    crf: u8,
    override_date: Option<FileTimestamp>,
    mut on_progress: impl FnMut(u64, u64),
) -> Result<()> {
    let effective_ts = override_date.or(title.timestamp);
    if let Some(parent) = out_file.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let mut cmd = Command::new("ffmpeg");
    cmd.args([
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-fflags",
        "+genpts+igndts+discardcorrupt",
        "-err_detect",
        "ignore_err",
        "-analyzeduration",
        "100M",
        "-probesize",
        "100M",
        "-i",
        "pipe:0",
    ]);

    match preset {
        VideoPreset::CloudMp4 => {
            cmd.args([
                "-vf",
                "bwdif=mode=0:parity=-1:deint=1",
                "-c:v",
                "libx264",
                "-preset",
                "medium",
                "-crf",
                &crf.clamp(14, 30).to_string(),
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-b:a",
                "192k",
                "-ac",
                "2",
                "-movflags",
                "+faststart",
            ]);
        }
        VideoPreset::Smooth50Mp4 => {
            cmd.args([
                "-vf",
                "bwdif=mode=1:parity=-1:deint=1",
                "-c:v",
                "libx264",
                "-preset",
                "medium",
                "-crf",
                &crf.clamp(14, 30).to_string(),
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-b:a",
                "192k",
                "-ac",
                "2",
                "-movflags",
                "+faststart",
            ]);
        }
        VideoPreset::LosslessMkv => {
            cmd.args(["-c", "copy"]);
        }
    }

    if let Some(ts) = effective_ts {
        cmd.args(["-metadata", &format!("creation_time={}", ts.to_iso8601_utc())]);
    }

    cmd.arg(out_file)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .context("Could not start ffmpeg - is it installed?")?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| anyhow!("Could not open stdin pipe to ffmpeg"))?;

    let mut fed = 0u64;
    let total = title.total_bytes.max(1);
    let write_res: Result<()> = match &title.source {
        TitleSource::IsoExtents(exts) => {
            let iso = input_iso.ok_or_else(|| anyhow!("Missing ISO path for IsoExtents"))?;
            let ss = if iso
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("bin"))
            {
                2352u64
            } else {
                2048u64
            };
            let mut reader = ImageSectorReader::open(iso, ss)?;
            let mut sec = [0u8; SECTOR_2048];
            for &(start_lba, cnt, byte_len) in exts {
                let mut rem = byte_len;
                for off in 0..cnt {
                    if rem == 0 {
                        break;
                    }
                    if reader.read_sector_2048(start_lba + off, &mut sec).is_err() {
                        sec.fill(0);
                    }
                    let take = rem.min(SECTOR_2048 as u64) as usize;
                    if stdin.write_all(&sec[..take]).is_err() {
                        break;
                    }
                    rem -= take as u64;
                    fed += take as u64;
                    if fed % (1024 * 1024) == 0 {
                        on_progress(fed, total);
                    }
                }
            }
            Ok(())
        }
        TitleSource::HostFiles(paths) => {
            let mut buf = vec![0u8; 256 * 1024];
            for p in paths {
                let Ok(mut f) = File::open(p) else {
                    continue;
                };
                loop {
                    let n = match f.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => n,
                        Err(_) => break,
                    };
                    if stdin.write_all(&buf[..n]).is_err() {
                        break;
                    }
                    fed += n as u64;
                    if fed % (1024 * 1024) == 0 {
                        on_progress(fed, total);
                    }
                }
            }
            Ok(())
        }
    };

    drop(stdin);
    let output = child.wait_with_output()?;
    on_progress(total, total);
    write_res?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(anyhow!("ffmpeg failed: {}", stderr.trim()));
    }
    if let Some(ts) = effective_ts {
        let _ = set_file_timestamps(out_file, ts);
    }
    Ok(())
}

pub fn sanitize_name(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('_');
    if trimmed.is_empty() {
        "DVD".into()
    } else {
        trimmed.chars().take(40).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_vts_titles_and_skips_menus() {
        let files = vec![
            ("VIDEO_TS/VIDEO_TS.VOB".into(), 50_000, vec![(10, 25)], None),
            ("VIDEO_TS/VTS_01_0.VOB".into(), 100_000, vec![(40, 50)], None),
            ("VIDEO_TS/VTS_01_2.VOB".into(), 400_000, vec![(200, 200)], None),
            ("VIDEO_TS/VTS_01_1.VOB".into(), 500_000, vec![(100, 250)], None),
            ("VIDEO_TS/VTS_02_1.VOB".into(), 200_000, vec![(500, 100)], None),
            ("VIDEO_TS/VTS_01_1.IFO".into(), 4096, vec![(35, 2)], None),
        ];

        let no_menu = group_iso_titles(files.clone(), false);
        assert_eq!(no_menu.len(), 2);
        assert_eq!(no_menu[0].id, "VTS_01");
        assert_eq!(no_menu[0].part_count, 2);
        assert_eq!(no_menu[0].total_bytes, 900_000);
        // Ensure VTS_01_1 (lba 100) precedes VTS_01_2 (lba 200)!
        if let TitleSource::IsoExtents(exts) = &no_menu[0].source {
            assert_eq!(exts[0].0, 100);
            assert_eq!(exts[1].0, 200);
        } else {
            panic!("expected IsoExtents");
        }
        assert_eq!(no_menu[1].id, "VTS_02");

        let with_menu = group_iso_titles(files, true);
        assert_eq!(with_menu.len(), 4);
    }

    #[test]
    fn groups_vcd_tracks() {
        let files = vec![("MPEGAV/AVSEQ01.DAT".into(), 1_000_000, vec![(50, 500)], None)];
        let titles = group_iso_titles(files, false);
        assert_eq!(titles.len(), 1);
        assert_eq!(titles[0].id, "AVSEQ01");
    }
}
