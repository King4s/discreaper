use eframe::egui::{self, Color32, CornerRadius, FontFamily, FontId, Rect, Stroke, TextStyle, Vec2};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetroTheme {
    DarkPro,
    CrtPhosphor,
    AmberTerminal,
    Win98Classic,
}

impl RetroTheme {
    pub fn label(self) -> &'static str {
        match self {
            Self::DarkPro => "DARK",
            Self::CrtPhosphor => "CRT GREEN",
            Self::AmberTerminal => "AMBER",
            Self::Win98Classic => "WIN98",
        }
    }

    pub fn as_key(self) -> &'static str {
        match self {
            Self::DarkPro => "dark",
            Self::CrtPhosphor => "crt",
            Self::AmberTerminal => "amber",
            Self::Win98Classic => "win98",
        }
    }

    pub fn from_key(key: &str) -> Self {
        match key.trim().to_ascii_lowercase().as_str() {
            "crt" | "green" => Self::CrtPhosphor,
            "amber" => Self::AmberTerminal,
            "win98" | "classic" => Self::Win98Classic,
            _ => Self::DarkPro,
        }
    }

    pub fn palette(self) -> Palette {
        match self {
            Self::DarkPro => Palette {
                bg: Color32::from_rgb(17, 20, 25),
                panel: Color32::from_rgb(25, 30, 38),
                border: Color32::from_rgb(46, 55, 70),
                border_hi: Color32::from_rgb(56, 189, 248),
                text: Color32::from_rgb(230, 237, 243),
                muted: Color32::from_rgb(139, 152, 169),
                accent: Color32::from_rgb(56, 189, 248),
                warn: Color32::from_rgb(245, 158, 11),
                err: Color32::from_rgb(239, 68, 68),
                good: Color32::from_rgb(34, 197, 94),
                untried: Color32::from_rgb(46, 53, 64),
                trim: Color32::from_rgb(234, 179, 8),
                scrape: Color32::from_rgb(249, 115, 22),
                head: Color32::from_rgb(34, 211, 238),
            },
            Self::CrtPhosphor => Palette {
                bg: Color32::from_rgb(10, 14, 11),
                panel: Color32::from_rgb(16, 23, 18),
                border: Color32::from_rgb(46, 108, 57),
                border_hi: Color32::from_rgb(90, 235, 110),
                text: Color32::from_rgb(185, 255, 192),
                muted: Color32::from_rgb(100, 165, 110),
                accent: Color32::from_rgb(66, 255, 100),
                warn: Color32::from_rgb(245, 200, 60),
                err: Color32::from_rgb(255, 72, 72),
                good: Color32::from_rgb(56, 232, 88),
                untried: Color32::from_rgb(56, 68, 58),
                trim: Color32::from_rgb(245, 197, 66),
                scrape: Color32::from_rgb(255, 140, 0),
                head: Color32::from_rgb(40, 235, 255),
            },
            Self::AmberTerminal => Palette {
                bg: Color32::from_rgb(18, 12, 6),
                panel: Color32::from_rgb(28, 19, 10),
                border: Color32::from_rgb(122, 80, 24),
                border_hi: Color32::from_rgb(255, 180, 50),
                text: Color32::from_rgb(255, 214, 130),
                muted: Color32::from_rgb(180, 130, 65),
                accent: Color32::from_rgb(255, 176, 32),
                warn: Color32::from_rgb(255, 230, 90),
                err: Color32::from_rgb(255, 80, 50),
                good: Color32::from_rgb(255, 185, 50),
                untried: Color32::from_rgb(68, 52, 34),
                trim: Color32::from_rgb(255, 225, 100),
                scrape: Color32::from_rgb(255, 120, 20),
                head: Color32::from_rgb(100, 240, 255),
            },
            Self::Win98Classic => Palette {
                bg: Color32::from_rgb(192, 192, 192),
                panel: Color32::from_rgb(212, 208, 200),
                border: Color32::from_rgb(128, 128, 128),
                border_hi: Color32::from_rgb(0, 0, 128),
                text: Color32::from_rgb(16, 16, 16),
                muted: Color32::from_rgb(80, 80, 80),
                accent: Color32::from_rgb(0, 0, 128),
                warn: Color32::from_rgb(180, 120, 0),
                err: Color32::from_rgb(190, 0, 0),
                good: Color32::from_rgb(0, 148, 48),
                untried: Color32::from_rgb(138, 138, 138),
                trim: Color32::from_rgb(220, 175, 0),
                scrape: Color32::from_rgb(225, 110, 0),
                head: Color32::from_rgb(0, 180, 220),
            },
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub bg: Color32,
    pub panel: Color32,
    pub border: Color32,
    pub border_hi: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub accent: Color32,
    pub warn: Color32,
    pub err: Color32,
    pub good: Color32,
    pub untried: Color32,
    pub trim: Color32,
    pub scrape: Color32,
    pub head: Color32,
}

pub fn apply_theme(ctx: &egui::Context, theme: RetroTheme) {
    let p = theme.palette();
    let mut visuals = match theme {
        RetroTheme::Win98Classic => egui::Visuals::light(),
        _ => egui::Visuals::dark(),
    };
    visuals.window_fill = p.bg;
    visuals.panel_fill = p.bg;
    visuals.extreme_bg_color = p.panel;
    visuals.faint_bg_color = p.panel;
    visuals.override_text_color = Some(p.text);
    visuals.widgets.noninteractive.bg_fill = p.panel;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.border);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(1);
    visuals.widgets.inactive.bg_fill = p.panel;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, p.border);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(1);
    visuals.widgets.hovered.bg_fill = p.border;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, p.border_hi);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(1);
    visuals.widgets.active.bg_fill = p.accent;
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, Color32::BLACK);
    visuals.selection.bg_fill = p.accent;
    visuals.selection.stroke = Stroke::new(1.0_f32, p.border_hi);
    ctx.set_visuals(visuals);

    let mut style = (*ctx.style()).clone();
    style.text_styles.insert(
        TextStyle::Body,
        FontId::new(13.0, FontFamily::Monospace),
    );
    style.text_styles.insert(
        TextStyle::Button,
        FontId::new(12.5, FontFamily::Monospace),
    );
    style.text_styles.insert(
        TextStyle::Monospace,
        FontId::new(12.0, FontFamily::Monospace),
    );
    style.text_styles.insert(
        TextStyle::Heading,
        FontId::new(17.0, FontFamily::Monospace),
    );
    ctx.set_style(style);
}

