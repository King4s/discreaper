use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};

use crate::cli_output;
use crate::disc::{generate_cue_sheet, probe_disc, ReadMode, RequestedMode};
use crate::engine::{EngineConfig, EngineSnapshot, RescueEngine};
use crate::fs_probe::{compute_disc_fingerprint, scan_content, ContentVerdict, DriveSectorReader};
use crate::html_report::write_html_report;
use crate::mapfile::SectorMap;
use crate::report::{analyze_damage, compute_sha256, print_damage_summary, write_report_file};
use crate::scsi::media_id::probe_media_id;
use crate::scsi::mmc::MmcDrive;
use crate::scsi::{normalize_drive_path, NativeScsiTransport, SenseClass};
use crate::tui;

pub struct BatchOptions {
    pub drive: String,
    pub out_dir: PathBuf,
    pub only_photo_video: bool,
    pub include_unknown: bool,
    pub fast_only: bool,
    pub retries: u32,
    pub stop_after_stale: Option<u32>,
    pub chunk: u32,
    pub skip: u64,
    pub max_skip: u64,
    pub reseek_distance: u64,
    pub c2_votes: usize,
    pub speed: Option<u16>,
    pub salvage_raw: bool,
    pub no_tune: bool,
    pub no_tui: bool,
    pub no_hash: bool,
}

