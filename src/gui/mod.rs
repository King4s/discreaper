mod disc_viz;
mod tab_probe;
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

use crate::batch::index_existing_maps;
use crate::config::AppConfig;
use crate::disc::{generate_cue_sheet, probe_disc, DiscInfo, ReadMode, RequestedMode};
use crate::engine::{EngineCommand, EngineConfig, EngineSnapshot, LogLevel, RescueEngine};
use crate::fs_probe::{compute_disc_fingerprint, scan_content, ContentScan, DriveSectorReader};
use crate::gui::disc_viz::draw_disc_visualizer;
use crate::gui::tab_probe::render_probe_dump_tab;
use crate::gui::tabs_extra::{
    guess_sector_size, render_batch_tab, render_carve_merge_tab, render_files_tab, ExtraTabsState,
};
use crate::gui::theme::{apply_theme, draw_led, retro_frame, retro_progress_bar, RetroTheme};
use crate::html_report::write_html_report;
use crate::mapfile::SectorMap;
use crate::report::{analyze_damage, compute_sha256, open_in_explorer, write_report_file};
use crate::scsi::media_id::{probe_media_id, MediaIdentity};
use crate::scsi::mmc::MmcDrive;
use crate::scsi::normalize_drive_path;
use crate::scsi::spti::{enumerate_optical_drives, SptiTransport};
use crate::sys_win::{is_elevated, play_retro_beep, relaunch_as_admin};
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
pub(super) struct ProbeResult {
    pub info: DiscInfo,
    pub scan: ContentScan,
    pub fingerprint: String,
    pub media_id: Option<MediaIdentity>,
    pub session_start: u64,
}

pub(super) struct DiscReaperApp {
    pub theme: RetroTheme,
    pub cfg: AppConfig,
    elevated: bool,
    tab: ActiveTab,
    drives: Vec<String>,
    selected_drive: String,

    // Async probe state
    pub probe: Option<ProbeResult>,
    pub probe_busy: bool,
    probe_result_slot: Arc<Mutex<Option<Result<ProbeResult, String>>>>,
    pub probe_status: String,
    pub show_probe_files: bool,
    pub probe_file_search: String,
    pub existing_dump: Option<(PathBuf, f64, u64)>,

    // Dump settings
    pub output_path: String,
    pub mode_idx: usize,
    last_dump_image: Option<PathBuf>,
    last_dump_session: u64,
    last_dump_summary: String,
    last_dump_media: Option<MediaIdentity>,
    last_dump_fp: String,
    last_dump_html: Option<PathBuf>,
    post_dump_status: Arc<Mutex<String>>,
    was_running: bool,

    // Live worker state
    snapshot: Option<Arc<Mutex<EngineSnapshot>>>,
    cmd_tx: Option<Sender<EngineCommand>>,
    matrix_mode: bool,

    extra: ExtraTabsState,
}

impl DiscReaperApp {
    fn new() -> Self {
        let cfg = AppConfig::load();
        let theme = RetroTheme::from_key(&cfg.theme);
        let drives = enumerate_optical_drives();
        let selected_drive = drives.first().cloned().unwrap_or_else(|| "E:".into());
        let mut extra = ExtraTabsState::new();
        if !cfg.default_out_dir.is_empty() {
            extra.batch_out_dir = cfg.default_out_dir.clone();
        }
        Self {
            theme,
            cfg,
            elevated: is_elevated(),
            tab: ActiveTab::ProbeDump,
            drives,
            selected_drive,
            probe: None,
            probe_busy: false,
            probe_result_slot: Arc::new(Mutex::new(None)),
            probe_status: "Klar. Tryk [PROBE SKIVE] for rå SCSI-analyse.".into(),
            show_probe_files: false,
            probe_file_search: String::new(),
            existing_dump: None,
            output_path: String::new(),
            mode_idx: 0,
            last_dump_image: None,
            last_dump_session: 0,
            last_dump_summary: String::new(),
            last_dump_media: None,
            last_dump_fp: String::new(),
            last_dump_html: None,
            post_dump_status: Arc::new(Mutex::new(String::new())),
            was_running: false,
            snapshot: None,
            cmd_tx: None,
            matrix_mode: false,
            extra,
        }
    }