pub fn retro_frame(p: Palette) -> egui::Frame {
    egui::Frame::new()
        .fill(p.panel)
        .stroke(Stroke::new(1.0_f32, p.border))
        .inner_margin(egui::Margin::same(10))
        .corner_radius(CornerRadius::same(1))
}

pub fn draw_led(ui: &mut egui::Ui, label: &str, color: Color32, active: bool) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(12.0, 12.0), egui::Sense::hover());
    let c = rect.center();
    let fill = if active {
        color
    } else {
        Color32::from_rgb(45, 45, 45)
    };
    ui.painter().circle_filled(c, 5.0, fill);
    ui.painter().circle_stroke(c, 5.0, Stroke::new(1.0_f32, Color32::BLACK));
    ui.label(label);
}

/// Classic segmented LCD/CRT progress bar.
pub fn retro_progress_bar(ui: &mut egui::Ui, pct: f64, p: Palette, label: &str) {
    let desired = Vec2::new(ui.available_width().max(120.0), 22.0);
    let (rect, _) = ui.allocate_exact_size(desired, egui::Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, 0.0, p.bg);
    painter.rect_stroke(rect, 0.0, Stroke::new(1.0_f32, p.border_hi), egui::StrokeKind::Inside);

    let segments = 48usize;
    let filled = ((pct.clamp(0.0, 100.0) / 100.0) * segments as f64).round() as usize;
    let inner = rect.shrink(3.0);
    let seg_w = inner.width() / segments as f32;
    for i in 0..segments {
        let x0 = inner.left() + i as f32 * seg_w;
        let seg = Rect::from_min_max(
            egui::pos2(x0, inner.top()),
            egui::pos2((x0 + seg_w - 2.0).max(x0 + 1.0), inner.bottom()),
        );
        let col = if i < filled { p.good } else { p.untried };
        painter.rect_filled(seg, 0.0, col);
    }

    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        label,
        FontId::new(12.0, FontFamily::Monospace),
        Color32::WHITE,
    );
}
