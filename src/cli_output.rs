use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::disc::DiscInfo;
use crate::engine::EngineSnapshot;
use crate::fs_probe::ContentScan;
use crate::scsi::media_id::MediaIdentity;
use crate::scsi::mmc::MmcDrive;
use crate::scsi::{normalize_drive_path, NativeScsiTransport, ScsiError};
use crate::tui::format_duration;

/// Formats and prints the list of detected optical drives.
pub fn print_drive_list(drives: &[String]) {
    if drives.is_empty() {
        println!("No optical drives found.");
        return;
    }
    println!("Optical drives found ({}):", drives.len());
    for drv in drives {
        let dev = normalize_drive_path(drv).unwrap_or_else(|_| drv.clone());
        let detail = match NativeScsiTransport::open(&dev) {
            Ok(transport) => {
                let mut mmc = MmcDrive::new(transport);
                match mmc.inquiry() {
                    Ok(inq) => inq.display_name(),
                    Err(e) => format!("Could not query INQUIRY: {e}"),
                }
            }
            Err(ScsiError::AccessDenied { .. }) => {
                if cfg!(windows) {
                    "Run as Administrator to read SCSI INQUIRY".to_string()
                } else if cfg!(target_os = "linux") {
                    "Permission denied (add user to optical/cdrom group or run with sudo)".to_string()
                } else {
                    "Permission denied (unmount disc or run with sudo)".to_string()
                }
            }
            Err(e) => e.to_string(),
        };
        println!("  {drv:<4} ({dev})  ->  {detail}");
    }
}

/// Prints detailed disc information from `probe_disc`.
pub fn print_disc_info(info: &DiscInfo) {
    println!("=== DiscReaper Probe ===");
    println!("Drive:      {}", info.device_path);
    println!("Model:      {}", info.inquiry.display_name());
    println!("Profile:    {}", info.profile);
    println!("Family:     {}", info.profile.family().name());
    println!(
        "C2 errors:  {}",
        if info.capabilities.c2_pointers_supported {
            "Supported"
        } else {
            "Not supported"
        }
    );
    if let Some(max_kbps) = info.capabilities.max_read_speed_kbps {
        let mult = max_kbps as f64 / info.profile.family().speed_1x_kbps() as f64;
        println!("Max speed:  {max_kbps} KB/s (~{mult:.1}x)");
    }
    println!(
        "Sectors:    {} ({}{})",
        info.total_sectors,
        info.capacity_source,
        if info.capacity_is_estimated {
            ", estimated"
        } else {
            ""
        }
    );
    println!("Block size: {} bytes", info.block_size);
    let est_mb = (info.total_sectors * info.block_size as u64) as f64 / (1024.0 * 1024.0);
    println!("Est. size:  {est_mb:.1} MiB (at 2048 B/sector)");

    if !info.tracks.is_empty() {
        println!("\nTracks ({}):", info.tracks.len());
        for t in &info.tracks {
            let kind = if t.is_data { "DATA" } else { "AUDIO" };
            let len = t.end_lba.saturating_sub(t.start_lba);
            println!(
                "  #{:02}  {:<5}  LBA {:>7} .. {:>7}  ({len} sectors)",
                t.number, kind, t.start_lba, t.end_lba
            );
        }
    }

    if !info.warnings.is_empty() {
        println!("\nWarnings:");
        for w in &info.warnings {
            println!("  ! {w}");
        }
    }
}

/// Prints CD ATIP or DVD ADIP / MID manufacturer and disc-rot risk diagnosis.
pub fn print_media_id(mid: &MediaIdentity) {
    println!("\n=== Media ID / Durability Diagnosis ===");
    println!("Source:       {}", mid.source);
    println!("Code/MID:     {}", mid.code);
    println!("Manufacturer: {}", mid.manufacturer);
    println!("Type/Dye:     {}", mid.dye_or_type);
    println!("Risk:         {}", mid.risk.label());
}

/// Prints the quick raw filesystem scan result (ISO 9660/Joliet/UDF) and recommendation.
pub fn print_content_scan(scan: &ContentScan, fingerprint: &str) {
    println!("\n=== Quick Content Analysis (raw SCSI) ===");
    println!("Filesystem:  {}", scan.filesystem);
    println!("VolumeLabel: {}", if scan.volume_label.is_empty() { "(untitled)" } else { &scan.volume_label });
    if let Some(date) = &scan.creation_date {
        println!("Date:        {date}");
    }
    if let Some(pub_app) = &scan.publisher_or_app {
        println!("Publisher:   {pub_app}");
    }
    println!(
        "Contents:    {} photos | {} videos | {} encrypted | {} archives | {} audio | {} other",
        scan.photo_count,
        scan.video_count,
        scan.encrypted_count,
        scan.archive_count,
        scan.audio_count,
        scan.other_count
    );
    if !scan.top_extensions.is_empty() {
        let exts: Vec<String> = scan
            .top_extensions
            .iter()
            .map(|(ext, cnt)| format!("{ext}({cnt})"))
            .collect();
        println!("Top types:   {}", exts.join(", "));
    }
    if !scan.crypto_hits.is_empty() {
        println!("Crypto/Entropy hits:");
        for hit in &scan.crypto_hits {
            println!("  ! {hit}");
        }
    }
    if scan.scan_errors > 0 {
        println!("Scan errors: {} unreadable directory sectors", scan.scan_errors);
    }
    println!("Fingerprint: {fingerprint}");
    println!("VERDICT:     {} - {}", scan.verdict.label(), scan.verdict_reason);
}

/// Prints up to 100 discovered files directly from the raw ISO/UDF scan without mounting.
pub fn print_file_list(scan: &ContentScan) {
    if scan.files.is_empty() {
        println!("\n(No files read.)");
        return;
    }
    println!("\nFiles on disc ({}):", scan.files.len());
    for f in scan.files.iter().take(100) {
        let kb = f.size_bytes.div_ceil(1024);
        println!("  [{}] {:>9} KiB  {}", f.category.tag(), kb, f.path);
    }
    if scan.files.len() > 100 {
        println!("  ... and {} more files", scan.files.len() - 100);
    }
}

/// Prints scrolling single-line progress updates when `--no-tui` is used.
pub fn run_plain_progress(snapshot: Arc<Mutex<EngineSnapshot>>) {
    let mut last_log_count = 0usize;
    loop {
        thread::sleep(Duration::from_millis(500));
        let snap = snapshot.lock().unwrap().clone();
        while snap.logs.len() > last_log_count {
            if let Some(entry) = snap.logs.get(last_log_count) {
                println!(
                    "[{}] {}",
                    format_duration(entry.elapsed_secs),
                    entry.message
                );
            }
            last_log_count += 1;
        }
        let st = &snap.stats;
        println!(
            "[{}] {:.2}% | +{} -{} ?{} *{} /{} | {:.2} MB/s | LBA {} | {} | C2:{} CSS:{} RST:{}",
            snap.phase.name(),
            st.recovered_pct(),
            st.finished,
            st.bad,
            st.untried,
            st.non_trimmed,
            st.non_scraped,
            snap.instant_mb_s,
            snap.current_lba,
            snap.speed_label,
            snap.c2_error_sectors,
            snap.css_alerts,
            snap.usb_resets
        );
        if snap.finished {
            break;
        }
    }
}
