use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;

use anyhow::{anyhow, Context, Result};

use crate::carver::{carve_image, CarveOptions};
use crate::cli_output;
use crate::disc::{generate_cue_sheet, probe_disc, ReadMode, RequestedMode};
use crate::engine::{EngineConfig, EngineSnapshot, RescueEngine};
use crate::extract::{extract_files, ExtractOptions};
use crate::fs_probe::{compute_disc_fingerprint, scan_content, ContentVerdict, DriveSectorReader};
use crate::html_report::write_html_report;
use crate::mapfile::SectorMap;
use crate::merge::merge_images;
use crate::picker::{run_file_picker, PickerAction};
use crate::report::{
    analyze_damage, compute_sha256, mount_iso, open_in_explorer, print_damage_summary,
    unmount_iso, write_report_file,
};
use crate::scsi::media_id::probe_media_id;
use crate::scsi::mmc::MmcDrive;
use crate::scsi::{normalize_drive_path, NativeScsiTransport, ScsiError};
use crate::tui;

pub fn default_map_path(output: &Path) -> PathBuf {
    let mut s = output.as_os_str().to_os_string();
    s.push(".map");
    PathBuf::from(s)
}

pub fn default_report_path(output: &Path) -> PathBuf {
    let mut s = output.as_os_str().to_os_string();
    s.push(".report.txt");
    PathBuf::from(s)
}

pub fn default_html_path(output: &Path) -> PathBuf {
    let mut s = output.as_os_str().to_os_string();
    s.push(".report.html");
    PathBuf::from(s)
}

pub fn format_open_error(err: ScsiError) -> anyhow::Error {
    match err {
        ScsiError::AccessDenied { path } => {
            if cfg!(windows) {
                anyhow!(
                    "Access denied to {path}.\nWindows requires Administrator privileges for raw SCSI/SPTI access.\nRun PowerShell or Terminal as Administrator."
                )
            } else if cfg!(target_os = "linux") {
                anyhow!(
                    "Access denied to {path}.\nAdd your user to the `optical`/`cdrom` group (e.g. `sudo usermod -aG optical $USER`), or run with `sudo`."
                )
            } else {
                anyhow!(
                    "Access denied to {path}.\nUnmount the disc if busy or run with `sudo`."
                )
            }
        }
        other => anyhow!(other),
    }
}

pub fn run_engine_ui(
    mmc: MmcDrive<NativeScsiTransport>,
    cfg: EngineConfig,
    sector_map: SectorMap,
    no_tui: bool,
) -> Result<()> {
    let snapshot = Arc::new(Mutex::new(EngineSnapshot::new(&cfg, sector_map.stats())));
    let (cmd_tx, cmd_rx) = mpsc::channel();
    let snap_worker = snapshot.clone();
    let mut engine = RescueEngine::new(mmc, cfg, sector_map, snap_worker, cmd_rx)
        .context("Could not initialize rescue engine")?;
    let worker = thread::spawn(move || engine.run());
    if no_tui {
        cli_output::run_plain_progress(snapshot);
    } else {
        tui::run_tui(snapshot, cmd_tx).context("TUI error")?;
    }
    let _ = worker.join();
    Ok(())
}

pub fn cmd_probe(
    drive: String,
    sectors: Option<u64>,
    no_scan: bool,
    list_files: bool,
    check_dir: Option<PathBuf>,
) -> Result<()> {
    let dev = normalize_drive_path(&drive)?;
    let transport = NativeScsiTransport::open(&dev).map_err(format_open_error)?;
    let mut mmc = MmcDrive::new(transport);
    let info = probe_disc(&mut mmc, sectors).map_err(format_open_error)?;
    cli_output::print_disc_info(&info);
    if let Some(mid) = probe_media_id(&mut mmc, info.profile.family()) {
        cli_output::print_media_id(&mid);
    }
    if !no_scan {
        let ses = mmc.read_last_session_start().unwrap_or(0) as u64;
        let mut reader = DriveSectorReader { drive: &mut mmc };
        let scan = scan_content(&mut reader, ses, &info.tracks, 256);
        let fp = compute_disc_fingerprint(&info, &mut reader, ses);
        cli_output::print_content_scan(&scan, &fp);
        if let Some(dir) = check_dir {
            let idx = crate::batch::index_existing_maps(&dir);
            if let Some((img, mp)) = idx.get(&fp) {
                let ss = crate::gui::guess_sector_size_pub(img);
                if let Ok(m) = SectorMap::load(mp, ss) {
                    let st = m.stats();
                    println!(
                        "\nWARNING: ALREADY DUMPED in {}: {} ({:.2}% recovered, {} bad)",
                        dir.display(),
                        img.display(),
                        st.recovered_pct(),
                        st.bad
                    );
                }
            }
        }
        if list_files {
            cli_output::print_file_list(&scan);
        }
    }
    Ok(())
}

