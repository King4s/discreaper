use std::fs::{self, File};
use std::io::Write;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result};

use crate::date_detect::detect_file_internal_date;
use crate::fs_probe::{FileCategory, ImageSectorReader, SectorReader, SECTOR_2048};
use crate::report::DamageReport;
use crate::timestamp::{
    inject_jpeg_exif_if_missing, set_file_timestamps, stamp_video_creation_time,
};

#[derive(Debug, Clone)]
pub struct ExtractOptions {
    pub only_photo_video: bool,
    pub include_damaged: bool,
    pub sector_size: u64,
}

#[derive(Debug, Clone, Default)]
pub struct ExtractSummary {
    pub intact_count: usize,
    pub partial_count: usize,
    pub skipped_count: usize,
    pub bytes_written: u64,
}

fn safe_relative_path(raw: &str) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in Path::new(&raw.replace('\\', "/")).components() {
        if let Component::Normal(name) = comp {
            let cleaned: String = name
                .to_string_lossy()
                .chars()
                .map(|c| {
                    if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                        '_'
                    } else {
                        c
                    }
                })
                .collect();
            if !cleaned.is_empty() {
                out.push(cleaned);
            }
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from("unnamed_file.bin")
    } else {
        out
    }
}

/// Fault-tolerant extractor that copies files directly out of an ISO/BIN image,
/// sorting them into `intact/` and `partial/` without ever aborting on bad sectors.
pub fn extract_files(
    image_path: &Path,
    report: &DamageReport,
    out_dir: &Path,
    opts: &ExtractOptions,
) -> Result<ExtractSummary> {
    let mut reader = ImageSectorReader::open(image_path, opts.sector_size)
        .with_context(|| format!("Could not open image {}", image_path.display()))?;
    let intact_root = out_dir.join("intact");
    let partial_root = out_dir.join("partial");
    let mut sec = [0u8; SECTOR_2048];
    let mut summary = ExtractSummary::default();

    for fh in &report.files {
        if opts.only_photo_video
            && !matches!(
                fh.file.category,
                FileCategory::Photo
                    | FileCategory::Video
                    | FileCategory::Encrypted
                    | FileCategory::Archive
            )
        {
            summary.skipped_count += 1;
            continue;
        }
        if fh.is_damaged() && !opts.include_damaged {
            summary.skipped_count += 1;
            continue;
        }

        let base = if fh.is_damaged() {
            &partial_root
        } else {
            &intact_root
        };
        let dst_path = base.join(safe_relative_path(&fh.file.path));
        if let Some(parent) = dst_path.parent() {
            fs::create_dir_all(parent)?;
        }

        let mut dst = File::create(&dst_path)?;
        let mut remaining = fh.file.size_bytes;

        for &(start_lba, cnt) in &fh.file.extents {
            for off in 0..cnt {
                if remaining == 0 {
                    break;
                }
                if reader.read_sector_2048(start_lba + off, &mut sec).is_err() {
                    sec.fill(0);
                }
                let take = remaining.min(SECTOR_2048 as u64) as usize;
                dst.write_all(&sec[..take])?;
                remaining -= take as u64;
                summary.bytes_written += take as u64;
            }
        }
        // Pad if extents ended short of declared size
        while remaining > 0 {
            sec.fill(0);
            let take = remaining.min(SECTOR_2048 as u64) as usize;
            dst.write_all(&sec[..take])?;
            remaining -= take as u64;
            summary.bytes_written += take as u64;
        }

        drop(dst);
        let internal_ts = detect_file_internal_date(&dst_path).map(|d| d.timestamp);
        if let Some(ts) = internal_ts
            .or(fh.file.timestamp)
            .or(report.scan.creation_timestamp)
        {
            let ext = dst_path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase())
                .unwrap_or_default();
            if matches!(ext.as_str(), "jpg" | "jpeg") {
                let _ = inject_jpeg_exif_if_missing(&dst_path, ts, false);
                let _ = set_file_timestamps(&dst_path, ts);
            } else if matches!(ext.as_str(), "mp4" | "mov" | "m4v" | "mkv") && internal_ts.is_none()
            {
                let _ = stamp_video_creation_time(&dst_path, ts);
            } else {
                let _ = set_file_timestamps(&dst_path, ts);
            }
        }

        if fh.is_damaged() {
            summary.partial_count += 1;
        } else {
            summary.intact_count += 1;
        }
    }

    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs_probe::{ContentScan, DiscFile};
    use crate::mapfile::{SectorMap, SectorState};
    use crate::report::evaluate_damage;

    #[test]
    fn extracts_intact_and_partial_files_into_separate_dirs() {
        let dir = std::env::temp_dir().join("discreaper_extract_test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let img = dir.join("disc.iso");
        let out = dir.join("out");

        let mut data = vec![0u8; 10 * SECTOR_2048];
        data[2 * SECTOR_2048..2 * SECTOR_2048 + 3000].fill(0xAA);
        data[5 * SECTOR_2048..5 * SECTOR_2048 + 2500].fill(0xBB);
        fs::write(&img, &data).unwrap();

        let scan = ContentScan {
            files: vec![
                DiscFile {
                    path: "DCIM/OK.JPG".into(),
                    size_bytes: 3000,
                    extents: vec![(2, 2)],
                    category: FileCategory::Photo,
                    timestamp: None,
                },
                DiscFile {
                    path: "DCIM/PARTIAL.JPG".into(),
                    size_bytes: 2500,
                    extents: vec![(5, 2)],
                    category: FileCategory::Photo,
                    timestamp: None,
                },
                DiscFile {
                    path: "MUSIC/SONG.MP3".into(),
                    size_bytes: 1000,
                    extents: vec![(8, 1)],
                    category: FileCategory::Audio,
                    timestamp: None,
                },
            ],
            ..Default::default()
        };
        let mut map = SectorMap::new(10, 2048);
        map.set_range(0, 10, SectorState::Finished);
        map.set_range(6, 1, SectorState::Bad);
        let report = evaluate_damage(scan, &map);

        let sum = extract_files(
            &img,
            &report,
            &out,
            &ExtractOptions {
                only_photo_video: true,
                include_damaged: true,
                sector_size: 2048,
            },
        )
        .unwrap();

        assert_eq!(sum.intact_count, 1);
        assert_eq!(sum.partial_count, 1);
        assert_eq!(sum.skipped_count, 1);
        assert_eq!(
            fs::metadata(out.join("intact/DCIM/OK.JPG")).unwrap().len(),
            3000
        );
        assert_eq!(
            fs::metadata(out.join("partial/DCIM/PARTIAL.JPG"))
                .unwrap()
                .len(),
            2500
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
