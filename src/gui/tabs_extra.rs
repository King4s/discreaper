use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;

use eframe::egui;

use crate::carver::{carve_image, CarveOptions};
use crate::extract::{extract_files, ExtractOptions};
use crate::fs_probe::FileCategory;
use crate::gui::theme::{retro_frame, Palette};
use crate::html_report::write_html_report;
use crate::mapfile::{normalize_ranges, SectorMap};
use crate::merge::merge_images;
use crate::report::{analyze_damage, mount_iso, open_in_explorer, unmount_iso, DamageReport};

#[derive(Default)]
pub struct ExtraTabsState {
    // Tab 3: Files & Rescue
    pub rescue_image: String,
    pub rescue_map: String,
    pub loaded_report: Option<DamageReport>,
    pub selected_files: Vec<bool>,
    pub filter_mode: usize, // 0=Damaged, 1=Media, 2=All
    pub search: String,
    pub mounted_drive: Option<String>,
    pub files_status: String,

    // Tab 4: Carve & Merge
    pub carve_image: String,
    pub carve_out_dir: String,
    pub carve_status: Arc<Mutex<String>>,
    pub merge_in1: String,
    pub merge_in2: String,
    pub merge_out: String,
    pub merge_status: String,

    // Tab 5: Batch
    pub batch_out_dir: String,
    pub batch_only_media: bool,
    pub batch_fast: bool,
    pub batch_status: String,
}

impl ExtraTabsState {
    pub fn new() -> Self {
        Self {
            batch_only_media: true,
            batch_fast: true,
            carve_status: Arc::new(Mutex::new("Ready.".into())),
            ..Default::default()
        }
    }

    pub fn load_image_for_rescue(&mut self, img: PathBuf) {
        let map_p = PathBuf::from(format!("{}.map", img.display()));
        self.rescue_image = img.to_string_lossy().to_string();
        self.rescue_map = map_p.to_string_lossy().to_string();
        let ss = guess_sector_size(&img);
        match SectorMap::load(&map_p, ss) {
            Ok(smap) => match analyze_damage(&img, &smap, 0, ss) {
                Ok(rep) => {
                    self.selected_files = rep
                        .files
                        .iter()
                        .map(|f| {
                            f.is_damaged()
                                && matches!(
                                    f.file.category,
                                    FileCategory::Photo
                                        | FileCategory::Video
                                        | FileCategory::Encrypted
                                        | FileCategory::Archive
                                )
                        })
                        .collect();
                    self.files_status = format!(
                        "Loaded: {} files ({} damaged).",
                        rep.files.len(),
                        rep.damaged_count()
                    );
                    self.loaded_report = Some(rep);
                }
                Err(e) => self.files_status = format!("Analysis error: {e}"),
            },
            Err(e) => self.files_status = format!("Map error: {e}"),
        }
    }
}

pub fn guess_sector_size(path: &std::path::Path) -> u64 {
    if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("bin"))
    {
        2352
    } else {
        2048
    }
}

