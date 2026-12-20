mod disc_viz;
mod tabs_extra;
mod theme;

use std::fs;
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use anyhow::Result;
use eframe::egui;

use crate::disc::{generate_cue_sheet, probe_disc, DiscInfo, ReadMode, RequestedMode};
use crate::engine::{EngineCommand, EngineConfig, EngineSnapshot, LogLevel, RescueEngine};
use crate::fs_probe::{compute_disc_fingerprint, scan_content, ContentScan, ContentVerdict, DriveSectorReader};
use crate::gui::disc_viz::draw_disc_visualizer;
use crate::gui::tabs_extra::{
    render_batch_tab, render_carve_merge_tab, render_files_tab, ExtraTabsState,
};
use crate::gui::theme::{apply_theme, draw_led, retro_frame, retro_progress_bar, RetroTheme};
use crate::mapfile::SectorMap;
use crate::scsi::media_id::{probe_media_id, ArchivalRisk, MediaIdentity};
use crate::scsi::mmc::MmcDrive;
use crate::scsi::spti::{enumerate_optical_drives, SptiTransport};
use crate::scsi::normalize_drive_path;
use crate::tui::format_duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    ProbeDump,
    Monitor,
    FilesRescue,
    CarveMerge,
    Batch,
}

#[derive(Clone)]
struct ProbeResult {
    info: DiscInfo,
    scan: ContentScan,
    fingerprint: String,
    media_id: Option<MediaIdentity>,
    session_start: u64,
}

struct DiscReaperApp {
    theme: RetroTheme,
    tab: ActiveTab,
    drives: Vec<String>,
    selected_drive: String,
    probe: Option<ProbeResult>,
    probe_status: String,

    // Dump options
    output_path: String,
    mode_idx: usize, // 0=Auto, 1=Data, 2=Raw, 3=RawC2
    fast_only: bool,
    outer_first: bool,
    infinite: bool,
    speed_sweep: bool,
    salvage_raw: bool,
    retries: u32,
    stop_after_stale: u32,
    cooldown_secs: u64,

    // Live worker state
    snapshot: Option<Arc<Mutex<EngineSnapshot>>>,
    cmd_tx: Option<Sender<EngineCommand>>,
    matrix_mode: bool,

    // Extra tabs
    extra: ExtraTabsState,
}

impl DiscReaperApp {
    fn new() -> Self {
        let drives = enumerate_optical_drives();
        let selected_drive = drives.first().cloned().unwrap_or_else(|| "E:".into());
        Self {
            theme: RetroTheme::CrtPhosphor,
            tab: ActiveTab::ProbeDump,
            drives,
            selected_drive,
            probe: None,
            probe_status: "Klar. Tryk [PROBE SKIVE] for rå SCSI-analyse.".into(),
            output_path: String::new(),
            mode_idx: 0,
            fast_only: true,
            outer_first: false,
            infinite: false,
            speed_sweep: true,
            salvage_raw: false,
            retries: 10,
            stop_after_stale: 3,
            cooldown_secs: 15,
            snapshot: None,
            cmd_tx: None,
            matrix_mode: false,
            extra: ExtraTabsState::new(),
        }
    }

    fn run_probe(&mut self) {
        let Ok(dev) = normalize_drive_path(&self.selected_drive) else {
            self.probe_status = "Ugyldigt drevbogstav.".into();
            return;
        };
        let transport = match SptiTransport::open(&dev) {
            Ok(t) => t,
            Err(e) => {
                self.probe_status = format!("Fejl: {e}");
                return;
            }
        };
        let mut mmc = MmcDrive::new(transport);
        match probe_disc(&mut mmc, None) {
            Ok(info) => {
                let ses = mmc.read_last_session_start().unwrap_or(0) as u64;
                let media_id = probe_media_id(&mut mmc, info.profile.family());
                let (scan, fp) = {
                    let mut reader = DriveSectorReader { drive: &mut mmc };
                    let s = scan_content(&mut reader, ses, &info.tracks, 256);
                    let f = compute_disc_fingerprint(&info, &mut reader, ses);
                    (s, f)
                };
                if self.output_path.is_empty() {
                    let safe: String = scan
                        .volume_label
                        .chars()
                        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                        .collect();
                    let label = if safe.trim_matches('_').is_empty() {
                        "disc".into()
                    } else {
                        safe.trim_matches('_').to_string()
                    };
                    let ext = if info.has_audio_track() { "bin" } else { "iso" };
                    self.output_path = format!("{label}_{}.{ext}", &fp[..fp.len().min(8)]);
                }
                self.probe_status = format!("Probe OK — {}", scan.verdict.label());
                self.probe = Some(ProbeResult {
                    info,
                    scan,
                    fingerprint: fp,
                    media_id,
                    session_start: ses,
                });
            }
            Err(e) => self.probe_status = format!("Probe fejlede: {e}"),
        }
    }

