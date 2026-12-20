use std::io::{self, Stdout};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Gauge, Paragraph, Wrap};
use ratatui::{Frame, Terminal};

use crate::engine::{EngineCommand, EngineSnapshot, LogLevel};
use crate::mapfile::SectorState;

struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> io::Result<(Terminal<CrosstermBackend<Stdout>>, Self)> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen)?;
        let backend = CrosstermBackend::new(stdout);
        let terminal = Terminal::new(backend)?;
        Ok((terminal, Self))
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
    }
}

fn install_panic_hook() {
    let orig = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
        orig(info);
    }));
}

pub fn run_tui(
    snapshot: Arc<Mutex<EngineSnapshot>>,
    cmd_tx: Sender<EngineCommand>,
) -> io::Result<()> {
    install_panic_hook();
    let (mut terminal, _guard) = TerminalGuard::enter()?;
    let mut exit_after_done_ack = false;

    loop {
        let snap = snapshot.lock().map(|s| s.clone()).unwrap();
        terminal.draw(|frame| draw_dashboard(frame, &snap))?;

        if event::poll(Duration::from_millis(100))? {
            if let Event::Key(key) = event::read()? {
                if key.kind == KeyEventKind::Press {
                    if snap.finished {
                        break;
                    }
                    if key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        let _ = cmd_tx.send(EngineCommand::Quit);
                        exit_after_done_ack = true;
                        continue;
                    }
                    match key.code {
                        KeyCode::Char('p' | 'P') => {
                            let _ = cmd_tx.send(EngineCommand::PauseToggle);
                        }
                        KeyCode::Char('s' | 'S') => {
                            let _ = cmd_tx.send(EngineCommand::CycleSpeed);
                        }
                        KeyCode::Char('r' | 'R') => {
                            let _ = cmd_tx.send(EngineCommand::FlipDirection);
                        }
                        KeyCode::Char('n' | 'N') => {
                            let _ = cmd_tx.send(EngineCommand::NextPhase);
                        }
                        KeyCode::Char('k' | 'K') => {
                            let _ = cmd_tx.send(EngineCommand::ForceReseek);
                        }
                        KeyCode::Char('c' | 'C') => {
                            let _ = cmd_tx.send(EngineCommand::RecalibrateLaser);
                        }
                        KeyCode::Char('e' | 'E') => {
                            let _ = cmd_tx.send(EngineCommand::EjectToggle);
                        }
                        KeyCode::Char('q' | 'Q') => {
                            let _ = cmd_tx.send(EngineCommand::Quit);
                            exit_after_done_ack = true;
                        }
                        _ => {}
                    }
                }
            }
        }

        if exit_after_done_ack && snap.finished {
            break;
        }
    }

    Ok(())
}

fn draw_dashboard(frame: &mut Frame<'_>, snap: &EngineSnapshot) {
    let area = frame.area();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3), // Header
            Constraint::Length(5), // Progress + numeric stats
            Constraint::Min(8),    // 2D sector heatmap
            Constraint::Length(9), // SCSI event log
            Constraint::Length(1), // Hotkey bar
        ])
        .split(area);

    draw_header(frame, chunks[0], snap);
    draw_stats(frame, chunks[1], snap);
    draw_heatmap(frame, chunks[2], snap);
    draw_logs(frame, chunks[3], snap);
    draw_footer(frame, chunks[4], snap);
}