/// Renders Tab 3 (Files & Rescue). Returns optional `(image, map, target_ranges)` to start surgical rescue.
pub fn render_files_tab(
    ui: &mut egui::Ui,
    state: &mut ExtraTabsState,
    p: Palette,
) -> Option<(PathBuf, PathBuf, Vec<(u64, u64)>)> {
    let mut trigger_rescue = None;

    retro_frame(p).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label("Image:");
            ui.add(egui::TextEdit::singleline(&mut state.rescue_image).desired_width(360.0));
            if ui.button("Select ISO/BIN...").clicked() {
                if let Some(f) = rfd::FileDialog::new()
                    .add_filter("Optical Image", &["iso", "bin"])
                    .pick_file()
                {
                    state.load_image_for_rescue(f);
                }
            }
            if ui.button("Load").clicked() && !state.rescue_image.is_empty() {
                state.load_image_for_rescue(PathBuf::from(&state.rescue_image));
            }
        });

        ui.horizontal(|ui| {
            if ui.button("Mount + Explorer").clicked() && !state.rescue_image.is_empty() {
                match mount_iso(std::path::Path::new(&state.rescue_image)) {
                    Ok(Some(d)) => {
                        open_in_explorer(&format!("{d}\\"));
                        state.mounted_drive = Some(d.clone());
                        state.files_status = format!("Mounted as {d} and opened in Explorer.");
                    }
                    Ok(None) => state.files_status = "Mounted (no drive letter returned).".into(),
                    Err(e) => state.files_status = format!("Mount error: {e}"),
                }
            }
            if ui.button("Unmount").clicked() && !state.rescue_image.is_empty() {
                match unmount_iso(std::path::Path::new(&state.rescue_image)) {
                    Ok(()) => {
                        state.mounted_drive = None;
                        state.files_status = "ISO unmounted.".into();
                    }
                    Err(e) => state.files_status = format!("Unmount error: {e}"),
                }
            }
            if ui.button("Select Damaged Media").clicked() {
                if let Some(rep) = &state.loaded_report {
                    for (i, fh) in rep.files.iter().enumerate() {
                        state.selected_files[i] = fh.is_damaged()
                            && matches!(
                                fh.file.category,
                                FileCategory::Photo
                                    | FileCategory::Video
                                    | FileCategory::Encrypted
                                    | FileCategory::Archive
                            );
                    }
                }
            }
            if ui.button("Extract Media & Encrypted").clicked() {
                if let Some(rep) = &state.loaded_report {
                    if let Some(out) = rfd::FileDialog::new().pick_folder() {
                        let img = PathBuf::from(&state.rescue_image);
                        let res = extract_files(
                            &img,
                            rep,
                            &out,
                            &ExtractOptions {
                                only_photo_video: true,
                                include_damaged: true,
                                sector_size: guess_sector_size(&img),
                            },
                        );
                        state.files_status = match res {
                            Ok(s) => format!(
                                "Extracted {} intact, {} partial ({:.1} MiB) -> {}",
                                s.intact_count,
                                s.partial_count,
                                s.bytes_written as f64 / (1024.0 * 1024.0),
                                out.display()
                            ),
                            Err(e) => format!("Extraction error: {e}"),
                        };
                    }
                }
            }
            if ui.button("HTML Report").clicked() && !state.rescue_image.is_empty() {
                let img = PathBuf::from(&state.rescue_image);
                let mp = PathBuf::from(&state.rescue_map);
                let ss = guess_sector_size(&img);
                if let Ok(smap) = SectorMap::load(&mp, ss) {
                    let hp = PathBuf::from(format!("{}.report.html", img.display()));
                    if write_html_report(
                        &hp,
                        &img,
                        &smap,
                        &smap.meta.drive_model,
                        None,
                        &smap.meta.fingerprint,
                        state.loaded_report.as_ref(),
                        None,
                    )
                    .is_ok()
                    {
                        open_in_explorer(&hp.to_string_lossy());
                        state.files_status = format!("Opened {}", hp.display());
                    }
                }
            }
        });

        ui.horizontal(|ui| {
            ui.label("Filter:");
            ui.radio_value(&mut state.filter_mode, 0, "Damaged");
            ui.radio_value(&mut state.filter_mode, 1, "Media & Crypto");
            ui.radio_value(&mut state.filter_mode, 2, "All");
            ui.label("  Search:");
            ui.add(egui::TextEdit::singleline(&mut state.search).desired_width(180.0));
            if ui
                .button(egui::RichText::new("▶ SURGICAL RESCUE").color(p.accent).strong())
                .clicked()
            {
                if let Some(rep) = &state.loaded_report {
                    let mut ranges = Vec::new();
                    for (i, fh) in rep.files.iter().enumerate() {
                        if state.selected_files.get(i).copied().unwrap_or(false) {
                            for &(s, c) in &fh.file.extents {
                                if c > 0 {
                                    ranges.push((s, s + c));
                                }
                            }
                        }
                    }
                    if ranges.is_empty() {
                        state.files_status = "Select at least one file first!".into();
                    } else {
                        let img = PathBuf::from(&state.rescue_image);
                        let _ = unmount_iso(&img);
                        state.mounted_drive = None;
                        trigger_rescue = Some((
                            img,
                            PathBuf::from(&state.rescue_map),
                            normalize_ranges(ranges),
                        ));
                    }
                }
            }
        });

        ui.label(egui::RichText::new(&state.files_status).color(p.muted));
    });

    ui.add_space(6.0);
    retro_frame(p).show(ui, |ui| {
        let Some(rep) = &state.loaded_report else {
            ui.label("Select an .iso/.bin file to inspect contents and file health.");
            return;
        };
        let q = state.search.to_ascii_lowercase();
        egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
            for (i, fh) in rep.files.iter().enumerate() {
                let show = match state.filter_mode {
                    0 => fh.is_damaged(),
                    1 => matches!(
                        fh.file.category,
                        FileCategory::Photo
                            | FileCategory::Video
                            | FileCategory::Encrypted
                            | FileCategory::Archive
                    ),
                    _ => true,
                };
                if !show || (!q.is_empty() && !fh.file.path.to_ascii_lowercase().contains(&q)) {
                    continue;
                }
                let col = if fh.is_damaged() { p.err } else { p.good };
                ui.horizontal(|ui| {
                    if let Some(sel) = state.selected_files.get_mut(i) {
                        ui.checkbox(sel, "");
                    }
                    ui.colored_label(
                        col,
                        format!(
                            "[{}] {:>6.2}%  missing:{:>5}  {}",
                            fh.file.category.tag(),
                            fh.health_pct,
                            fh.missing_sectors,
                            fh.file.path
                        ),
                    );
                });
            }
        });
    });

    trigger_rescue
}