pub struct DumpArgs {
    pub drive: String,
    pub output: PathBuf,
    pub map: Option<PathBuf>,
    pub mode: RequestedMode,
    pub chunk: u32,
    pub skip: u64,
    pub max_skip: u64,
    pub retries: u32,
    pub infinite: bool,
    pub stop_after_stale: Option<u32>,
    pub no_speed_sweep: bool,
    pub outer_first: bool,
    pub cooldown_secs: u64,
    pub fast: bool,
    pub only_photo_video: bool,
    pub eject_on_skip: bool,
    pub eject_when_done: bool,
    pub mount_after: bool,
    pub reseek_distance: u64,
    pub c2_votes: usize,
    pub speed: Option<u16>,
    pub sectors: Option<u64>,
    pub salvage_raw: bool,
    pub no_tune: bool,
    pub no_tui: bool,
    pub no_report: bool,
    pub no_hash: bool,
    pub cue: Option<PathBuf>,
}

pub fn cmd_dump(a: DumpArgs) -> Result<()> {
    let dev = normalize_drive_path(&a.drive)?;
    let transport = NativeScsiTransport::open(&dev).map_err(format_open_error)?;
    let mut mmc = MmcDrive::new(transport);
    let info = probe_disc(&mut mmc, a.sectors).map_err(format_open_error)?;
    let media_id = probe_media_id(&mut mmc, info.profile.family());
    let ses = mmc.read_last_session_start().unwrap_or(0) as u64;

    let (scan, fingerprint) = {
        let mut reader = DriveSectorReader { drive: &mut mmc };
        let s = scan_content(&mut reader, ses, &info.tracks, 256);
        let fp = compute_disc_fingerprint(&info, &mut reader, ses);
        (s, fp)
    };

    if a.only_photo_video
        && matches!(
            scan.verdict,
            ContentVerdict::SkipMusic | ContentVerdict::OtherData
        )
    {
        cli_output::print_content_scan(&scan, &fingerprint);
        println!("Skipping dump due to --only-photo-video.");
        if a.eject_on_skip {
            let _ = mmc.start_stop_unit(true);
        }
        return Ok(());
    }

    let resolved_mode: ReadMode = info.resolve_read_mode(a.mode, &a.output);
    let map_path = a.map.unwrap_or_else(|| default_map_path(&a.output));
    let sector_size = resolved_mode.image_sector_size() as u64;
    if let Some(free_b) = crate::platform::free_disk_bytes(&a.output) {
        let est_b = info.total_sectors * sector_size;
        if free_b < est_b.saturating_add(200 * 1024 * 1024) {
            eprintln!(
                "WARNING: Low disk space ({:.2} GiB free, disc ~ {:.2} GiB)!",
                free_b as f64 / (1024.0 * 1024.0 * 1024.0),
                est_b as f64 / (1024.0 * 1024.0 * 1024.0)
            );
        }
    }
    let sector_map = if map_path.exists() {
        let loaded = SectorMap::load(&map_path, sector_size)
            .with_context(|| format!("Could not load mapfile {}", map_path.display()))?;
        println!(
            "Resuming from {} ({:.2}% already recovered, {} bad)",
            map_path.display(),
            loaded.stats().recovered_pct(),
            loaded.stats().bad
        );
        loaded
    } else {
        SectorMap::new(info.total_sectors, sector_size)
    };

    if resolved_mode.is_raw_cd() {
        let cue_path = a.cue.unwrap_or_else(|| a.output.with_extension("cue"));
        let bin_name = a
            .output
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("disc.bin");
        if let Err(e) = fs::write(&cue_path, generate_cue_sheet(bin_name, &info)) {
            eprintln!("Warning: could not write .cue ({}): {e}", cue_path.display());
        }
    }

    let cfg = EngineConfig {
        drive_path: dev.clone(),
        drive_model: info.inquiry.display_name(),
        disc_profile_name: info.profile.name().to_string(),
        disc_family: info.profile.family(),
        mode: resolved_mode,
        image_path: a.output.clone(),
        map_path: map_path.clone(),
        fingerprint: fingerprint.clone(),
        session_start_lba: ses,
        chunk_sectors: a.chunk.max(1),
        skip_sectors: a.skip.max(1),
        max_skip_sectors: a.max_skip.max(a.skip.max(1)),
        retries: a.retries,
        infinite: a.infinite,
        reseek_distance: a.reseek_distance,
        c2_votes: a.c2_votes.max(1),
        salvage_raw: a.salvage_raw,
        initial_speed_mult: a.speed,
        capacity_is_estimated: info.capacity_is_estimated,
        tune_error_recovery: !a.no_tune,
        fast_only: a.fast,
        stop_after_stale: a.stop_after_stale,
        per_sector_speed_sweep: !a.no_speed_sweep,
        target_ranges: None,
        outer_first: a.outer_first,
        thermal_cooldown_secs: a.cooldown_secs,
    };

    run_engine_ui(mmc, cfg, sector_map, a.no_tui)?;
    crate::platform::play_retro_beep(true);

    if !a.no_report {
        if let Ok(final_map) = SectorMap::load(&map_path, sector_size) {
            let dmg = analyze_damage(&a.output, &final_map, ses, sector_size).ok();
            if let Some(ref d) = dmg {
                print_damage_summary(d);
            }
            let sha = if a.no_hash {
                None
            } else {
                println!("Computing SHA-256...");
                compute_sha256(&a.output).ok()
            };
            let summary = format!("{} ({})", info.inquiry.display_name(), info.profile);
            let rp = default_report_path(&a.output);
            let _ = write_report_file(
                &rp,
                &a.output,
                &final_map,
                &summary,
                &fingerprint,
                dmg.as_ref(),
                sha.as_deref(),
            );
            let hp = default_html_path(&a.output);
            let _ = write_html_report(
                &hp,
                &a.output,
                &final_map,
                &summary,
                media_id.as_ref(),
                &fingerprint,
                dmg.as_ref(),
                sha.as_deref(),
            );
            println!("Reports saved: {} + {}", rp.display(), hp.display());
            let adv = crate::advisor::build_advice(
                final_map.stats(),
                dmg.as_ref(),
                a.fast,
                0,
                &a.drive,
                &a.output,
            );
            crate::advisor::print_cli_advice(&adv);
        }
    }

    if a.mount_after && resolved_mode == ReadMode::Data2048 {
        match mount_iso(&a.output) {
            Ok(Some(d)) => {
                let target = crate::platform::format_mount_open_target(&d);
                println!("ISO mounted at {d} - opening {}.", crate::platform::file_manager_name());
                open_in_explorer(&target);
            }
            Ok(None) => println!("ISO mounted (no mount point returned)."),
            Err(e) => eprintln!("Could not mount ISO: {e}"),
        }
    }
    if a.eject_when_done {
        if let Ok(t) = NativeScsiTransport::open(&dev) {
            let mut m = MmcDrive::new(t);
            let _ = m.start_stop_unit(true);
        }
    }
    Ok(())
}