    pub(super) fn start_probe_async(&mut self) {
        if self.probe_busy {
            return;
        }
        let Ok(dev) = normalize_drive_path(&self.selected_drive) else {
            self.probe_status = "Ugyldigt drevbogstav.".into();
            return;
        };
        self.probe_busy = true;
        self.probe_status = format!("Prober {dev}... (SCSI / Media ID / ISO / entropi)");
        let slot = self.probe_result_slot.clone();
        thread::spawn(move || {
            let res = (|| -> Result<ProbeResult, String> {
                let transport = SptiTransport::open(&dev).map_err(|e| e.to_string())?;
                let mut mmc = MmcDrive::new(transport);
                let info = probe_disc(&mut mmc, None).map_err(|e| e.to_string())?;
                let ses = mmc.read_last_session_start().unwrap_or(0) as u64;
                let media_id = probe_media_id(&mut mmc, info.profile.family());
                let (scan, fp) = {
                    let mut reader = DriveSectorReader { drive: &mut mmc };
                    let s = scan_content(&mut reader, ses, &info.tracks, 256);
                    let f = compute_disc_fingerprint(&info, &mut reader, ses);
                    (s, f)
                };
                Ok(ProbeResult {
                    info,
                    scan,
                    fingerprint: fp,
                    media_id,
                    session_start: ses,
                })
            })();
            if let Ok(mut guard) = slot.lock() {
                *guard = Some(res);
            }
        });
    }

    fn poll_probe_result(&mut self) {
        let taken = self
            .probe_result_slot
            .lock()
            .ok()
            .and_then(|mut g| g.take());
        let Some(res) = taken else {
            return;
        };
        self.probe_busy = false;
        match res {
            Ok(pr) => {
                let safe: String = pr
                    .scan
                    .volume_label
                    .chars()
                    .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                    .collect();
                let label = if safe.trim_matches('_').is_empty() {
                    "disc".into()
                } else {
                    safe.trim_matches('_').to_string()
                };
                let ext = if pr.info.has_audio_track() { "bin" } else { "iso" };
                let filename = format!("{label}_{}.{ext}", &pr.fingerprint[..pr.fingerprint.len().min(8)]);
                let suggested = if !self.cfg.default_out_dir.is_empty() {
                    PathBuf::from(&self.cfg.default_out_dir).join(filename)
                } else {
                    PathBuf::from(filename)
                };
                self.output_path = suggested.to_string_lossy().to_string();
                self.probe_status = format!("Probe OK — {}", pr.scan.verdict.label());
                self.probe = Some(pr);
                self.refresh_duplicate_check();
            }
            Err(e) => {
                self.probe_status = format!("Probe fejlede: {e}");
                self.existing_dump = None;
            }
        }
    }

    pub(super) fn refresh_duplicate_check(&mut self) {
        self.existing_dump = None;
        let Some(ref pr) = self.probe else {
            return;
        };
        let search_dir = if !self.cfg.default_out_dir.is_empty() {
            PathBuf::from(&self.cfg.default_out_dir)
        } else {
            std::env::current_dir().unwrap_or_default()
        };
        let idx = index_existing_maps(&search_dir);
        if let Some((img, mp)) = idx.get(&pr.fingerprint) {
            let ss = guess_sector_size(img);
            if let Ok(m) = SectorMap::load(mp, ss) {
                let st = m.stats();
                self.existing_dump = Some((img.clone(), st.recovered_pct(), st.bad));
            }
        }
    }

    pub(super) fn start_dump(&mut self, override_target: Option<(PathBuf, PathBuf, Vec<(u64, u64)>)>) {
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
        let media_id = probe_media_id(&mut mmc, info.profile.family());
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
                (ip, mp, None, self.cfg.fast_only)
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

        self.last_dump_image = Some(img_path.clone());
        self.last_dump_session = ses;
        self.last_dump_summary = format!("{} ({})", info.inquiry.display_name(), info.profile);
        self.last_dump_media = media_id;
        self.last_dump_fp = fp.clone();
        self.last_dump_html = None;
        if let Ok(mut st) = self.post_dump_status.lock() {
            st.clear();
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
            retries: self.cfg.retries,
            infinite: self.cfg.infinite,
            reseek_distance: 20_000,
            c2_votes: 5,
            salvage_raw: self.cfg.salvage_raw,
            initial_speed_mult: None,
            capacity_is_estimated: info.capacity_is_estimated,
            tune_error_recovery: true,
            fast_only: fast_flag,
            stop_after_stale: (self.cfg.stop_after_stale > 0).then_some(self.cfg.stop_after_stale),
            per_sector_speed_sweep: self.cfg.speed_sweep,
            target_ranges,
            outer_first: self.cfg.outer_first,
            thermal_cooldown_secs: self.cfg.cooldown_secs,
        };

        let snap = Arc::new(Mutex::new(EngineSnapshot::new(&cfg, smap.stats())));
        let (tx, rx) = mpsc::channel();
        let snap_w = snap.clone();
        if let Ok(mut engine) = RescueEngine::new(mmc, cfg, smap, snap_w, rx) {
            thread::spawn(move || engine.run());
            self.snapshot = Some(snap);
            self.cmd_tx = Some(tx);
            self.was_running = true;
            self.tab = ActiveTab::Monitor;
        }
    }