/// Scans `out_dir` for existing `.map` files and indexes `# fingerprint:` for auto-resume.
pub fn index_existing_maps(out_dir: &Path) -> HashMap<String, (PathBuf, PathBuf)> {
    let mut index = HashMap::new();
    let Ok(entries) = fs::read_dir(out_dir) else {
        return index;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("map") {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        for line in text.lines().take(20) {
            if let Some(rest) = line.trim().strip_prefix("# fingerprint:") {
                let fp = rest.trim().to_string();
                if !fp.is_empty() {
                    let img_str = path.to_string_lossy();
                    if let Some(base) = img_str.strip_suffix(".map") {
                        let img = PathBuf::from(base);
                        if img.exists() {
                            index.insert(fp, (img, path.clone()));
                        }
                    }
                }
                break;
            }
        }
    }
    index
}

fn append_batch_log(out_dir: &Path, line: &str) {
    let log_path = out_dir.join("batch_log.txt");
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(log_path) {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let _ = writeln!(f, "[{secs}] {line}");
    }
}

fn sanitize_label(label: &str) -> String {
    let s: String = label
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = s.trim_matches('_');
    if trimmed.is_empty() {
        "DISC".into()
    } else {
        trimmed.chars().take(32).collect()
    }
}

fn wait_for_disc_present(dev: &str) -> Result<MmcDrive<NativeScsiTransport>> {
    println!("\nInsert next CD/DVD into {dev} (Ctrl+C to stop batch)...");
    loop {
        if let Ok(transport) = NativeScsiTransport::open(dev) {
            let mut mmc = MmcDrive::new(transport);
            match mmc.test_unit_ready() {
                Ok(()) => return Ok(mmc),
                Err(e) if e.sense_class() == Some(SenseClass::UnitAttention) => {
                    thread::sleep(Duration::from_millis(600));
                    if mmc.test_unit_ready().is_ok() {
                        return Ok(mmc);
                    }
                }
                Err(_) => {}
            }
        }
        thread::sleep(Duration::from_secs(1));
    }
}

fn wait_for_disc_removed(dev: &str) {
    println!("Waiting for disc to be removed from {dev}...");
    loop {
        if let Ok(transport) = NativeScsiTransport::open(dev) {
            let mut mmc = MmcDrive::new(transport);
            match mmc.test_unit_ready() {
                Err(e) if e.sense_class() == Some(SenseClass::NoMedium) => return,
                Err(_) => return,
                Ok(()) => {}
            }
        } else {
            return;
        }
        thread::sleep(Duration::from_secs(1));
    }
}

/// Interactive stack/batch processor: probes each inserted disc, auto-resumes by fingerprint,
/// skips music-only discs with auto-eject, and dumps photo/video discs to `out_dir`.
pub fn run_batch(opts: BatchOptions) -> Result<()> {
    let dev = normalize_drive_path(&opts.drive)?;
    fs::create_dir_all(&opts.out_dir)
        .with_context(|| format!("Could not create {}", opts.out_dir.display()))?;
    let mut fp_index = index_existing_maps(&opts.out_dir);
    println!(
        "=== DiscReaper Batch Mode ===\nDrive:       {dev}\nOutput:      {}\nAuto-resume index: {} existing mapfiles\nFilter:      {}",
        opts.out_dir.display(),
        fp_index.len(),
        if opts.only_photo_video {
            "Photos/videos/encrypted only"
        } else {
            "All discs"
        }
    );

    loop {
        let mut mmc = wait_for_disc_present(&dev)?;
        let info = match probe_disc(&mut mmc, None) {
            Ok(i) => i,
            Err(e) => {
                println!("Could not probe disc: {e}");
                thread::sleep(Duration::from_secs(2));
                continue;
            }
        };
        let session_start = mmc.read_last_session_start().unwrap_or(0) as u64;
        let media_id = probe_media_id(&mut mmc, info.profile.family());
        let (scan, fingerprint) = {
            let mut reader = DriveSectorReader { drive: &mut mmc };
            let s = scan_content(&mut reader, session_start, &info.tracks, 256);
            let fp = compute_disc_fingerprint(&info, &mut reader, session_start);
            (s, fp)
        };

        cli_output::print_content_scan(&scan, &fingerprint);

        let resume_entry = fp_index.get(&fingerprint).cloned();
        let should_dump = if resume_entry.is_some() {
            println!("AUTO-RESUME: Recognized disc via fingerprint {fingerprint}!");
            true
        } else if !opts.only_photo_video {
            true
        } else {
            match scan.verdict {
                ContentVerdict::DumpMedia | ContentVerdict::EncryptedOrArchive => true,
                ContentVerdict::Unknown => opts.include_unknown,
                ContentVerdict::SkipMusic | ContentVerdict::OtherData => false,
            }
        };

        if !should_dump {
            println!(
                "SKIPPING: {} - {} (ejecting tray)",
                scan.volume_label, scan.verdict_reason
            );
            append_batch_log(
                &opts.out_dir,
                &format!("SKIP fp={fingerprint} label='{}' reason='{}'", scan.volume_label, scan.verdict_reason),
            );
            crate::platform::play_retro_beep(false);
            let _ = mmc.start_stop_unit(true);
            wait_for_disc_removed(&dev);
            continue;
        }

        let (image_path, map_path) = if let Some((img, mp)) = resume_entry {
            (img, mp)
        } else {
            let ext = if info.has_audio_track() && info.profile.family() == crate::disc::DiscFamily::Cd {
                "bin"
            } else {
                "iso"
            };
            let label = sanitize_label(&scan.volume_label);
            let fp8 = &fingerprint[..fingerprint.len().min(8)];
            let name = format!("{label}_{fp8}.{ext}");
            let img = opts.out_dir.join(&name);
            let mp = PathBuf::from(format!("{}.map", img.display()));
            (img, mp)
        };

        let resolved_mode: ReadMode = info.resolve_read_mode(RequestedMode::Auto, &image_path);
        let sector_size = resolved_mode.image_sector_size() as u64;
        let sector_map = if map_path.exists() {
            SectorMap::load(&map_path, sector_size).unwrap_or_else(|_| {
                SectorMap::new(info.total_sectors, sector_size)
            })
        } else {
            SectorMap::new(info.total_sectors, sector_size)
        };

        if resolved_mode.is_raw_cd() {
            let cue_path = image_path.with_extension("cue");
            let bin_name = image_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("disc.bin");
            let _ = fs::write(&cue_path, generate_cue_sheet(bin_name, &info));
        }

        let cfg = EngineConfig {
            drive_path: dev.clone(),
            drive_model: info.inquiry.display_name(),
            disc_profile_name: info.profile.name().to_string(),
            disc_family: info.profile.family(),
            mode: resolved_mode,
            image_path: image_path.clone(),
            map_path: map_path.clone(),
            fingerprint: fingerprint.clone(),
            session_start_lba: session_start,
            chunk_sectors: opts.chunk.max(1),
            skip_sectors: opts.skip.max(1),
            max_skip_sectors: opts.max_skip.max(opts.skip.max(1)),
            retries: opts.retries,
            infinite: false,
            reseek_distance: opts.reseek_distance,
            c2_votes: opts.c2_votes.max(1),
            salvage_raw: opts.salvage_raw,
            initial_speed_mult: opts.speed,
            capacity_is_estimated: info.capacity_is_estimated,
            tune_error_recovery: !opts.no_tune,
            fast_only: opts.fast_only,
            stop_after_stale: opts.stop_after_stale,
            per_sector_speed_sweep: true,
            target_ranges: None,
            outer_first: false,
            thermal_cooldown_secs: 15,
        };

        let snapshot = Arc::new(Mutex::new(EngineSnapshot::new(&cfg, sector_map.stats())));
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let snap_worker = snapshot.clone();
        let mut engine = RescueEngine::new(mmc, cfg, sector_map, snap_worker, cmd_rx)
            .context("Could not start rescue engine in batch mode")?;
        let worker = thread::spawn(move || engine.run());
        if opts.no_tui {
            cli_output::run_plain_progress(snapshot);
        } else {
            let _ = tui::run_tui(snapshot, cmd_tx);
        }
        let _ = worker.join();

        if let Ok(final_map) = SectorMap::load(&map_path, sector_size) {
            let dmg = analyze_damage(&image_path, &final_map, session_start, sector_size).ok();
            if let Some(ref d) = dmg {
                print_damage_summary(d);
            }
            let sha = if opts.no_hash {
                None
            } else {
                println!("Computing SHA-256...");
                compute_sha256(&image_path).ok()
            };
            let summary = format!("{} ({})", info.inquiry.display_name(), info.profile);
            let report_path = PathBuf::from(format!("{}.report.txt", image_path.display()));
            let _ = write_report_file(
                &report_path,
                &image_path,
                &final_map,
                &summary,
                &fingerprint,
                dmg.as_ref(),
                sha.as_deref(),
            );
            let html_path = PathBuf::from(format!("{}.report.html", image_path.display()));
            let _ = write_html_report(
                &html_path,
                &image_path,
                &final_map,
                &summary,
                media_id.as_ref(),
                &fingerprint,
                dmg.as_ref(),
                sha.as_deref(),
            );
            let st = final_map.stats();
            append_batch_log(
                &opts.out_dir,
                &format!(
                    "DUMP fp={fingerprint} file='{}' recovered={:.2}% bad={}",
                    image_path.display(),
                    st.recovered_pct(),
                    st.bad
                ),
            );
            fp_index.insert(fingerprint, (image_path, map_path));
        }

        crate::platform::play_retro_beep(true);
        if let Ok(transport) = NativeScsiTransport::open(&dev) {
            let mut mmc_eject = MmcDrive::new(transport);
            let _ = mmc_eject.start_stop_unit(true);
        }
        wait_for_disc_removed(&dev);
    }
}