    fn start_dump(&mut self, override_target: Option<(PathBuf, PathBuf, Vec<(u64, u64)>)>) {
        if self.snapshot.as_ref().is_some_and(|s| !s.lock().unwrap().finished) {
            self.probe_status = "En dump kører allerede!".into();
            return;
        }
        let Ok(dev) = normalize_drive_path(&self.selected_drive) else {
            return;
        };
        let transport = match SptiTransport::open(&dev) {
            Ok(t) => t,
            Err(e) => {
                self.probe_status = format!("Åbn-fejl: {e}");
                return;
            }
        };
        let mut mmc = MmcDrive::new(transport);
        let Ok(info) = probe_disc(&mut mmc, None) else {
            self.probe_status = "Kunne ikke probe skive før dump.".into();
            return;
        };
        let ses = mmc.read_last_session_start().unwrap_or(0) as u64;
        let fp = {
            let mut reader = DriveSectorReader { drive: &mut mmc };
            compute_disc_fingerprint(&info, &mut reader, ses)
        };

        let (img_path, map_path, target_ranges, fast_flag) =
            if let Some((ip, mp, tr)) = override_target {
                (ip, mp, Some(tr), false)
            } else {
                let ip = PathBuf::from(&self.output_path);
                let mp = PathBuf::from(format!("{}.map", ip.display()));
                (ip, mp, None, self.fast_only)
            };

        let req_mode = match self.mode_idx {
            1 => RequestedMode::Data2048,
            2 => RequestedMode::RawCd2352,
            3 => RequestedMode::RawCd2352C2,
            _ => RequestedMode::Auto,
        };
        let resolved_mode = info.resolve_read_mode(req_mode, &img_path);
        let ss = resolved_mode.image_sector_size() as u64;
        let smap = if map_path.exists() {
            SectorMap::load(&map_path, ss).unwrap_or_else(|_| SectorMap::new(info.total_sectors, ss))
        } else {
            SectorMap::new(info.total_sectors, ss)
        };
        if resolved_mode == ReadMode::RawCd2352 || resolved_mode == ReadMode::RawCd2352C2 {
            let cue_p = img_path.with_extension("cue");
            let bin_name = img_path.file_name().and_then(|n| n.to_str()).unwrap_or("disc.bin");
            let _ = fs::write(cue_p, generate_cue_sheet(bin_name, &info));
        }

        let cfg = EngineConfig {
            drive_path: dev,
            drive_model: info.inquiry.display_name(),
            disc_profile_name: info.profile.name().to_string(),
            disc_family: info.profile.family(),
            mode: resolved_mode,
            image_path: img_path,
            map_path,
            fingerprint: fp,
            session_start_lba: ses,
            chunk_sectors: if target_ranges.is_some() { 4 } else { 16 },
            skip_sectors: 64,
            max_skip_sectors: 4096,
            retries: self.retries,
            infinite: self.infinite,
            reseek_distance: 20_000,
            c2_votes: 5,
            salvage_raw: self.salvage_raw,
            initial_speed_mult: None,
            capacity_is_estimated: info.capacity_is_estimated,
            tune_error_recovery: true,
            fast_only: fast_flag,
            stop_after_stale: (self.stop_after_stale > 0).then_some(self.stop_after_stale),
            per_sector_speed_sweep: self.speed_sweep,
            target_ranges,
            outer_first: self.outer_first,
            thermal_cooldown_secs: self.cooldown_secs,
        };

        let snap = Arc::new(Mutex::new(EngineSnapshot::new(&cfg, smap.stats())));
        let (tx, rx) = mpsc::channel();
        let snap_w = snap.clone();
        if let Ok(mut engine) = RescueEngine::new(mmc, cfg, smap, snap_w, rx) {
            thread::spawn(move || engine.run());
            self.snapshot = Some(snap);
            self.cmd_tx = Some(tx);
            self.tab = ActiveTab::Monitor;
        }
    }