pub fn render_carve_merge_tab(ui: &mut egui::Ui, state: &mut ExtraTabsState, p: Palette) {
    retro_frame(p).show(ui, |ui| {
        ui.heading("FORENSIC FILE CARVER (recovers media without a filesystem)");
        ui.horizontal(|ui| {
            ui.label("Image: ");
            ui.add(egui::TextEdit::singleline(&mut state.carve_image).desired_width(360.0));
            if ui.button("Browse...").clicked() {
                if let Some(f) = rfd::FileDialog::new()
                    .add_filter("Optical Image", &["iso", "bin"])
                    .pick_file()
                {
                    state.carve_image = f.to_string_lossy().to_string();
                }
            }
        });
        ui.horizontal(|ui| {
            ui.label("Output:");
            ui.add(egui::TextEdit::singleline(&mut state.carve_out_dir).desired_width(360.0));
            if ui.button("Folder...").clicked() {
                if let Some(d) = rfd::FileDialog::new().pick_folder() {
                    state.carve_out_dir = d.to_string_lossy().to_string();
                }
            }
            if ui.button("▶ START CARVE").clicked()
                && !state.carve_image.is_empty()
                && !state.carve_out_dir.is_empty()
            {
                let img = PathBuf::from(&state.carve_image);
                let out = PathBuf::from(&state.carve_out_dir);
                let status = state.carve_status.clone();
                if let Ok(mut s) = status.lock() {
                    *s = "Carver running...".into();
                }
                thread::spawn(move || {
                    let ss = guess_sector_size(&img);
                    let mp = PathBuf::from(format!("{}.map", img.display()));
                    let smap = SectorMap::load(&mp, ss).ok();
                    let res = carve_image(
                        &img,
                        smap.as_ref(),
                        &out,
                        &CarveOptions {
                            sector_size: ss,
                            only_photo_video: true,
                        },
                        |cur, tot| {
                            if let Ok(mut s) = status.lock() {
                                *s = format!("Scanning sector {cur}/{tot}...");
                            }
                        },
                    );
                    if let Ok(mut s) = status.lock() {
                        *s = match res {
                            Ok(sum) => {
                                let note = sum
                                    .disc_date_note
                                    .as_deref()
                                    .map(|n| format!(", disc date: {n}"))
                                    .unwrap_or_default();
                                format!(
                                    "Done! Found {} files ({} intact, {} partial, {} auto-dated{note}) in {}",
                                    sum.files.len(),
                                    sum.intact_count,
                                    sum.partial_count,
                                    sum.dates_applied,
                                    out.display()
                                )
                            }
                            Err(e) => format!("Carve error: {e}"),
                        };
                    }
                });
            }
        });
        if let Ok(s) = state.carve_status.lock() {
            ui.colored_label(p.accent, s.as_str());
        }
    });

    ui.add_space(10.0);
    retro_frame(p).show(ui, |ui| {
        ui.heading("MULTI-DRIVE MERGE (combine 2 dumps from different lasers)");
        ui.horizontal(|ui| {
            ui.label("Dump 1:");
            ui.add(egui::TextEdit::singleline(&mut state.merge_in1).desired_width(360.0));
            if ui.button("Select 1...").clicked() {
                if let Some(f) = rfd::FileDialog::new().add_filter("Image", &["iso", "bin"]).pick_file() {
                    state.merge_in1 = f.to_string_lossy().to_string();
                }
            }
        });
        ui.horizontal(|ui| {
            ui.label("Dump 2:");
            ui.add(egui::TextEdit::singleline(&mut state.merge_in2).desired_width(360.0));
            if ui.button("Select 2...").clicked() {
                if let Some(f) = rfd::FileDialog::new().add_filter("Image", &["iso", "bin"]).pick_file() {
                    state.merge_in2 = f.to_string_lossy().to_string();
                }
            }
        });
        ui.horizontal(|ui| {
            ui.label("Master:");
            ui.add(egui::TextEdit::singleline(&mut state.merge_out).desired_width(360.0));
            if ui.button("Save as...").clicked() {
                if let Some(f) = rfd::FileDialog::new().add_filter("ISO", &["iso", "bin"]).save_file() {
                    state.merge_out = f.to_string_lossy().to_string();
                }
            }
            if ui.button("▶ MERGE").clicked()
                && !state.merge_in1.is_empty()
                && !state.merge_in2.is_empty()
                && !state.merge_out.is_empty()
            {
                let i1 = PathBuf::from(&state.merge_in1);
                let i2 = PathBuf::from(&state.merge_in2);
                let out = PathBuf::from(&state.merge_out);
                let inputs = vec![
                    (i1.clone(), PathBuf::from(format!("{}.map", i1.display()))),
                    (i2.clone(), PathBuf::from(format!("{}.map", i2.display()))),
                ];
                let out_map = PathBuf::from(format!("{}.map", out.display()));
                let ss = guess_sector_size(&i1);
                state.merge_status = match merge_images(&inputs, &out, &out_map, ss) {
                    Ok(s) => format!(
                        "Merged! +{} extra recovered sectors ({}/{} total, {} remaining).",
                        s.gained_sectors, s.merged_good, s.total_sectors, s.remaining_bad
                    ),
                    Err(e) => format!("Merge error: {e}"),
                };
            }
        });
        if !state.merge_status.is_empty() {
            ui.colored_label(p.accent, &state.merge_status);
        }
    });
}