fn draw_header(frame: &mut Frame<'_>, area: Rect, snap: &EngineSnapshot) {
    let dir = if snap.reverse { "◄ BAGLÆNS" } else { "FORLÆNS ►" };
    let eta = snap
        .eta_secs
        .map(format_duration)
        .unwrap_or_else(|| "--:--:--".into());

    let mut spans = vec![
        Span::styled(
            " DiscReaper ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(format!(" {} ({}) | ", snap.drive_path, snap.disc_profile_name)),
        Span::styled(
            format!("{} ", snap.phase.name()),
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(format!(
            "| {} | {} | {} | Tid {} | ETA {}",
            snap.mode_label,
            snap.speed_label,
            dir,
            format_duration(snap.elapsed_secs),
            eta
        )),
    ];

    if snap.paused {
        spans.push(Span::styled(
            "  [PAUSE] ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ));
    } else if snap.finished {
        spans.push(Span::styled(
            "  [FÆRDIG - TRYK EN TAST] ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Green)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if let Some(banner) = &snap.status_banner {
        spans.push(Span::styled(
            format!("  {banner}"),
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        ));
    }

    let header = Paragraph::new(Line::from(spans)).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Cyan))
            .title(format!(" {} ", snap.drive_model)),
    );
    frame.render_widget(header, area);
}

fn draw_stats(frame: &mut Frame<'_>, area: Rect, snap: &EngineSnapshot) {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Length(2)])
        .split(area);

    let pct = snap.stats.recovered_pct().clamp(0.0, 100.0);
    let gauge = Gauge::default()
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(format!(" Reddet {:.3}%  (LBA {}/{}) ", pct, snap.current_lba, snap.stats.total)),
        )
        .gauge_style(Style::default().fg(Color::Green).bg(Color::DarkGray))
        .ratio(pct / 100.0);
    frame.render_widget(gauge, rows[0]);

    let st = &snap.stats;
    let line1 = Line::from(vec![
        Span::styled(format!(" + God: {} ", st.finished), Style::default().fg(Color::Green)),
        Span::styled(format!(" | - Dårlig: {} ", st.bad), Style::default().fg(Color::Red)),
        Span::styled(format!(" | ? Uprøvet: {} ", st.untried), Style::default().fg(Color::Gray)),
        Span::styled(format!(" | * Trim: {} ", st.non_trimmed), Style::default().fg(Color::Yellow)),
        Span::styled(
            format!(" | / Scrape: {} ", st.non_scraped),
            Style::default().fg(Color::Rgb(255, 140, 0)),
        ),
        Span::raw(format!(
            " | {:.2} MB/s (snit {:.2})",
            snap.instant_mb_s, snap.avg_mb_s
        )),
    ]);

    let line2 = Line::from(vec![
        Span::raw(format!(" Runde: {} | ", snap.pass_count)),
        Span::styled(
            format!("C2-fejl: {} ", snap.c2_error_sectors),
            Style::default().fg(if snap.c2_error_sectors > 0 {
                Color::Yellow
            } else {
                Color::Gray
            }),
        ),
        Span::styled(
            format!("| CSS-advarsler: {} ", snap.css_alerts),
            Style::default().fg(if snap.css_alerts > 0 {
                Color::Red
            } else {
                Color::Gray
            }),
        ),
        Span::styled(
            format!("| USB-resets: {} ", snap.usb_resets),
            Style::default().fg(if snap.usb_resets > 0 {
                Color::Magenta
            } else {
                Color::Gray
            }),
        ),
        Span::raw(format!("| Salvage: {} | Sector: {}B", snap.salvage_writes, snap.sector_size)),
    ]);

    frame.render_widget(Paragraph::new(vec![line1, line2]), rows[1]);
}

fn draw_heatmap(frame: &mut Frame<'_>, area: Rect, snap: &EngineSnapshot) {
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" Sektor-kort [■ God  ■ Uprøvet  ■ Trim  ■ Scrape  ■ Dårlig  ■ Aktivt hoved] ");
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.width == 0 || inner.height == 0 || snap.heatmap.is_empty() {
        return;
    }

    let cols = inner.width as usize;
    let rows = inner.height as usize;
    let cells = cols * rows;
    let total_buckets = snap.heatmap.len();
    let active_cell = if snap.stats.total > 0 {
        ((snap.current_lba as u128 * cells as u128) / snap.stats.total as u128)
            .min((cells.saturating_sub(1)) as u128) as usize
    } else {
        0
    };

    let mut lines = Vec::with_capacity(rows);
    for r in 0..rows {
        let mut spans = Vec::with_capacity(cols);
        for c in 0..cols {
            let idx = r * cols + c;
            if idx == active_cell && !snap.finished {
                spans.push(Span::styled("█", Style::default().fg(Color::Cyan)));
                continue;
            }
            let b_start = (idx * total_buckets) / cells;
            let b_end = (((idx + 1) * total_buckets) / cells).max(b_start + 1).min(total_buckets);
            let mut worst = SectorState::Finished;
            let mut first = true;
            for bucket in &snap.heatmap[b_start..b_end] {
                if first || bucket.dominant.visual_priority() > worst.visual_priority() {
                    worst = bucket.dominant;
                    first = false;
                }
            }
            let color = match worst {
                SectorState::Finished => Color::Green,
                SectorState::Untried => Color::DarkGray,
                SectorState::NonTrimmed => Color::Yellow,
                SectorState::NonScraped => Color::Rgb(255, 140, 0),
                SectorState::Bad => Color::Red,
            };
            spans.push(Span::styled("█", Style::default().fg(color)));
        }
        lines.push(Line::from(spans));
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

fn draw_logs(frame: &mut Frame<'_>, area: Rect, snap: &EngineSnapshot) {
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" SCSI Sense & Hændelseslog ");
    let inner = block.inner(area);
    let visible = inner.height as usize;

    let lines: Vec<Line<'_>> = snap
        .logs
        .iter()
        .rev()
        .take(visible)
        .rev()
        .map(|entry| {
            let color = match entry.level {
                LogLevel::Info => Color::Gray,
                LogLevel::Ok => Color::Green,
                LogLevel::Warn => Color::Yellow,
                LogLevel::Error => Color::Red,
            };
            Line::from(vec![
                Span::styled(
                    format!("[{}] ", format_duration(entry.elapsed_secs)),
                    Style::default().fg(Color::DarkGray),
                ),
                Span::styled(entry.message.clone(), Style::default().fg(color)),
            ])
        })
        .collect();

    let p = Paragraph::new(lines).block(block).wrap(Wrap { trim: false });
    frame.render_widget(p, area);
}

fn draw_footer(frame: &mut Frame<'_>, area: Rect, snap: &EngineSnapshot) {
    let text = if snap.finished {
        " Tryk en vilkårlig tast for at vende tilbage til terminalen "
    } else {
        " [P] Pause  [S] Hastighed  [R] Retning  [N] Næste fase  [K] Re-Seek  [C] Kalibrer  [E] Eject  [Q] Gem & Afslut "
    };
    let bar = Paragraph::new(text).style(
        Style::default()
            .fg(Color::Black)
            .bg(Color::Gray)
            .add_modifier(Modifier::BOLD),
    );
    frame.render_widget(bar, area);
}

pub fn format_duration(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    format!("{h:02}:{m:02}:{s:02}")
}