    fn eject_selected(&mut self) {
        if let Ok(dev) = normalize_drive_path(&self.selected_drive) {
            if let Ok(t) = SptiTransport::open(&dev) {
                let mut m = MmcDrive::new(t);
                let _ = m.start_stop_unit(true);
                self.probe_status = "Skuffe skubbet ud.".into();
            }
        }
    }
}

impl eframe::App for DiscReaperApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        apply_theme(ctx, self.theme);
        let p = self.theme.palette();

        // Keep repainting smoothly while an engine job is running
        let running = self
            .snapshot
            .as_ref()
            .is_some_and(|s| !s.lock().unwrap().finished);
        if running {
            ctx.request_repaint_after(Duration::from_millis(80));
        }

        // Top hardware control bar
        egui::TopBottomPanel::top("top_bar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.colored_label(
                    p.accent,
                    egui::RichText::new("■ DISCREAPER v0.3 // RAW SCSI LAB").strong().size(15.0),
                );
                ui.separator();
                ui.label("DREV:");
                egui::ComboBox::from_id_salt("drv_sel")
                    .selected_text(&self.selected_drive)
                    .width(64.0)
                    .show_ui(ui, |ui| {
                        for d in &self.drives {
                            ui.selectable_value(&mut self.selected_drive, d.clone(), d);
                        }
                    });
                if ui.button("↻").clicked() {
                    self.drives = enumerate_optical_drives();
                    if let Some(d) = self.drives.first() {
                        self.selected_drive = d.clone();
                    }
                }
                if ui.button("PROBE").clicked() {
                    self.run_probe();
                }
                if ui.button("EJECT").clicked() {
                    self.eject_selected();
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    for th in [
                        RetroTheme::Win98Classic,
                        RetroTheme::AmberTerminal,
                        RetroTheme::CrtPhosphor,
                    ] {
                        let sel = self.theme == th;
                        if ui.selectable_label(sel, th.label()).clicked() {
                            self.theme = th;
                        }
                    }
                });
            });
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.tab, ActiveTab::ProbeDump, "1. PROBE & DUMP");
                ui.selectable_value(&mut self.tab, ActiveTab::Monitor, "2. LIVE MONITOR");
                ui.selectable_value(&mut self.tab, ActiveTab::FilesRescue, "3. FILER & RESCUE");
                ui.selectable_value(&mut self.tab, ActiveTab::CarveMerge, "4. CARVE & MERGE");
                ui.selectable_value(&mut self.tab, ActiveTab::Batch, "5. STAK / BATCH");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    draw_led(ui, "ACTIVITY", p.accent, running);
                });
            });
        });

        egui::CentralPanel::default().show(ctx, |ui| match self.tab {
            ActiveTab::ProbeDump => self.render_probe_dump_tab(ui, p),
            ActiveTab::Monitor => self.render_monitor_tab(ui, p, ctx.input(|i| i.time)),
            ActiveTab::FilesRescue => {
                if let Some(target) = render_files_tab(ui, &mut self.extra, p) {
                    self.start_dump(Some(target));
                }
            }
            ActiveTab::CarveMerge => render_carve_merge_tab(ui, &mut self.extra, p),
            ActiveTab::Batch => render_batch_tab(ui, &mut self.extra, &self.selected_drive, p),
        });
    }
}