pub fn render_batch_tab(ui: &mut egui::Ui, state: &mut ExtraTabsState, drive: &str, p: Palette) {
    retro_frame(p).show(ui, |ui| {
        ui.heading("STACK / BATCH MODE (feed discs one by one)");
        ui.label("Auto-skips music discs, auto-names media/encrypted dumps, auto-resumes by fingerprint, and auto-ejects.");
        ui.horizontal(|ui| {
            ui.label("Output folder:");
            ui.add(egui::TextEdit::singleline(&mut state.batch_out_dir).desired_width(360.0));
            if ui.button("Browse...").clicked() {
                if let Some(d) = rfd::FileDialog::new().pick_folder() {
                    state.batch_out_dir = d.to_string_lossy().to_string();
                }
            }
        });
        ui.horizontal(|ui| {
            ui.checkbox(&mut state.batch_only_media, "Photos, videos & encrypted only");
            ui.checkbox(&mut state.batch_fast, "Fast dump (--fast)");
        });
        if ui.button("▶ START BATCH IN TERMINAL").clicked() && !state.batch_out_dir.is_empty() {
            if let Ok(exe) = std::env::current_exe() {
                #[cfg(windows)]
                use std::os::windows::process::CommandExt;
                let mut cmd = Command::new("cmd");
                let mut args = format!(
                    "/C start \"DiscReaper Batch\" \"{}\" batch {} --out-dir \"{}\"",
                    exe.display(),
                    drive,
                    state.batch_out_dir
                );
                if !state.batch_only_media {
                    args.push_str(" --all-discs");
                }
                if state.batch_fast {
                    args.push_str(" --fast");
                }
                #[cfg(windows)]
                cmd.raw_arg(args);
                #[cfg(not(windows))]
                cmd.arg(args);
                let _ = cmd.spawn();
                state.batch_status = format!("Batch window started for {drive} -> {}", state.batch_out_dir);
            }
        }
        if !state.batch_status.is_empty() {
            ui.colored_label(p.accent, &state.batch_status);
        }
    });
}