pub fn cmd_report(
    image: PathBuf,
    map: Option<PathBuf>,
    sector_size: u64,
    session_lba: u64,
    sha256: bool,
    html: bool,
) -> Result<()> {
    let map_path = map.unwrap_or_else(|| default_map_path(&image));
    let smap = SectorMap::load(&map_path, sector_size)
        .with_context(|| format!("Could not read mapfile {}", map_path.display()))?;
    let dmg = analyze_damage(&image, &smap, session_lba, sector_size)?;
    print_damage_summary(&dmg);
    let hash = if sha256 {
        println!("Computing SHA-256...");
        Some(compute_sha256(&image)?)
    } else {
        None
    };
    let rp = default_report_path(&image);
    write_report_file(
        &rp,
        &image,
        &smap,
        &smap.meta.drive_model,
        &smap.meta.fingerprint,
        Some(&dmg),
        hash.as_deref(),
    )?;
    println!("Report saved: {}", rp.display());
    if html {
        let hp = default_html_path(&image);
        write_html_report(
            &hp,
            &image,
            &smap,
            &smap.meta.drive_model,
            None,
            &smap.meta.fingerprint,
            Some(&dmg),
            hash.as_deref(),
        )?;
        println!("HTML report saved: {}", hp.display());
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_rescue(
    drive: String,
    image: PathBuf,
    map: Option<PathBuf>,
    retries: u32,
    stop_after_stale: Option<u32>,
    infinite: bool,
    no_speed_sweep: bool,
    cooldown_secs: u64,
    mount_after: bool,
    no_tui: bool,
    sha256: bool,
) -> Result<()> {
    let map_path = map.unwrap_or_else(|| default_map_path(&image));
    let sector_size = if image
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("bin"))
    {
        2352u64
    } else {
        2048u64
    };
    let smap = SectorMap::load(&map_path, sector_size)
        .with_context(|| format!("Could not read mapfile {}", map_path.display()))?;
    let dmg = analyze_damage(&image, &smap, 0, sector_size)?;
    let action = run_file_picker(&image, &dmg)?;
    let PickerAction::Rescue(target_ranges, names) = action else {
        println!("Cancelled - no sectors touched.");
        return Ok(());
    };

    println!("Surgical rescue of {} selected files...", names.len());
    let _ = unmount_iso(&image);

    let dev = normalize_drive_path(&drive)?;
    let transport = NativeScsiTransport::open(&dev).map_err(format_open_error)?;
    let mut mmc = MmcDrive::new(transport);
    let info = probe_disc(&mut mmc, None).map_err(format_open_error)?;
    let ses = mmc.read_last_session_start().unwrap_or(0) as u64;
    let resolved_mode = if sector_size == 2352 {
        if info.capabilities.c2_pointers_supported {
            ReadMode::RawCd2352C2
        } else {
            ReadMode::RawCd2352
        }
    } else {
        ReadMode::Data2048
    };

    let cfg = EngineConfig {
        drive_path: dev,
        drive_model: info.inquiry.display_name(),
        disc_profile_name: info.profile.name().to_string(),
        disc_family: info.profile.family(),
        mode: resolved_mode,
        image_path: image.clone(),
        map_path: map_path.clone(),
        fingerprint: smap.meta.fingerprint.clone(),
        session_start_lba: ses,
        chunk_sectors: 4,
        skip_sectors: 16,
        max_skip_sectors: 256,
        retries,
        infinite,
        reseek_distance: 20_000,
        c2_votes: 5,
        salvage_raw: false,
        initial_speed_mult: Some(4),
        capacity_is_estimated: info.capacity_is_estimated,
        tune_error_recovery: true,
        fast_only: false,
        stop_after_stale,
        per_sector_speed_sweep: !no_speed_sweep,
        target_ranges: Some(target_ranges),
        outer_first: false,
        thermal_cooldown_secs: cooldown_secs,
    };
    run_engine_ui(mmc, cfg, smap, no_tui)?;

    if let Ok(final_map) = SectorMap::load(&map_path, sector_size) {
        let updated = analyze_damage(&image, &final_map, ses, sector_size).ok();
        if let Some(ref d) = updated {
            print_damage_summary(d);
        }
        let hash = if sha256 {
            compute_sha256(&image).ok()
        } else {
            None
        };
        let summary = format!("{} ({})", info.inquiry.display_name(), info.profile);
        let _ = write_report_file(
            &default_report_path(&image),
            &image,
            &final_map,
            &summary,
            &final_map.meta.fingerprint,
            updated.as_ref(),
            hash.as_deref(),
        );
        let _ = write_html_report(
            &default_html_path(&image),
            &image,
            &final_map,
            &summary,
            None,
            &final_map.meta.fingerprint,
            updated.as_ref(),
            hash.as_deref(),
        );
        let adv = crate::advisor::build_advice(
            final_map.stats(),
            updated.as_ref(),
            false,
            0,
            &drive,
            &image,
        );
        crate::advisor::print_cli_advice(&adv);
    }
    if mount_after && sector_size == 2048 {
        if let Ok(Some(d)) = mount_iso(&image) {
            println!("ISO re-mounted at {d}.");
            open_in_explorer(&crate::platform::format_mount_open_target(&d));
        }
    }
    Ok(())
}

pub fn cmd_carve(image: PathBuf, out_dir: PathBuf, map: Option<PathBuf>, sector_size: u64) -> Result<()> {
    let mp = map.unwrap_or_else(|| default_map_path(&image));
    let smap = SectorMap::load(&mp, sector_size).ok();
    println!("Carving photos/videos from {} -> {}", image.display(), out_dir.display());
    let sum = carve_image(
        &image,
        smap.as_ref(),
        &out_dir,
        &CarveOptions {
            sector_size,
            only_photo_video: true,
        },
        |cur, tot| {
            if tot > 0 && cur % 4096 == 0 {
                println!("  Scanning {cur}/{tot} ({:.1}%)", (cur as f64 / tot as f64) * 100.0);
            }
        },
    )?;
    let note = sum
        .disc_date_note
        .as_deref()
        .map(|n| format!(", disc date: {n}"))
        .unwrap_or_default();
    println!(
        "Done! Found {} files ({} intact, {} partial, {} auto-dated{note}) in {}",
        sum.files.len(),
        sum.intact_count,
        sum.partial_count,
        sum.dates_applied,
        out_dir.display()
    );
    for f in sum.files.iter().take(20) {
        let dt = match (f.detected_date, f.date_source.as_deref()) {
            (Some(d), Some(src)) => format!(" [{} • {src}]", d.to_date_str()),
            (Some(d), None) => format!(" [{}]", d.to_date_str()),
            _ => String::new(),
        };
        println!(
            "  [{}] LBA {:>7}  {:>9} B{dt}  {}",
            f.kind,
            f.start_lba,
            f.size_bytes,
            f.path.display()
        );
    }
    Ok(())
}

pub fn cmd_extract(
    image: PathBuf,
    out_dir: PathBuf,
    map: Option<PathBuf>,
    sector_size: u64,
    session_lba: u64,
    all_files: bool,
    only_intact: bool,
) -> Result<()> {
    let mp = map.unwrap_or_else(|| default_map_path(&image));
    let smap = SectorMap::load(&mp, sector_size)
        .with_context(|| format!("Could not read mapfile {}", mp.display()))?;
    let dmg = analyze_damage(&image, &smap, session_lba, sector_size)?;
    let sum = extract_files(
        &image,
        &dmg,
        &out_dir,
        &ExtractOptions {
            only_photo_video: !all_files,
            include_damaged: !only_intact,
            sector_size,
        },
    )?;
    println!(
        "Extracted {} intact, {} partial ({} skipped, {:.1} MiB) -> {}",
        sum.intact_count,
        sum.partial_count,
        sum.skipped_count,
        sum.bytes_written as f64 / (1024.0 * 1024.0),
        out_dir.display()
    );
    Ok(())
}

pub fn cmd_merge(images: Vec<PathBuf>, output: PathBuf, sector_size: u64) -> Result<()> {
    let inputs: Vec<(PathBuf, PathBuf)> = images
        .into_iter()
        .map(|img| {
            let mp = default_map_path(&img);
            (img, mp)
        })
        .collect();
    let out_map = default_map_path(&output);
    let sum = merge_images(&inputs, &output, &out_map, sector_size)?;
    println!(
        "Merge complete! {} -> {} good (+{} extra sectors, {} remaining)",
        sum.before_first_good, sum.merged_good, sum.gained_sectors, sum.remaining_bad
    );
    Ok(())
}

pub fn cmd_to_mp4(
    input: PathBuf,
    output_dir: PathBuf,
    preset: crate::dvd_convert::VideoPreset,
    crf: u8,
    include_menus: bool,
    date_override: Option<String>,
) -> Result<()> {
    use crate::dvd_convert::{check_ffmpeg, convert_title_set, discover_titles};
    use crate::timestamp::FileTimestamp;
    let ver = check_ffmpeg()?;
    println!("Using {ver}");
    let override_ts = match date_override {
        Some(raw) => Some(FileTimestamp::parse_user_date(&raw)?),
        None => None,
    };
    let (label, titles) = discover_titles(&input, include_menus)?;
    if titles.is_empty() {
        println!("No DVD-Video/VOB/VCD titles found in {}.", input.display());
        return Ok(());
    }
    std::fs::create_dir_all(&output_dir)?;
    let iso_opt = (!input.is_dir()).then_some(input.as_path());
    println!("Found {} titles on '{label}' - preset: {}", titles.len(), preset.label());

    for (i, t) in titles.iter().enumerate() {
        let out_file = output_dir.join(format!("{label}_{}.{}", t.id, preset.ext()));
        let mb = t.total_bytes as f64 / (1024.0 * 1024.0);
        let dt_lbl = match (override_ts, t.timestamp, t.date_source.as_deref()) {
            (Some(d), _, _) => format!("{} (manual)", d.to_date_str()),
            (None, Some(d), Some(src)) => format!("{} ({src})", d.to_date_str()),
            (None, Some(d), None) => d.to_date_str(),
            (None, None, _) => "none found".into(),
        };
        println!(
            "\n[{}/{}] {} ({mb:.1} MiB, {} parts, date: {dt_lbl}) -> {}",
            i + 1,
            titles.len(),
            t.display_name,
            t.part_count,
            out_file.display()
        );
        let mut last_pct = 0u64;
        convert_title_set(iso_opt, t, &out_file, preset, crf, override_ts, |fed, tot| {
            let pct = ((fed as f64 / tot.max(1) as f64) * 100.0) as u64;
            if pct >= last_pct + 10 || pct == 100 {
                last_pct = pct;
                println!("  {pct}%...");
            }
        })?;
        let out_mb = std::fs::metadata(&out_file).map(|m| m.len()).unwrap_or(0) as f64 / (1024.0 * 1024.0);
        println!("  Saved ({out_mb:.1} MiB): {}", out_file.display());
    }
    crate::platform::play_retro_beep(true);
    println!("\nDone! All cloud-ready videos are saved in {}", output_dir.display());
    Ok(())
}

pub fn cmd_set_date(
    path: PathBuf,
    date: Option<String>,
    from_disc: Option<String>,
    overwrite_exif: bool,
) -> Result<()> {
    let manual_ts = match date {
        Some(raw) if !raw.trim().is_empty() => {
            Some(crate::timestamp::FileTimestamp::parse_user_date(&raw)?)
        }
        _ => None,
    };
    if let Some(ts) = manual_ts {
        println!(
            "Stamping {} with {} (manual, UTC: {})...",
            path.display(),
            ts.to_date_str(),
            ts.to_iso8601_utc()
        );
    } else if let Some(ref src) = from_disc {
        println!("Auto-detecting dates for {} (disc/ISO source: {src})...", path.display());
    } else {
        println!("Auto-detecting dates for {}...", path.display());
    }
    let sum = crate::date_detect::auto_stamp_path_dates(
        &path,
        manual_ts,
        from_disc.as_deref(),
        overwrite_exif,
    )?;
    println!(
        "Done! {} files stamped ({} videos creation_time, {} JPEGs EXIF), {} unresolved.",
        sum.stamped_files, sum.videos_stamped, sum.jpegs_exif_added, sum.unresolved_files
    );
    if !sum.sources_used.is_empty() {
        println!("  Sources: {}", sum.sources_used.join(", "));
    }
    if sum.unresolved_files > 0 {
        println!(
            "  Tip: {} file(s) had no embedded date — retry with --from-disc E: (or disc.iso) or --date YYYY-MM-DD.",
            sum.unresolved_files
        );
    }
    for err in &sum.errors {
        eprintln!("  ! {err}");
    }
    crate::platform::play_retro_beep(sum.errors.is_empty());
    Ok(())
}