impl DiscReaperApp {
    fn render_probe_dump_tab(&mut self, ui: &mut egui::Ui, p: crate::gui::theme::Palette) {
        retro_frame(p).show(ui, |ui| {
            ui.horizontal(|ui| {
                if ui
                    .button(egui::RichText::new("🔍 PROBE SKIVE").color(p.accent).strong())
                    .clicked()
                {
                    self.run_probe();
                }
                ui.colored_label(p.muted, &self.probe_status);
            });
            if let Some(pr) = &self.probe {
                ui.separator();
                ui.columns(2, |cols| {
                    cols[0].label(format!("Drev:       {}", pr.info.inquiry.display_name()));
                    cols[0].label(format!("Profil:     {}", pr.info.profile));
                    cols[0].label(format!(
                        "C2-fejl:    {}",
                        if pr.info.capabilities.c2_pointers_supported { "JA ✓" } else { "Nej" }
                    ));
                    cols[0].label(format!(
                        "Sektorer:   {} ({})",
                        pr.info.total_sectors, pr.info.capacity_source
                    ));
                    cols[0].label(format!("Fingerprint: {}", pr.fingerprint));
                    if let Some(m) = &pr.media_id {
                        let rc = match m.risk {
                            ArchivalRisk::HighQuality => p.good,
                            ArchivalRisk::HighRotRisk => p.err,
                            _ => p.warn,
                        };
                        cols[0].colored_label(
                            rc,
                            format!("Media ID:   {} — {} ({})", m.code, m.manufacturer, m.risk.label()),
                        );
                    }

                    cols[1].label(format!("Filsystem:  {}", pr.scan.filesystem));
                    cols[1].label(format!("Disknavn:   {}", pr.scan.volume_label));
                    cols[1].label(format!(
                        "Indhold:    {} foto | {} video | {} kryp | {} ark | {} mus | {} andet",
                        pr.scan.photo_count,
                        pr.scan.video_count,
                        pr.scan.encrypted_count,
                        pr.scan.archive_count,
                        pr.scan.audio_count,
                        pr.scan.other_count
                    ));
                    if !pr.scan.top_extensions.is_empty() {
                        let exts: Vec<String> = pr
                            .scan
                            .top_extensions
                            .iter()
                            .take(6)
                            .map(|(e, c)| format!("{e}({c})"))
                            .collect();
                        cols[1].label(format!("Filtyper:   {}", exts.join(" ")));
                    }
                    let vc = match pr.scan.verdict {
                        ContentVerdict::DumpMedia => p.good,
                        ContentVerdict::EncryptedOrArchive => p.accent,
                        ContentVerdict::SkipMusic => p.warn,
                        _ => p.muted,
                    };
                    cols[1].colored_label(
                        vc,
                        egui::RichText::new(format!("DOM: {}", pr.scan.verdict.label())).strong(),
                    );
                    for hit in pr.scan.crypto_hits.iter().take(2) {
                        cols[1].colored_label(p.warn, format!("! {hit}"));
                    }
                    cols[1].label(format!("Session LBA: {}", pr.session_start));
                });
            }
        });

        ui.add_space(8.0);
        retro_frame(p).show(ui, |ui| {
            ui.heading("DUMP KONFIGURATION");
            ui.horizontal(|ui| {
                ui.label("Output:");
                ui.add(egui::TextEdit::singleline(&mut self.output_path).desired_width(420.0));
                if ui.button("Gem som...").clicked() {
                    if let Some(f) = rfd::FileDialog::new()
                        .add_filter("ISO / BIN", &["iso", "bin"])
                        .save_file()
                    {
                        self.output_path = f.to_string_lossy().to_string();
                    }
                }
            });
            ui.horizontal(|ui| {
                ui.label("Tilstand:");
                ui.radio_value(&mut self.mode_idx, 0, "Auto");
                ui.radio_value(&mut self.mode_idx, 1, "Data 2048B");
                ui.radio_value(&mut self.mode_idx, 2, "Raw 2352B");
                ui.radio_value(&mut self.mode_idx, 3, "Raw 2352B+C2");
            });
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.fast_only, "Hurtig dump (skip fejl)");
                ui.checkbox(&mut self.outer_first, "Yderkant først");
                ui.checkbox(&mut self.speed_sweep, "Per-sektor fart-sweep");
                ui.checkbox(&mut self.salvage_raw, "Raw salvage");
                ui.checkbox(&mut self.infinite, "∞ Hammer");
            });
            ui.horizontal(|ui| {
                ui.label("Hammer-runder:");
                ui.add(egui::DragValue::new(&mut self.retries).range(1..=200));
                ui.label("  Smart stop (tomme runder):");
                ui.add(egui::DragValue::new(&mut self.stop_after_stale).range(0..=50));
                ui.label("  Kølepause (sek):");
                ui.add(egui::DragValue::new(&mut self.cooldown_secs).range(0..=120));
            });
            ui.add_space(6.0);
            if ui
                .button(
                    egui::RichText::new("▶ START DIREKTE DUMP")
                        .color(p.accent)
                        .strong()
                        .size(15.0),
                )
                .clicked()
                && !self.output_path.is_empty()
            {
                self.start_dump(None);
            }
        });
    }

    fn render_monitor_tab(&mut self, ui: &mut egui::Ui, p: crate::gui::theme::Palette, now: f64) {
        let snap = self.snapshot.as_ref().map(|s| s.lock().unwrap().clone());

        retro_frame(p).show(ui, |ui| {
            if let Some(ref s) = snap {
                let pct = s.stats.recovered_pct();
                retro_progress_bar(
                    ui,
                    pct,
                    p,
                    &format!(
                        "{}  |  {:.3}%  |  LBA {}/{}  |  {:.2} MB/s  |  {}",
                        s.phase.name(),
                        pct,
                        s.current_lba,
                        s.stats.total,
                        s.instant_mb_s,
                        s.speed_label
                    ),
                );
                ui.horizontal(|ui| {
                    ui.colored_label(p.good, format!("+God: {}", s.stats.finished));
                    ui.colored_label(p.err, format!(" -Dårlig: {}", s.stats.bad));
                    ui.colored_label(p.muted, format!(" ?Uprøvet: {}", s.stats.untried));
                    ui.colored_label(p.trim, format!(" *Trim: {}", s.stats.non_trimmed));
                    ui.colored_label(p.scrape, format!(" /Scrape: {}", s.stats.non_scraped));
                    ui.label(format!(
                        " | Runde: {} | C2: {} | RST: {} | Tid: {}",
                        s.pass_count,
                        s.c2_error_sectors,
                        s.usb_resets,
                        format_duration(s.elapsed_secs)
                    ));
                });
            } else {
                ui.label("Ingen dump startet endnu.");
            }
        });

        ui.add_space(6.0);
        ui.columns(2, |cols| {
            retro_frame(p).show(&mut cols[0], |ui| {
                ui.horizontal(|ui| {
                    ui.strong("OPTISK SKIVEKORT");
                    ui.checkbox(&mut self.matrix_mode, "2D Matrix");
                });
                draw_disc_visualizer(ui, snap.as_ref(), p, self.matrix_mode, now);
            });

            retro_frame(p).show(&mut cols[1], |ui| {
                ui.strong("KONTROL-DECK");
                ui.horizontal_wrapped(|ui| {
                    if let Some(tx) = &self.cmd_tx {
                        if ui.button("Pause").clicked() { let _ = tx.send(EngineCommand::PauseToggle); }
                        if ui.button("Hastighed").clicked() { let _ = tx.send(EngineCommand::CycleSpeed); }
                        if ui.button("Retning").clicked() { let _ = tx.send(EngineCommand::FlipDirection); }
                        if ui.button("Næste fase").clicked() { let _ = tx.send(EngineCommand::NextPhase); }
                        if ui.button("Re-Seek").clicked() { let _ = tx.send(EngineCommand::ForceReseek); }
                        if ui.button("Kalibrer laser").clicked() { let _ = tx.send(EngineCommand::RecalibrateLaser); }
                        if ui.button("Eject").clicked() { let _ = tx.send(EngineCommand::EjectToggle); }
                        if ui.button(egui::RichText::new("Gem & Stop").color(p.err)).clicked() {
                            let _ = tx.send(EngineCommand::Quit);
                        }
                    }
                });
                if snap.as_ref().is_some_and(|s| s.finished) && !self.output_path.is_empty() {
                    if ui.button("→ Åbn i FILER & RESCUE").clicked() {
                        self.extra.load_image_for_rescue(PathBuf::from(&self.output_path));
                        self.tab = ActiveTab::FilesRescue;
                    }
                }
                ui.separator();
                ui.strong("SCSI SENSE KONSOL");
                egui::ScrollArea::vertical().stick_to_bottom(true).max_height(260.0).show(ui, |ui| {
                    if let Some(ref s) = snap {
                        for entry in &s.logs {
                            let col = match entry.level {
                                LogLevel::Info => p.muted,
                                LogLevel::Ok => p.good,
                                LogLevel::Warn => p.warn,
                                LogLevel::Error => p.err,
                            };
                            ui.colored_label(
                                col,
                                format!("[{}] {}", format_duration(entry.elapsed_secs), entry.message),
                            );
                        }
                    }
                });
            });
        });
    }
}

pub fn launch_gui() -> Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1120.0, 720.0])
            .with_min_inner_size([860.0, 560.0]),
        ..Default::default()
    };
    eframe::run_native(
        "DiscReaper // RAW SCSI Optical Recovery Lab",
        options,
        Box::new(|_cc| Ok(Box::new(DiscReaperApp::new()))),
    )
    .map_err(|e| anyhow::anyhow!("GUI-fejl: {e}"))
}