    fn handle_dump_finished(&mut self) {
        if self.cfg.beep_enabled {
            play_retro_beep(true);
        }
        if !self.cfg.auto_report {
            return;
        }
        let Some(img) = self.last_dump_image.clone() else {
            return;
        };
        let mp = PathBuf::from(format!("{}.map", img.display()));
        let rp = PathBuf::from(format!("{}.report.txt", img.display()));
        let hp = PathBuf::from(format!("{}.report.html", img.display()));
        self.last_dump_html = Some(hp.clone());
        let ses = self.last_dump_session;
        let summary = self.last_dump_summary.clone();
        let media = self.last_dump_media.clone();
        let fp = self.last_dump_fp.clone();
        let do_hash = self.cfg.auto_hash;
        let status_slot = self.post_dump_status.clone();
        if let Ok(mut s) = status_slot.lock() {
            *s = "Genererer TXT + HTML rapport...".into();
        }
        thread::spawn(move || {
            let ss = guess_sector_size(&img);
            let Ok(smap) = SectorMap::load(&mp, ss) else {
                return;
            };
            let dmg = analyze_damage(&img, &smap, ses, ss).ok();
            let sha = do_hash.then(|| compute_sha256(&img).ok()).flatten();
            let _ = write_report_file(&rp, &img, &smap, &summary, &fp, dmg.as_ref(), sha.as_deref());
            let _ = write_html_report(
                &hp,
                &img,
                &smap,
                &summary,
                media.as_ref(),
                &fp,
                dmg.as_ref(),
                sha.as_deref(),
            );
            if let Ok(mut s) = status_slot.lock() {
                *s = format!("Rapport gemt: {}", hp.display());
            }
        });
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
        self.poll_probe_result();
        apply_theme(ctx, self.theme);
        let p = self.theme.palette();

        let running = self
            .snapshot
            .as_ref()
            .is_some_and(|s| !s.lock().unwrap().finished);
        if self.was_running && !running {
            self.was_running = false;
            self.handle_dump_finished();
        }
        if running || self.probe_busy {
            ctx.request_repaint_after(Duration::from_millis(80));
        }

        egui::TopBottomPanel::top("top_bar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.colored_label(
                    p.accent,
                    egui::RichText::new("■ DISCREAPER v0.4 // RAW SCSI LAB").strong().size(15.0),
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
                if ui.add_enabled(!self.probe_busy, egui::Button::new("PROBE")).clicked() {
                    self.start_probe_async();
                }
                if ui.button("EJECT").clicked() {
                    self.eject_selected();
                }
                ui.separator();
                if self.elevated {
                    ui.colored_label(p.good, "ADMIN ✓");
                } else {
                    ui.colored_label(p.warn, "⚠ IKKE ADMIN");
                    if ui.button("Genstart som Admin").clicked() {
                        if relaunch_as_admin().is_ok() {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    for th in [
                        RetroTheme::Win98Classic,
                        RetroTheme::AmberTerminal,
                        RetroTheme::CrtPhosphor,
                        RetroTheme::DarkPro,
                    ] {
                        if ui.selectable_label(self.theme == th, th.label()).clicked() {
                            self.theme = th;
                            self.cfg.theme = th.as_key().into();
                            self.cfg.save();
                        }
                    }
                    let bell = if self.cfg.beep_enabled { "🔔" } else { "🔕" };
                    if ui.button(bell).on_hover_text("Lydsignal til/fra").clicked() {
                        self.cfg.beep_enabled = !self.cfg.beep_enabled;
                        self.cfg.save();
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
                    draw_led(ui, "ACTIVITY", p.accent, running || self.probe_busy);
                });
            });
        });

        egui::CentralPanel::default().show(ctx, |ui| match self.tab {
            ActiveTab::ProbeDump => render_probe_dump_tab(self, ui, p),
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
    fn render_monitor_tab(&mut self, ui: &mut egui::Ui, p: theme::Palette, now: f64) {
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
                if snap.as_ref().is_some_and(|s| s.finished) {
                    ui.horizontal(|ui| {
                        if let Some(ref img) = self.last_dump_image {
                            if ui.button("→ Åbn i FILER & RESCUE").clicked() {
                                self.extra.load_image_for_rescue(img.clone());
                                self.tab = ActiveTab::FilesRescue;
                            }
                        }
                        if let Some(ref hp) = self.last_dump_html {
                            if hp.exists() && ui.button("🌐 Åbn HTML Rapport").clicked() {
                                open_in_explorer(&hp.to_string_lossy());
                            }
                        }
                    });
                    if let Ok(st) = self.post_dump_status.lock() {
                        if !st.is_empty() {
                            ui.colored_label(p.good, st.as_str());
                        }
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

pub use tabs_extra::guess_sector_size as guess_sector_size_pub;

pub fn launch_gui() -> Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1160.0, 760.0])
            .with_min_inner_size([880.0, 580.0]),
        ..Default::default()
    };
    eframe::run_native(
        "DiscReaper // RAW SCSI Optical Recovery Lab",
        options,
        Box::new(|_cc| Ok(Box::new(DiscReaperApp::new()))),
    )
    .map_err(|e| anyhow::anyhow!("GUI-fejl: {e}"))
}
