use std::path::Path;

use eframe::egui;

use crate::fs_probe::ContentVerdict;
use crate::gui::theme::{retro_frame, Palette};
use crate::gui::DiscReaperApp;
use crate::scsi::media_id::ArchivalRisk;
use crate::sys_win::free_disk_bytes;

pub fn render_probe_dump_tab(app: &mut DiscReaperApp, ui: &mut egui::Ui, p: Palette) {
    let mut trigger_probe = false;
    let mut trigger_dump = false;
    let mut config_dirty = false;

    retro_frame(p).show(ui, |ui| {
        ui.horizontal(|ui| {
            let btn_label = if app.probe_busy {
                "⏳ PROBER SKIVE..."
            } else {
                "🔍 PROBE SKIVE"
            };
            if ui
                .add_enabled(
                    !app.probe_busy,
                    egui::Button::new(egui::RichText::new(btn_label).color(p.accent).strong()),
                )
                .clicked()
            {
                trigger_probe = true;
            }
            ui.colored_label(
                if app.probe_busy { p.accent } else { p.muted },
                &app.probe_status,
            );
        });

        // Duplicate / already-dumped warning banner
        if let Some((ref existing_img, pct, bad)) = app.existing_dump.clone() {
            ui.add_space(4.0);
            egui::Frame::new()
                .fill(p.bg)
                .stroke(egui::Stroke::new(1.0_f32, p.warn))
                .inner_margin(egui::Margin::same(8))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.colored_label(
                            p.warn,
                            format!(
                                "⚠ ALLEREDE DUMPET: {} ({:.2}% reddet, {} dårlige)",
                                existing_img.display(),
                                pct,
                                bad
                            ),
                        );
                        if ui.button("Genoptag eksisterende").clicked() {
                            app.output_path = existing_img.to_string_lossy().to_string();
                            trigger_dump = true;
                        }
                    });
                });
        }

        if let Some(ref pr) = app.probe {
            ui.separator();
            ui.columns(2, |cols| {
                cols[0].label(format!("Drev:        {}", pr.info.inquiry.display_name()));
                cols[0].label(format!("Profil:      {}", pr.info.profile));
                cols[0].label(format!(
                    "C2-fejl:     {}",
                    if pr.info.capabilities.c2_pointers_supported {
                        "JA ✓"
                    } else {
                        "Nej"
                    }
                ));
                cols[0].label(format!(
                    "Sektorer:    {} ({})",
                    pr.info.total_sectors, pr.info.capacity_source
                ));
                cols[0].label(format!("Fingerprint: {}", pr.fingerprint));
                if let Some(ref m) = pr.media_id {
                    let rc = match m.risk {
                        ArchivalRisk::HighQuality => p.good,
                        ArchivalRisk::HighRotRisk => p.err,
                        _ => p.warn,
                    };
                    cols[0].colored_label(
                        rc,
                        format!(
                            "Media ID:    {} — {} ({})",
                            m.code,
                            m.manufacturer,
                            m.risk.label()
                        ),
                    );
                }

                cols[1].label(format!("Filsystem:   {}", pr.scan.filesystem));
                cols[1].label(format!("Disknavn:    {}", pr.scan.volume_label));
                cols[1].label(format!(
                    "Indhold:     {} foto | {} video | {} kryp | {} ark | {} mus | {} andet",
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
                    cols[1].label(format!("Filtyper:    {}", exts.join(" ")));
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

            // Collapsible inline file list preview (like CLI `probe --list-files`)
            if !pr.scan.files.is_empty() {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let lbl = if app.show_probe_files {
                        format!("▼ Skjul filer på skiven ({})", pr.scan.files.len())
                    } else {
                        format!("▶ Vis filer på skiven ({})", pr.scan.files.len())
                    };
                    if ui.button(lbl).clicked() {
                        app.show_probe_files = !app.show_probe_files;
                    }
                    if app.show_probe_files {
                        ui.label("Søg:");
                        ui.add(
                            egui::TextEdit::singleline(&mut app.probe_file_search)
                                .desired_width(180.0),
                        );
                    }
                });
                if app.show_probe_files {
                    let q = app.probe_file_search.to_ascii_lowercase();
                    egui::ScrollArea::vertical()
                        .id_salt("probe_files_scroll")
                        .max_height(150.0)
                        .show(ui, |ui| {
                            for f in pr.scan.files.iter().take(500) {
                                if !q.is_empty() && !f.path.to_ascii_lowercase().contains(&q) {
                                    continue;
                                }
                                let kb = f.size_bytes.div_ceil(1024);
                                ui.label(format!(
                                    "[{}] {:>8} KiB  {}",
                                    f.category.tag(),
                                    kb,
                                    f.path
                                ));
                            }
                        });
                }
            }
        }
    });

    ui.add_space(8.0);
    retro_frame(p).show(ui, |ui| {
        ui.heading("DUMP KONFIGURATION");
        ui.horizontal(|ui| {
            ui.label("Std. mappe:");
            if ui
                .add(
                    egui::TextEdit::singleline(&mut app.cfg.default_out_dir).desired_width(360.0),
                )
                .changed()
            {
                config_dirty = true;
            }
            if ui.button("Vælg mappe...").clicked() {
                if let Some(d) = rfd::FileDialog::new().pick_folder() {
                    app.cfg.default_out_dir = d.to_string_lossy().to_string();
                    config_dirty = true;
                    app.refresh_duplicate_check();
                }
            }
        });
        ui.horizontal(|ui| {
            ui.label("Output fil:");
            ui.add(egui::TextEdit::singleline(&mut app.output_path).desired_width(360.0));
            if ui.button("Gem som...").clicked() {
                if let Some(f) = rfd::FileDialog::new()
                    .add_filter("ISO / BIN", &["iso", "bin"])
                    .save_file()
                {
                    app.output_path = f.to_string_lossy().to_string();
                }
            }
        });

        // Disk space check
        let check_path = if !app.output_path.is_empty() {
            Path::new(&app.output_path)
        } else {
            Path::new(&app.cfg.default_out_dir)
        };
        if let Some(free_b) = free_disk_bytes(check_path) {
            let est_b = app
                .probe
                .as_ref()
                .map(|pr| pr.info.total_sectors * 2048)
                .unwrap_or(0);
            let free_gb = free_b as f64 / (1024.0 * 1024.0 * 1024.0);
            let low = est_b > 0 && free_b < est_b.saturating_add(200 * 1024 * 1024);
            let msg = if low {
                format!(
                    "⚠ LAV DISKPLADS: {:.2} GiB ledig (skive ≈ {:.2} GiB)",
                    free_gb,
                    est_b as f64 / (1024.0 * 1024.0 * 1024.0)
                )
            } else {
                format!("Ledig diskplads: {:.1} GiB ✓", free_gb)
            };
            ui.colored_label(if low { p.err } else { p.good }, msg);
        }

        ui.horizontal(|ui| {
            ui.label("Tilstand:");
            ui.radio_value(&mut app.mode_idx, 0, "Auto");
            ui.radio_value(&mut app.mode_idx, 1, "Data 2048B");
            ui.radio_value(&mut app.mode_idx, 2, "Raw 2352B");
            ui.radio_value(&mut app.mode_idx, 3, "Raw 2352B+C2");
        });
        ui.horizontal(|ui| {
            config_dirty |= ui.checkbox(&mut app.cfg.fast_only, "Hurtig dump (skip fejl)").changed();
            config_dirty |= ui.checkbox(&mut app.cfg.outer_first, "Yderkant først").changed();
            config_dirty |= ui.checkbox(&mut app.cfg.speed_sweep, "Per-sektor fart-sweep").changed();
            config_dirty |= ui.checkbox(&mut app.cfg.salvage_raw, "Raw salvage").changed();
            config_dirty |= ui.checkbox(&mut app.cfg.infinite, "∞ Hammer").changed();
        });
        ui.horizontal(|ui| {
            config_dirty |= ui.checkbox(&mut app.cfg.auto_report, "Auto TXT+HTML rapport").changed();
            config_dirty |= ui.checkbox(&mut app.cfg.auto_hash, "SHA-256 hash").changed();
            config_dirty |= ui.checkbox(&mut app.cfg.beep_enabled, "Lydsignal når færdig").changed();
        });
        ui.horizontal(|ui| {
            ui.label("Hammer-runder:");
            config_dirty |= ui.add(egui::DragValue::new(&mut app.cfg.retries).range(1..=200)).changed();
            ui.label("  Smart stop:");
            config_dirty |= ui.add(egui::DragValue::new(&mut app.cfg.stop_after_stale).range(0..=50)).changed();
            ui.label("  Kølepause (sek):");
            config_dirty |= ui.add(egui::DragValue::new(&mut app.cfg.cooldown_secs).range(0..=120)).changed();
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
            && !app.output_path.is_empty()
        {
            trigger_dump = true;
        }
    });

    if config_dirty {
        app.cfg.save();
    }
    if trigger_probe {
        app.start_probe_async();
    }
    if trigger_dump {
        app.start_dump(None);
    }
}
