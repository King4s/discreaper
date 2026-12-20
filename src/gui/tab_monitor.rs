use std::path::PathBuf;

use eframe::egui;

use crate::advisor::{ActionKind, AdviceTone};
use crate::engine::{EngineCommand, LogLevel};
use crate::extract::{extract_files, ExtractOptions};
use crate::gui::disc_viz::draw_disc_visualizer;
use crate::gui::tabs_extra::guess_sector_size;
use crate::gui::theme::{retro_frame, retro_progress_bar, Palette};
use crate::gui::{ActiveTab, DiscReaperApp};
use crate::report::{mount_iso, open_in_explorer};
use crate::tui::format_duration;

pub fn render_monitor_tab(app: &mut DiscReaperApp, ui: &mut egui::Ui, p: Palette, now: f64) {
    let snap = app.snapshot.as_ref().map(|s| s.lock().unwrap().clone());
    let mut clicked_action: Option<ActionKind> = None;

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

    // Smart Next-Step Advisor Card after a dump finishes
    if snap.as_ref().is_some_and(|s| s.finished) {
        let advice_opt = app.last_dump_advice.lock().ok().and_then(|g| g.clone());
        if let Some(adv) = advice_opt {
            ui.add_space(6.0);
            let border_col = match adv.tone {
                AdviceTone::Ok => p.good,
                AdviceTone::Info => p.accent,
                AdviceTone::Warn => p.warn,
            };
            egui::Frame::new()
                .fill(p.panel)
                .stroke(egui::Stroke::new(1.5_f32, border_col))
                .inner_margin(egui::Margin::same(10))
                .show(ui, |ui| {
                    ui.colored_label(
                        border_col,
                        egui::RichText::new(format!("🧭 NÆSTE SKRIDT — {}", adv.headline))
                            .strong()
                            .size(14.0),
                    );
                    ui.label(&adv.explanation);
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        for a in &adv.actions {
                            if ui
                                .button(egui::RichText::new(&a.label).strong())
                                .on_hover_text(&a.cli_hint)
                                .clicked()
                            {
                                clicked_action = Some(a.kind);
                            }
                        }
                    });
                    if let Ok(st) = app.post_dump_status.lock() {
                        if !st.is_empty() {
                            ui.colored_label(p.muted, st.as_str());
                        }
                    }
                });
        }
    }

    ui.add_space(6.0);
    ui.columns(2, |cols| {
        retro_frame(p).show(&mut cols[0], |ui| {
            ui.horizontal(|ui| {
                ui.strong("OPTISK SKIVEKORT");
                ui.checkbox(&mut app.matrix_mode, "2D Matrix");
            });
            draw_disc_visualizer(ui, snap.as_ref(), p, app.matrix_mode, now);
        });
        retro_frame(p).show(&mut cols[1], |ui| {
            ui.strong("KONTROL-DECK");
            ui.horizontal_wrapped(|ui| {
                if let Some(tx) = &app.cmd_tx {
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
            ui.separator();
            ui.strong("SCSI SENSE KONSOL");
            egui::ScrollArea::vertical()
                .stick_to_bottom(true)
                .max_height(260.0)
                .show(ui, |ui| {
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

    if let Some(kind) = clicked_action {
        execute_suggested_action(app, kind);
    }
}

fn execute_suggested_action(app: &mut DiscReaperApp, kind: ActionKind) {
    let Some(img) = app.last_dump_image.clone() else {
        return;
    };
    match kind {
        ActionKind::ConvertDvdMp4 => {
            app.dvd_tab.scan_input(img);
            app.tab = ActiveTab::DvdMp4;
        }
        ActionKind::ExtractMedia => {
            let dmg_opt = app.last_dump_damage.lock().ok().and_then(|g| g.clone());
            if let Some(dmg) = dmg_opt {
                if let Some(out) = rfd::FileDialog::new().pick_folder() {
                    let res = extract_files(
                        &img,
                        &dmg,
                        &out,
                        &ExtractOptions {
                            only_photo_video: true,
                            include_damaged: true,
                            sector_size: guess_sector_size(&img),
                        },
                    );
                    if let Ok(mut st) = app.post_dump_status.lock() {
                        *st = match res {
                            Ok(s) => {
                                open_in_explorer(&out.to_string_lossy());
                                format!(
                                    "Udpakket {} intakte, {} delvise ({:.1} MiB) → {}",
                                    s.intact_count,
                                    s.partial_count,
                                    s.bytes_written as f64 / (1024.0 * 1024.0),
                                    out.display()
                                )
                            }
                            Err(e) => format!("Udpaknings-fejl: {e}"),
                        };
                    }
                }
            }
        }
        ActionKind::OpenFilesRescue => {
            app.extra.load_image_for_rescue(img);
            app.tab = ActiveTab::FilesRescue;
        }
        ActionKind::MountExplorer => {
            if let Ok(mut st) = app.post_dump_status.lock() {
                *st = match mount_iso(&img) {
                    Ok(Some(d)) => {
                        open_in_explorer(&format!("{d}\\"));
                        format!("Mountet som {d} og åbnet i Stifinder.")
                    }
                    Ok(None) => "ISO mountet.".into(),
                    Err(e) => format!("Mount-fejl: {e}"),
                };
            }
        }
        ActionKind::RunFullHammer => {
            app.output_path = img.to_string_lossy().to_string();
            let prev_fast = app.cfg.fast_only;
            app.cfg.fast_only = false;
            app.start_dump(None);
            app.cfg.fast_only = prev_fast;
        }
        ActionKind::OpenCarver => {
            app.extra.carve_image = img.to_string_lossy().to_string();
            app.tab = ActiveTab::CarveMerge;
        }
        ActionKind::OpenMerge => {
            app.extra.merge_in1 = img.to_string_lossy().to_string();
            app.tab = ActiveTab::CarveMerge;
        }
        ActionKind::OpenHtmlReport => {
            let hp = app
                .last_dump_html
                .clone()
                .unwrap_or_else(|| PathBuf::from(format!("{}.report.html", img.display())));
            if hp.exists() {
                open_in_explorer(&hp.to_string_lossy());
            }
        }
        ActionKind::EjectNextDisc => {
            app.eject_selected();
            app.probe = None;
            app.existing_dump = None;
            app.probe_status = "Indsæt næste skive og tryk [PROBE SKIVE].".into();
            app.tab = ActiveTab::ProbeDump;
        }
    }
}
