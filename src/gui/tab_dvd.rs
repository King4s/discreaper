use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;

use eframe::egui;

use crate::dvd_convert::{
    check_ffmpeg, convert_title_set, discover_titles, TitleSet, VideoPreset,
};
use crate::gui::theme::{retro_frame, retro_progress_bar, Palette};
use crate::report::open_in_explorer;
use crate::sys_win::play_retro_beep;
use crate::timestamp::{stamp_path_dates, FileTimestamp};

pub struct DvdTabState {
    pub input_path: String,
    pub output_dir: String,
    pub date_override: String,
    pub include_menus: bool,
    pub preset: VideoPreset,
    pub crf: u8,
    pub disc_label: String,
    pub titles: Vec<TitleSet>,
    pub selected: Vec<bool>,
    pub ffmpeg_info: Option<String>,
    pub busy: Arc<Mutex<bool>>,
    pub progress_pct: Arc<Mutex<f64>>,
    pub status: Arc<Mutex<String>>,

    // Existing folder/file date stamper
    pub stamp_target: String,
    pub stamp_date: String,
    pub stamp_overwrite_exif: bool,
    pub stamp_status: Arc<Mutex<String>>,
}

impl DvdTabState {
    pub fn new(default_out: String) -> Self {
        let ffmpeg_info = check_ffmpeg().ok();
        Self {
            input_path: String::new(),
            output_dir: default_out,
            date_override: String::new(),
            include_menus: false,
            preset: VideoPreset::CloudMp4,
            crf: 18,
            disc_label: String::new(),
            titles: Vec::new(),
            selected: Vec::new(),
            ffmpeg_info,
            busy: Arc::new(Mutex::new(false)),
            progress_pct: Arc::new(Mutex::new(0.0)),
            status: Arc::new(Mutex::new("Vælg en DVD ISO/BIN eller VIDEO_TS-mappe.".into())),
            stamp_target: String::new(),
            stamp_date: String::new(),
            stamp_overwrite_exif: false,
            stamp_status: Arc::new(Mutex::new("Klar (fx D:\\Restore og dato 2009-08-10).".into())),
        }
    }

    pub fn scan_input(&mut self, path: PathBuf) {
        self.input_path = path.to_string_lossy().to_string();
        match discover_titles(&path, self.include_menus) {
            Ok((label, titles)) => {
                self.disc_label = label;
                self.selected = vec![true; titles.len()];
                let count = titles.len();
                self.titles = titles;
                if let Ok(mut s) = self.status.lock() {
                    *s = if count == 0 {
                        "Ingen DVD-Video/VOB/VCD-titler fundet.".into()
                    } else {
                        format!("Fundet {count} video-titler klar til konvertering!")
                    };
                }
            }
            Err(e) => {
                if let Ok(mut s) = self.status.lock() {
                    *s = format!("Scan-fejl: {e}");
                }
            }
        }
    }
}

