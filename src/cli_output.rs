use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::disc::DiscInfo;
use crate::engine::EngineSnapshot;
use crate::fs_probe::ContentScan;
use crate::scsi::media_id::MediaIdentity;
use crate::scsi::mmc::MmcDrive;
use crate::scsi::spti::SptiTransport;
use crate::scsi::{normalize_drive_path, ScsiError};
use crate::tui::format_duration;

/// Formats and prints the list of detected optical drives.
pub fn print_drive_list(drives: &[String]) {
    if drives.is_empty() {
        println!("Ingen optiske drev fundet.");
        return;
    }
    println!("Optiske drev fundet ({}):", drives.len());
    for drv in drives {
        let dev = normalize_drive_path(drv).unwrap_or_else(|_| drv.clone());
        let detail = match SptiTransport::open(&dev) {
            Ok(transport) => {
                let mut mmc = MmcDrive::new(transport);
                match mmc.inquiry() {
                    Ok(inq) => inq.display_name(),
                    Err(e) => format!("Kunne ikke hente INQUIRY: {e}"),
                }
            }
            Err(ScsiError::AccessDenied { .. }) => {
                "Kør som Administrator for at læse SCSI INQUIRY".to_string()
            }
            Err(e) => e.to_string(),
        };
        println!("  {drv:<4} ({dev})  ->  {detail}");
    }
}

/// Prints detailed disc information from `probe_disc`.
pub fn print_disc_info(info: &DiscInfo) {
    println!("=== DiscReaper Probe ===");
    println!("Drev:       {}", info.device_path);
    println!("Model:      {}", info.inquiry.display_name());
    println!("Profil:     {}", info.profile);
    println!("Familie:    {}", info.profile.family().name());
    println!(
        "C2-fejl:    {}",
        if info.capabilities.c2_pointers_supported {
            "Understøttet ✓"
        } else {
            "Ikke understøttet"
        }
    );
    if let Some(max_kbps) = info.capabilities.max_read_speed_kbps {
        let mult = max_kbps as f64 / info.profile.family().speed_1x_kbps() as f64;
        println!("Max fart:   {max_kbps} KB/s (~{mult:.1}x)");
    }
    println!(
        "Sektorer:   {} ({}{})",
        info.total_sectors,
        info.capacity_source,
        if info.capacity_is_estimated {
            ", estimeret"
        } else {
            ""
        }
    );
    println!("Block size: {} bytes", info.block_size);
    let est_mb = (info.total_sectors * info.block_size as u64) as f64 / (1024.0 * 1024.0);
    println!("Est. str.:  {est_mb:.1} MiB (ved 2048 B/sektor)");

    if !info.tracks.is_empty() {
        println!("\nSpor ({}):", info.tracks.len());
        for t in &info.tracks {
            let kind = if t.is_data { "DATA" } else { "AUDIO" };
            let len = t.end_lba.saturating_sub(t.start_lba);
            println!(
                "  #{:02}  {:<5}  LBA {:>7} .. {:>7}  ({len} sektorer)",
                t.number, kind, t.start_lba, t.end_lba
            );
        }
    }

    if !info.warnings.is_empty() {
        println!("\nAdvarsler:");
        for w in &info.warnings {
            println!("  ! {w}");
        }
    }
}

/// Prints CD ATIP or DVD ADIP / MID manufacturer and disc-rot risk diagnosis.
pub fn print_media_id(mid: &MediaIdentity) {
    println!("\n=== Media ID / Holdbarheds-diagnose ===");
    println!("Kilde:       {}", mid.source);
    println!("Kode/MID:    {}", mid.code);
    println!("Producent:   {}", mid.manufacturer);
    println!("Type/Dye:    {}", mid.dye_or_type);
    println!("Risiko:      {}", mid.risk.label());
}

/// Prints the quick raw filesystem scan result (ISO 9660/Joliet/UDF) and recommendation.
pub fn print_content_scan(scan: &ContentScan, fingerprint: &str) {
    println!("\n=== Hurtig indholds-analyse (rå SCSI) ===");
    println!("Filsystem:   {}", scan.filesystem);
    println!("Disknavn:    {}", if scan.volume_label.is_empty() { "(uden navn)" } else { &scan.volume_label });
    if let Some(date) = &scan.creation_date {
        println!("Dato:        {date}");
    }
    if let Some(pub_app) = &scan.publisher_or_app {
        println!("Udgiver/App: {pub_app}");
    }
    println!(
        "Indhold:     {} billeder | {} videoer | {} kryp | {} arkiver | {} musik | {} andet",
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
        println!("Top filtyper: {}", exts.join(", "));
    }
    if !scan.crypto_hits.is_empty() {
        println!("Krypto/Entropi-fund:");
        for hit in &scan.crypto_hits {
            println!("  ! {hit}");
        }
    }
    if scan.scan_errors > 0 {
        println!("Scan-fejl:   {} ulæselige mappe-sektorer", scan.scan_errors);
    }
    println!("Fingerprint: {fingerprint}");
    println!("ANBEFALING:  {} — {}", scan.verdict.label(), scan.verdict_reason);
}

/// Prints up to 100 discovered files directly from the raw ISO/UDF scan without mounting.
pub fn print_file_list(scan: &ContentScan) {
    if scan.files.is_empty() {
        println!("\n(Ingen filer aflæst.)");
        return;
    }
    println!("\nFiler på skiven ({}):", scan.files.len());
    for f in scan.files.iter().take(100) {
        let kb = f.size_bytes.div_ceil(1024);
        println!("  [{}] {:>9} KiB  {}", f.category.tag(), kb, f.path);
    }
    if scan.files.len() > 100 {
        println!("  ... og {} flere filer", scan.files.len() - 100);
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
