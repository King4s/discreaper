use std::io::{self, Stdout};
use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph};
use ratatui::{Frame, Terminal};

use crate::fs_probe::FileCategory;
use crate::mapfile::normalize_ranges;
use crate::report::{mount_iso, open_in_explorer, unmount_iso, DamageReport};

pub enum PickerAction {
    Rescue(Vec<(u64, u64)>, Vec<String>),
    Cancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PickerFilter {
    Damaged,
    MediaOnly,
    All,
}

impl PickerFilter {
    fn next(self) -> Self {
        match self {
            Self::Damaged => Self::MediaOnly,
            Self::MediaOnly => Self::All,
            Self::All => Self::Damaged,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Damaged => "Damaged",
            Self::MediaOnly => "Media & Crypto",
            Self::All => "All",
        }
    }
}

struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> io::Result<(Terminal<CrosstermBackend<Stdout>>, Self)> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen)?;
        Ok((Terminal::new(CrosstermBackend::new(stdout))?, Self))
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
    }
}

/// Interactive TUI file picker for inspecting a fast-dumped ISO and selecting damaged files to hammer.
pub fn run_file_picker(image_path: &Path, report: &DamageReport) -> Result<PickerAction> {
    let orig = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
        orig(info);
    }));

    let (mut terminal, _guard) = TerminalGuard::enter()?;
    let mut selected = vec![false; report.files.len()];
    // Pre-select damaged photos, videos & encrypted/archive files by default.
    for (i, fh) in report.files.iter().enumerate() {
        if fh.is_damaged()
            && matches!(
                fh.file.category,
                FileCategory::Photo
                    | FileCategory::Video
                    | FileCategory::Encrypted
                    | FileCategory::Archive
            )
        {
            selected[i] = true;
        }
    }

    let mut filter = if report.damaged_count() > 0 {
        PickerFilter::Damaged
    } else {
        PickerFilter::All
    };
    let mut cursor: usize = 0;
    let mut list_state = ListState::default();
    let mut mounted_drive: Option<String> = None;
    let mut status_msg = String::from(
        "Tip: Press [O] to mount the ISO and inspect files in Explorer before selecting!",
    );

    loop {
        let visible = visible_indices(report, filter);
        if cursor >= visible.len() {
            cursor = visible.len().saturating_sub(1);
        }
        list_state.select(if visible.is_empty() {
            None
        } else {
            Some(cursor)
        });

        let (sel_files, sel_missing) = selection_totals(report, &selected);
        terminal.draw(|f| {
            draw_picker(
                f,
                report,
                &visible,
                &selected,
                &mut list_state,
                filter,
                sel_files,
                sel_missing,
                mounted_drive.as_deref(),
                &status_msg,
            );
        })?;

        if event::poll(Duration::from_millis(120))? {
            if let Event::Key(key) = event::read()? {
                if key.kind != KeyEventKind::Press {
                    continue;
                }
                match key.code {
                    KeyCode::Up | KeyCode::Char('k' | 'K') => {
                        cursor = cursor.saturating_sub(1);
                    }
                    KeyCode::Down | KeyCode::Char('j' | 'J') => {
                        if cursor + 1 < visible.len() {
                            cursor += 1;
                        }
                    }
                    KeyCode::PageUp => {
                        cursor = cursor.saturating_sub(15);
                    }
                    KeyCode::PageDown => {
                        cursor = (cursor + 15).min(visible.len().saturating_sub(1));
                    }
                    KeyCode::Char(' ') => {
                        if let Some(&idx) = visible.get(cursor) {
                            selected[idx] = !selected[idx];
                        }
                    }
                    KeyCode::Char('m' | 'M') => {
                        let any_unselected = report.files.iter().enumerate().any(|(i, fh)| {
                            fh.is_damaged()
                                && matches!(
                                    fh.file.category,
                                    FileCategory::Photo
                                        | FileCategory::Video
                                        | FileCategory::Encrypted
                                        | FileCategory::Archive
                                )
                                && !selected[i]
                        });
                        for (i, fh) in report.files.iter().enumerate() {
                            if fh.is_damaged()
                                && matches!(
                                    fh.file.category,
                                    FileCategory::Photo
                                        | FileCategory::Video
                                        | FileCategory::Encrypted
                                        | FileCategory::Archive
                                )
                            {
                                selected[i] = any_unselected;
                            }
                        }
                        status_msg = if any_unselected {
                            "Selected all damaged photos, videos, and encrypted/archive files.".into()
                        } else {
                            "Cleared selection on photos, videos, and encrypted/archive files.".into()
                        };
                    }
                    KeyCode::Char('a' | 'A') => {
                        let any_unselected = report
                            .files
                            .iter()
                            .enumerate()
                            .any(|(i, fh)| fh.is_damaged() && !selected[i]);
                        for (i, fh) in report.files.iter().enumerate() {
                            if fh.is_damaged() {
                                selected[i] = any_unselected;
                            }
                        }
                        status_msg = if any_unselected {
                            "Selected all damaged files.".into()
                        } else {
                            "Cleared selection on all files.".into()
                        };
                    }
                    KeyCode::Char('f' | 'F') => {
                        filter = filter.next();
                        cursor = 0;
                    }
                    KeyCode::Char('o' | 'O') => {
                        match mount_iso(image_path) {
                            Ok(Some(drv)) => {
                                let target = crate::platform::format_mount_open_target(&drv);
                                open_in_explorer(&target);
                                status_msg = format!(
                                    "Mounted at {drv} and opened in {}.",
                                    crate::platform::file_manager_name()
                                );
                                mounted_drive = Some(drv);
                            }
                            Ok(None) => {
                                status_msg = "Mounted, but no mount point was returned.".into();
                            }
                            Err(e) => {
                                status_msg = format!("Mount error: {e}");
                            }
                        }
                    }
                    KeyCode::Char('u' | 'U') => {
                        match unmount_iso(image_path) {
                            Ok(()) => {
                                mounted_drive = None;
                                status_msg = "ISO unmounted.".into();
                            }
                            Err(e) => status_msg = format!("Unmount error: {e}"),
                        }
                    }
                    KeyCode::Enter => {
                        let mut ranges = Vec::new();
                        let mut names = Vec::new();
                        for (i, fh) in report.files.iter().enumerate() {
                            if selected[i] {
                                names.push(fh.file.path.clone());
                                for &(start, cnt) in &fh.file.extents {
                                    if cnt > 0 {
                                        ranges.push((start, start + cnt));
                                    }
                                }
                            }
                        }
                        if ranges.is_empty() {
                            status_msg =
                                "No files selected! Use [Space] or [M] first.".into();
                            continue;
                        }
                        // Always dismount before opening ISO for write!
                        let _ = unmount_iso(image_path);
                        return Ok(PickerAction::Rescue(normalize_ranges(ranges), names));
                    }
                    KeyCode::Char('q' | 'Q') | KeyCode::Esc => {
                        return Ok(PickerAction::Cancel);
                    }
                    _ => {}
                }
            }
        }
    }
}

