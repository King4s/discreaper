use eframe::egui::{self, Color32, Pos2, Rect, Stroke, Vec2};

use crate::engine::EngineSnapshot;
use crate::gui::theme::Palette;
use crate::mapfile::SectorState;

/// Draws either the circular optical disc platter spiral or a classic 2D sector matrix.
pub fn draw_disc_visualizer(
    ui: &mut egui::Ui,
    snap: Option<&EngineSnapshot>,
    p: Palette,
    matrix_mode: bool,
    time_secs: f64,
) {
    let side = ui.available_width().min(ui.available_height()).clamp(180.0, 390.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width().max(side), side), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 0.0, Color32::from_rgb(6, 9, 7));
    painter.rect_stroke(rect, 0.0, Stroke::new(1.0_f32, p.border), egui::StrokeKind::Inside);

    let Some(s) = snap else {
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "INGEN AKTIV DUMP\nStart i [PROBE & DUMP]",
            egui::FontId::monospace(13.0),
            p.muted,
        );
        return;
    };

    if matrix_mode {
        draw_matrix(&painter, rect.shrink(12.0), s, p);
    } else {
        draw_platter(&painter, rect, s, p, time_secs);
    }
}

fn state_color(state: SectorState, p: Palette) -> Color32 {
    match state {
        SectorState::Finished => p.good,
        SectorState::Untried => p.untried,
        SectorState::NonTrimmed => p.trim,
        SectorState::NonScraped => p.scrape,
        SectorState::Bad => p.err,
    }
}

fn draw_platter(
    painter: &egui::Painter,
    rect: Rect,
    snap: &EngineSnapshot,
    p: Palette,
    time_secs: f64,
) {
    let center = rect.center();
    let r_out = (rect.width().min(rect.height()) * 0.44).max(60.0);
    let r_in = r_out * 0.27;
    let r_hub = r_out * 0.11;

    // Outer disc rim sheen
    painter.circle_stroke(center, r_out + 4.0, Stroke::new(2.0_f32, p.border));
    painter.circle_filled(center, r_out, Color32::from_rgb(20, 26, 22));

    let n = snap.heatmap.len();
    if n > 0 {
        // Draw concentric area-proportional rings packed with angular wedges
        let rings = 28usize;
        let wedges = 48usize;
        for ring in 0..rings {
            let t0 = ring as f32 / rings as f32;
            let t1 = (ring + 1) as f32 / rings as f32;
            let r0 = (r_in * r_in + (r_out * r_out - r_in * r_in) * t0).sqrt();
            let r1 = (r_in * r_in + (r_out * r_out - r_in * r_in) * t1).sqrt();
            let r_mid = (r0 + r1) * 0.5;
            let lw = (r1 - r0) + 0.9;
            for w in 0..wedges {
                let frac = (ring as f32 + w as f32 / wedges as f32) / rings as f32;
                let idx = ((frac * n as f32) as usize).min(n - 1);
                let col = state_color(snap.heatmap[idx].dominant, p);
                let a0 = (w as f32 / wedges as f32) * std::f32::consts::TAU;
                let a1 = ((w + 1) as f32 / wedges as f32) * std::f32::consts::TAU + 0.02;
                let steps = 2usize;
                let mut pts = Vec::with_capacity(steps + 1);
                for st in 0..=steps {
                    let a = a0 + (a1 - a0) * (st as f32 / steps as f32);
                    pts.push(Pos2::new(center.x + a.cos() * r_mid, center.y + a.sin() * r_mid));
                }
                painter.add(egui::Shape::line(pts, Stroke::new(lw, col)));
            }
        }
    }

    // Active cyan laser head indicator on spiral radius
    if snap.stats.total > 0 {
        let frac = (snap.current_lba as f32 / snap.stats.total as f32).clamp(0.0, 1.0);
        let r_head = (r_in * r_in + (r_out * r_out - r_in * r_in) * frac).sqrt();
        let angle = if snap.finished || snap.paused {
            -std::f32::consts::FRAC_PI_2
        } else {
            (time_secs * 5.0) as f32
        };
        let laser_pos = Pos2::new(center.x + angle.cos() * r_head, center.y + angle.sin() * r_head);
        painter.circle_stroke(center, r_head, Stroke::new(1.5_f32, p.head));
        painter.circle_filled(laser_pos, 5.5, p.head);
        painter.circle_stroke(laser_pos, 8.0, Stroke::new(1.5_f32, Color32::WHITE));
    }

    // Metallic clamping hub
    painter.circle_filled(center, r_in - 1.0, Color32::from_rgb(38, 46, 40));
    painter.circle_stroke(center, r_in - 1.0, Stroke::new(1.5_f32, p.border_hi));
    painter.circle_filled(center, r_hub, Color32::from_rgb(6, 9, 7));
    painter.circle_stroke(center, r_hub, Stroke::new(1.0_f32, p.border));

    // Tiny hub label
    painter.text(
        Pos2::new(center.x, center.y + r_hub + 12.0),
        egui::Align2::CENTER_CENTER,
        format!("{:.1}%", snap.stats.recovered_pct()),
        egui::FontId::monospace(11.0),
        p.text,
    );
}

fn draw_matrix(painter: &egui::Painter, rect: Rect, snap: &EngineSnapshot, p: Palette) {
    if snap.heatmap.is_empty() {
        return;
    }
    let cols = 40usize;
    let rows = 20usize;
    let cells = cols * rows;
    let cell_w = rect.width() / cols as f32;
    let cell_h = rect.height() / rows as f32;
    let total_b = snap.heatmap.len();
    let active_cell = if snap.stats.total > 0 {
        ((snap.current_lba as u128 * cells as u128) / snap.stats.total as u128)
            .min((cells - 1) as u128) as usize
    } else {
        0
    };

    for r in 0..rows {
        for c in 0..cols {
            let idx = r * cols + c;
            let col = if idx == active_cell && !snap.finished {
                p.head
            } else {
                let b0 = (idx * total_b) / cells;
                let b1 = (((idx + 1) * total_b) / cells).max(b0 + 1).min(total_b);
                let mut worst = SectorState::Finished;
                let mut first = true;
                for b in &snap.heatmap[b0..b1] {
                    if first || b.dominant.visual_priority() > worst.visual_priority() {
                        worst = b.dominant;
                        first = false;
                    }
                }
                state_color(worst, p)
            };
            let x0 = rect.left() + c as f32 * cell_w;
            let y0 = rect.top() + r as f32 * cell_h;
            let cr = Rect::from_min_max(
                Pos2::new(x0 + 1.0, y0 + 1.0),
                Pos2::new(x0 + cell_w - 1.0, y0 + cell_h - 1.0),
            );
            painter.rect_filled(cr, 0.0, col);
        }
    }
}