pub fn render_dvd_tab(
    ui: &mut egui::Ui,
    state: &mut DvdTabState,
    beep_enabled: bool,
    p: Palette,
) {
    let is_busy = state.busy.lock().map(|g| *g).unwrap_or(false);
    if is_busy {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(120));
    }

    retro_frame(p).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.heading("DVD-VIDEO / VOB / VCD → CLOUD MP4");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(ref info) = state.ffmpeg_info {
                    let short: String = info.chars().take(36).collect();
                    ui.colored_label(p.good, format!("ffmpeg ✓ ({short})"));
                } else {
                    ui.colored_label(p.err, "⚠ ffmpeg mangler (winget install Gyan.FFmpeg)");
                }
            });
        });

        ui.horizontal(|ui| {
            ui.label("Input: ");
            ui.add(egui::TextEdit::singleline(&mut state.input_path).desired_width(380.0));
            if ui.button("Vælg ISO/BIN...").clicked() {
                if let Some(f) = rfd::FileDialog::new()
                    .add_filter("Optical Image", &["iso", "bin"])
                    .pick_file()
                {
                    state.scan_input(f);
                }
            }
            if ui.button("Vælg VIDEO_TS...").clicked() {
                if let Some(d) = rfd::FileDialog::new().pick_folder() {
                    state.scan_input(d);
                }
            }
            if ui.button("Scan").clicked() && !state.input_path.is_empty() {
                state.scan_input(PathBuf::from(&state.input_path));
            }
        });

        ui.horizontal(|ui| {
            ui.label("Output:");
            ui.add(egui::TextEdit::singleline(&mut state.output_dir).desired_width(380.0));
            if ui.button("Mappe...").clicked() {
                if let Some(d) = rfd::FileDialog::new().pick_folder() {
                    state.output_dir = d.to_string_lossy().to_string();
                }
            }
            if !state.output_dir.is_empty() && ui.button("📂 Åbn mappe").clicked() {
                open_in_explorer(&state.output_dir);
            }
        });

        ui.horizontal(|ui| {
            ui.label("Format:");
            ui.radio_value(&mut state.preset, VideoPreset::CloudMp4, "Cloud MP4 (25fps)");
            ui.radio_value(&mut state.preset, VideoPreset::Smooth50Mp4, "Smooth 50/60fps");
            ui.radio_value(&mut state.preset, VideoPreset::LosslessMkv, "Tabsfri MKV");
        });
        ui.horizontal(|ui| {
            if state.preset != VideoPreset::LosslessMkv {
                ui.label("Kvalitet (CRF):");
                ui.add(egui::Slider::new(&mut state.crf, 16..=24).text("lavere = bedre"));
            }
            if ui.checkbox(&mut state.include_menus, "Inkludér DVD-menuer").changed()
                && !state.input_path.is_empty()
            {
                state.scan_input(PathBuf::from(&state.input_path));
            }
        });
        ui.horizontal(|ui| {
            ui.label("Dato (valgfri):");
            ui.add(
                egui::TextEdit::singleline(&mut state.date_override)
                    .hint_text("ÅÅÅÅ-MM-DD (blank = brug skivedato)")
                    .desired_width(240.0),
            );
        });

        let pct = state.progress_pct.lock().map(|g| *g).unwrap_or(0.0);
        let status_text = state.status.lock().map(|g| g.clone()).unwrap_or_default();
        retro_progress_bar(ui, pct, p, &format!("{pct:.1}%"));
        ui.colored_label(if is_busy { p.accent } else { p.muted }, &status_text);

        let can_start = !is_busy
            && state.ffmpeg_info.is_some()
            && !state.output_dir.is_empty()
            && state.selected.iter().any(|&s| s);
        if ui
            .add_enabled(
                can_start,
                egui::Button::new(
                    egui::RichText::new("▶ KONVERTÉR VALGTE TITLER")
                        .color(p.accent)
                        .strong()
                        .size(14.0),
                ),
            )
            .clicked()
        {
            let jobs: Vec<TitleSet> = state
                .titles
                .iter()
                .enumerate()
                .filter(|(i, _)| state.selected.get(*i).copied().unwrap_or(false))
                .map(|(_, t)| t.clone())
                .collect();
            let input_p = PathBuf::from(&state.input_path);
            let iso_opt = (!input_p.is_dir()).then_some(input_p);
            let out_dir = PathBuf::from(&state.output_dir);
            let label = state.disc_label.clone();
            let preset = state.preset;
            let crf = state.crf;
            let override_date = if state.date_override.trim().is_empty() {
                None
            } else {
                match FileTimestamp::parse_user_date(&state.date_override) {
                    Ok(ts) => Some(ts),
                    Err(e) => {
                        if let Ok(mut s) = state.status.lock() {
                            *s = format!("Dato-fejl: {e}");
                        }
                        return;
                    }
                }
            };
            let busy = state.busy.clone();
            let prog = state.progress_pct.clone();
            let stat = state.status.clone();

            if let Ok(mut b) = busy.lock() {
                *b = true;
            }
            thread::spawn(move || {
                let total_jobs = jobs.len();
                let mut ok_count = 0usize;
                for (idx, t) in jobs.iter().enumerate() {
                    let out_name = format!("{label}_{}.{}", t.id, preset.ext());
                    let out_file = out_dir.join(out_name);
                    if let Ok(mut s) = stat.lock() {
                        *s = format!("Konverterer {}/{}: {} → {}...", idx + 1, total_jobs, t.display_name, out_file.display());
                    }
                    let prog_inner = prog.clone();
                    let res = convert_title_set(
                        iso_opt.as_deref(),
                        t,
                        &out_file,
                        preset,
                        crf,
                        override_date,
                        |fed, tot| {
                            let local = (fed as f64 / tot.max(1) as f64).clamp(0.0, 1.0);
                            let overall = ((idx as f64 + local) / total_jobs.max(1) as f64) * 100.0;
                            if let Ok(mut g) = prog_inner.lock() {
                                *g = overall;
                            }
                        },
                    );
                    match res {
                        Ok(()) => ok_count += 1,
                        Err(e) => {
                            if let Ok(mut s) = stat.lock() {
                                *s = format!("Fejl på {}: {e}", t.id);
                            }
                            if let Ok(mut b) = busy.lock() {
                                *b = false;
                            }
                            return;
                        }
                    }
                }
                if let Ok(mut g) = prog.lock() {
                    *g = 100.0;
                }
                if let Ok(mut s) = stat.lock() {
                    *s = format!("✓ Færdig! Konverterede {ok_count}/{total_jobs} titler til {}", out_dir.display());
                }
                if let Ok(mut b) = busy.lock() {
                    *b = false;
                }
                if beep_enabled {
                    play_retro_beep(true);
                }
            });
        }
    });

    ui.add_space(6.0);
    retro_frame(p).show(ui, |ui| {
        ui.strong(format!("FUNDNE TITLER ({})", state.titles.len()));
        if state.titles.is_empty() {
            ui.label("Ingen titler indlæst endnu. Vælg en DVD-Video ISO eller VIDEO_TS-mappe.");
            return;
        }
        egui::ScrollArea::vertical().max_height(150.0).show(ui, |ui| {
            for (i, t) in state.titles.iter().enumerate() {
                let mb = t.total_bytes as f64 / (1024.0 * 1024.0);
                let dt = t
                    .timestamp
                    .map(|ts| ts.to_date_str())
                    .unwrap_or_else(|| "ukendt dato".into());
                ui.horizontal(|ui| {
                    if let Some(sel) = state.selected.get_mut(i) {
                        ui.checkbox(sel, "");
                    }
                    ui.colored_label(
                        p.good,
                        format!(
                            "{:<14}  {:>7.1} MiB  ({} dele)  [{dt}]  {}",
                            t.id, mb, t.part_count, t.display_name
                        ),
                    );
                });
            }
        });
    });

    ui.add_space(6.0);
    retro_frame(p).show(ui, |ui| {
        ui.heading("DATOMÆRK EKSISTERENDE VIDEO & BILLEDER (Google Fotos / iCloud)");
        ui.horizontal(|ui| {
            ui.label("Mappe/fil:");
            ui.add(egui::TextEdit::singleline(&mut state.stamp_target).desired_width(340.0));
            if ui.button("Vælg mappe...").clicked() {
                if let Some(d) = rfd::FileDialog::new().pick_folder() {
                    state.stamp_target = d.to_string_lossy().to_string();
                }
            }
            if ui.button("Vælg fil...").clicked() {
                if let Some(f) = rfd::FileDialog::new().pick_file() {
                    state.stamp_target = f.to_string_lossy().to_string();
                }
            }
        });
        ui.horizontal(|ui| {
            ui.label("Dato:     ");
            ui.add(
                egui::TextEdit::singleline(&mut state.stamp_date)
                    .hint_text("2009-08-10 eller 2009-08-10 14:30")
                    .desired_width(220.0),
            );
            ui.checkbox(&mut state.stamp_overwrite_exif, "Overskriv eksisterende EXIF");
            if ui.button("📅 SÆT DATO").clicked()
                && !state.stamp_target.is_empty()
                && !state.stamp_date.is_empty()
            {
                match FileTimestamp::parse_user_date(&state.stamp_date) {
                    Ok(ts) => {
                        let target = PathBuf::from(&state.stamp_target);
                        let ow = state.stamp_overwrite_exif;
                        let st_slot = state.stamp_status.clone();
                        if let Ok(mut s) = st_slot.lock() {
                            *s = format!("Datomærker {} til {}...", target.display(), ts.to_date_str());
                        }
                        thread::spawn(move || {
                            let res = stamp_path_dates(&target, ts, ow);
                            if let Ok(mut s) = st_slot.lock() {
                                *s = match res {
                                    Ok(sum) => format!(
                                        "✓ Færdig! {} videoer mærket, {} JPG fik EXIF, {} filer opdateret ({} fejl).",
                                        sum.videos_stamped,
                                        sum.jpegs_exif_added,
                                        sum.files_touched,
                                        sum.errors.len()
                                    ),
                                    Err(e) => format!("Fejl: {e}"),
                                };
                            }
                            if beep_enabled {
                                play_retro_beep(true);
                            }
                        });
                    }
                    Err(e) => {
                        if let Ok(mut s) = state.stamp_status.lock() {
                            *s = format!("Ugyldig dato: {e}");
                        }
                    }
                }
            }
        });
        if let Ok(s) = state.stamp_status.lock() {
            ui.colored_label(p.accent, s.as_str());
        }
    });
}