fn visible_indices(report: &DamageReport, filter: PickerFilter) -> Vec<usize> {
    report
        .files
        .iter()
        .enumerate()
        .filter(|(_, fh)| match filter {
            PickerFilter::Damaged => fh.is_damaged(),
            PickerFilter::MediaOnly => {
                matches!(
                    fh.file.category,
                    FileCategory::Photo
                        | FileCategory::Video
                        | FileCategory::Encrypted
                        | FileCategory::Archive
                )
            }
            PickerFilter::All => true,
        })
        .map(|(i, _)| i)
        .collect()
}

fn selection_totals(report: &DamageReport, selected: &[bool]) -> (usize, u64) {
    let mut files = 0usize;
    let mut missing = 0u64;
    for (i, fh) in report.files.iter().enumerate() {
        if selected[i] {
            files += 1;
            missing += fh.missing_sectors;
        }
    }
    (files, missing)
}

#[allow(clippy::too_many_arguments)]
fn draw_picker(
    frame: &mut Frame<'_>,
    report: &DamageReport,
    visible: &[usize],
    selected: &[bool],
    list_state: &mut ListState,
    filter: PickerFilter,
    sel_files: usize,
    sel_missing: u64,
    mounted: Option<&str>,
    status_msg: &str,
) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(8),
            Constraint::Length(2),
            Constraint::Length(1),
        ])
        .split(frame.area());

    let mount_badge = mounted
        .map(|d| format!(" | MOUNTED: {d} "))
        .unwrap_or_default();
    let header = Paragraph::new(Line::from(vec![
        Span::styled(
            " DiscReaper Rescue Picker ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(format!(
            " {} | Filter: {} | Selected: {} files ({} missing sec){}",
            report.scan.volume_label,
            filter.label(),
            sel_files,
            sel_missing,
            mount_badge
        )),
    ]))
    .block(Block::default().borders(Borders::ALL));
    frame.render_widget(header, chunks[0]);

    let items: Vec<ListItem<'_>> = visible
        .iter()
        .map(|&idx| {
            let fh = &report.files[idx];
            let mark = if selected[idx] { "[x]" } else { "[ ]" };
            let color = if fh.is_damaged() {
                match fh.file.category {
                    FileCategory::Encrypted => Color::Magenta,
                    FileCategory::Photo | FileCategory::Video | FileCategory::Archive => Color::Red,
                    _ => Color::Yellow,
                }
            } else {
                Color::Green
            };
            let text = format!(
                "{mark} [{}] {:>6.2}%  missing:{:>6}  {:>9}  {}",
                fh.file.category.tag(),
                fh.health_pct,
                fh.missing_sectors,
                human_size(fh.file.size_bytes),
                fh.file.path
            );
            ListItem::new(Span::styled(text, Style::default().fg(color)))
        })
        .collect();

    let list = List::new(items)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(format!(" Files ({}) ", visible.len())),
        )
        .highlight_style(
            Style::default()
                .bg(Color::DarkGray)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("▶ ");
    frame.render_stateful_widget(list, chunks[1], list_state);

    let status_area = Rect {
        height: 2,
        ..chunks[2]
    };
    let status = Paragraph::new(status_msg.to_string()).block(Block::default().borders(Borders::TOP));
    frame.render_widget(status, status_area);

    let footer = Paragraph::new(
        " [Space] Toggle  [M] Damaged Media  [A] All Damaged  [F] Filter  [O] Mount+Open  [U] Unmount  [Enter] Rescue Selected  [Q] Cancel ",
    )
    .style(
        Style::default()
            .fg(Color::Black)
            .bg(Color::Gray)
            .add_modifier(Modifier::BOLD),
    );
    frame.render_widget(footer, chunks[3]);
}

fn human_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1} GiB", b / GB)
    } else if b >= MB {
        format!("{:.1} MiB", b / MB)
    } else if b >= KB {
        format!("{:.0} KiB", b / KB)
    } else {
        format!("{bytes} B")
    }
}
