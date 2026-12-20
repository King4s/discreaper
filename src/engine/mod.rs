mod phases;

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::disc::{wait_until_ready, DiscFamily, ReadMode};
use crate::mapfile::{HeatmapBucket, MapStats, SectorMap};
use crate::scsi::mmc::{MmcDrive, C2_POINTER_SIZE, RAW_CD_SECTOR_SIZE};
use crate::scsi::{ScsiError, ScsiTransport, SenseClass};

const SPEED_CYCLE: [Option<u16>; 6] = [Some(4), Some(2), Some(8), Some(1), Some(16), None]; // None = max
const MAX_LOG_LINES: usize = 200;
const HEATMAP_BUCKETS: usize = 1600;
const MAP_SAVE_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Copy,
    Trim,
    Scrape,
    Hammer,
    RawSalvage,
    Done,
}

impl Phase {
    pub fn name(self) -> &'static str {
        match self {
            Self::Copy => "FASE 1: COPY",
            Self::Trim => "FASE 2: TRIM",
            Self::Scrape => "FASE 3: SCRAPE",
            Self::Hammer => "FASE 4: HAMMER",
            Self::RawSalvage => "FASE 5: RAW SALVAGE",
            Self::Done => "FÆRDIG",
        }
    }

    pub fn map_char(self) -> char {
        match self {
            Self::Copy => '?',
            Self::Trim => '*',
            Self::Scrape => '/',
            Self::Hammer | Self::RawSalvage => '-',
            Self::Done => '+',
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Ok,
    Warn,
    Error,
}

#[derive(Debug, Clone)]
pub struct LogEntry {
    pub elapsed_secs: u64,
    pub level: LogLevel,
    pub message: String,
}

#[derive(Debug, Clone)]
pub enum EngineCommand {
    PauseToggle,
    CycleSpeed,
    FlipDirection,
    NextPhase,
    ForceReseek,
    RecalibrateLaser,
    EjectToggle,
    Quit,
}

#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub drive_path: String,
    pub drive_model: String,
    pub disc_profile_name: String,
    pub disc_family: DiscFamily,
    pub mode: ReadMode,
    pub image_path: PathBuf,
    pub map_path: PathBuf,
    pub fingerprint: String,
    pub session_start_lba: u64,
    pub chunk_sectors: u32,
    pub skip_sectors: u64,
    pub max_skip_sectors: u64,
    pub retries: u32,
    pub infinite: bool,
    pub reseek_distance: u64,
    pub c2_votes: usize,
    pub salvage_raw: bool,
    pub initial_speed_mult: Option<u16>,
    pub capacity_is_estimated: bool,
    pub tune_error_recovery: bool,
    pub fast_only: bool,
    pub stop_after_stale: Option<u32>,
    pub per_sector_speed_sweep: bool,
    pub target_ranges: Option<Vec<(u64, u64)>>,
    pub outer_first: bool,
    pub thermal_cooldown_secs: u64,
}

#[derive(Debug, Clone)]
pub struct EngineSnapshot {
    pub drive_path: String,
    pub drive_model: String,
    pub disc_profile_name: String,
    pub mode_label: String,
    pub phase: Phase,
    pub stats: MapStats,
    pub current_lba: u64,
    pub reverse: bool,
    pub paused: bool,
    pub finished: bool,
    pub speed_label: String,
    pub pass_count: u32,
    pub elapsed_secs: u64,
    pub instant_mb_s: f64,
    pub avg_mb_s: f64,
    pub eta_secs: Option<u64>,
    pub c2_error_sectors: u64,
    pub css_alerts: u64,
    pub usb_resets: u64,
    pub salvage_writes: u64,
    pub last_error: Option<String>,
    pub heatmap: Vec<HeatmapBucket>,
    pub logs: VecDeque<LogEntry>,
    pub sector_size: u64,
    pub status_banner: Option<String>,
}

impl EngineSnapshot {
    pub fn new(cfg: &EngineConfig, stats: MapStats) -> Self {
        Self {
            drive_path: cfg.drive_path.clone(),
            drive_model: cfg.drive_model.clone(),
            disc_profile_name: cfg.disc_profile_name.clone(),
            mode_label: cfg.mode.label().to_string(),
            phase: Phase::Copy,
            stats,
            current_lba: 0,
            reverse: false,
            paused: false,
            finished: false,
            speed_label: format_speed_label(cfg.initial_speed_mult),
            pass_count: 0,
            elapsed_secs: 0,
            instant_mb_s: 0.0,
            avg_mb_s: 0.0,
            eta_secs: None,
            c2_error_sectors: 0,
            css_alerts: 0,
            usb_resets: 0,
            salvage_writes: 0,
            last_error: None,
            heatmap: Vec::new(),
            logs: VecDeque::with_capacity(MAX_LOG_LINES),
            sector_size: cfg.mode.image_sector_size() as u64,
            status_banner: None,
        }
    }
}

pub fn format_speed_label(mult: Option<u16>) -> String {
    match mult {
        Some(m) => format!("{m}x"),
        None => "MAX".to_string(),
    }
}

/// Core multi-phase optical disc recovery engine.
pub struct RescueEngine<T: ScsiTransport> {
    drive: MmcDrive<T>,
    cfg: EngineConfig,
    map: SectorMap,
    image: File,
    snapshot: Arc<Mutex<EngineSnapshot>>,
    cmd_rx: Receiver<EngineCommand>,
    started_at: Instant,
    last_save: Instant,
    last_snap: Instant,
    last_speed_tick: Instant,
    bytes_this_session: u64,
    bytes_since_tick: u64,
    instant_mb_s: f64,
    phase: Phase,
    current_lba: u64,
    reverse: bool,
    paused: bool,
    quit_requested: bool,
    skip_phase_requested: bool,
    force_reseek_requested: bool,
    speed_idx: usize,
    current_speed: Option<u16>,
    winning_speed: Option<Option<u16>>,
    consecutive_errors: u32,
    c2_error_sectors: u64,
    css_alerts: u64,
    usb_resets: u64,
    salvage_writes: u64,
    last_error: Option<String>,
    status_banner: Option<String>,
    io_buf: Vec<u8>,
}

impl<T: ScsiTransport> RescueEngine<T> {
    pub fn new(
        drive: MmcDrive<T>,
        cfg: EngineConfig,
        map: SectorMap,
        snapshot: Arc<Mutex<EngineSnapshot>>,
        cmd_rx: Receiver<EngineCommand>,
    ) -> io::Result<Self> {
        if let Some(parent) = cfg.image_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let image = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&cfg.image_path)?;

        let initial_reverse = cfg.outer_first;
        let max_buf = (cfg.chunk_sectors.max(1) as usize) * cfg.mode.wire_sector_size();
        let now = Instant::now();
        let mut engine = Self {
            drive,
            current_speed: cfg.initial_speed_mult,
            cfg,
            map,
            image,
            snapshot,
            cmd_rx,
            started_at: now,
            last_save: now,
            last_snap: now,
            last_speed_tick: now,
            bytes_this_session: 0,
            bytes_since_tick: 0,
            instant_mb_s: 0.0,
            phase: Phase::Copy,
            current_lba: 0,
            reverse: initial_reverse,
            paused: false,
            quit_requested: false,
            skip_phase_requested: false,
            force_reseek_requested: false,
            speed_idx: 0,
            winning_speed: None,
            consecutive_errors: 0,
            c2_error_sectors: 0,
            css_alerts: 0,
            usb_resets: 0,
            salvage_writes: 0,
            last_error: None,
            status_banner: None,
            io_buf: vec![0u8; max_buf],
        };
        engine.map.meta.mode = engine.cfg.mode.label().to_string();
        engine.map.meta.drive_model = engine.cfg.drive_model.clone();
        if !engine.cfg.fingerprint.is_empty() {
            engine.map.meta.fingerprint = engine.cfg.fingerprint.clone();
        }
        Ok(engine)
    }

    pub fn run(&mut self) {
        self.log(
            LogLevel::Info,
            format!(
                "Starter redning: {} ({}) | tilstand={} | {} sektorer",
                self.cfg.drive_path,
                self.cfg.disc_profile_name,
                self.cfg.mode.label(),
                self.map.total_sectors()
            ),
        );

        if self.cfg.tune_error_recovery {
            match self.drive.set_error_recovery(0, true, false) {
                Ok(true) => self.log(LogLevel::Info, "Error recovery page (0x01) justeret (TB=1, retries=0)"),
                Ok(false) => self.log(LogLevel::Info, "Drevet afviste mode page 0x01 — fortsætter med standard"),
                Err(e) => self.log(LogLevel::Warn, format!("Mode page 0x01 fejl: {e}")),
            }
        }

        if let Some(mult) = self.current_speed {
            self.apply_speed(Some(mult));
        }
        self.publish_snapshot(true);

        if self.cfg.fast_only && !self.quit_requested {
            self.ensure_metadata_readable();
        }
        if !self.quit_requested {
            self.run_copy_phase();
        }
        if !self.cfg.fast_only {
            if !self.quit_requested {
                self.run_trim_phase();
            }
            if !self.quit_requested {
                self.run_scrape_phase();
            }
            if !self.quit_requested {
                self.run_hammer_phase();
            }
            if !self.quit_requested && self.cfg.salvage_raw && !self.cfg.mode.is_raw_cd() {
                self.run_raw_salvage_phase();
            }
        } else if !self.quit_requested {
            self.log(
                LogLevel::Info,
                "Fast-dump færdig — sprængte Trim/Scrape/Hammer over (klar til mount/gennemsyn).",
            );
        }

        if !self.quit_requested {
            self.phase = Phase::Done;
            let st = self.map.stats();
            self.log(
                LogLevel::Ok,
                format!(
                    "Færdig! Gendannet {:.2}% ({}/{}) — dårlige: {}",
                    st.recovered_pct(),
                    st.finished,
                    st.total,
                    st.bad
                ),
            );
        } else {
            self.log(LogLevel::Warn, "Afbrudt af bruger — progress gemt i mapfile.");
        }

        let _ = self.image.flush();
        self.save_map_now();
        self.publish_snapshot(true);
        if let Ok(mut snap) = self.snapshot.lock() {
            snap.finished = true;
        }
    }
    fn perform_laser_reseek(&mut self, target_lba: u64) {
        let Some(anchor) = self.map.find_anchor_good(target_lba, self.cfg.reseek_distance) else {
            return;
        };
        let mut scratch = vec![0u8; self.cfg.mode.wire_sector_size()];
        let _ = match self.cfg.mode {
            ReadMode::Data2048 => {
                self.drive
                    .read_data_sectors(anchor as u32, 1, true, &mut scratch, 10)
            }
            ReadMode::RawCd2352 => {
                self.drive
                    .read_cd_raw(anchor as u32, 1, false, &mut scratch, 10)
            }
            ReadMode::RawCd2352C2 => {
                self.drive
                    .read_cd_raw(anchor as u32, 1, true, &mut scratch, 10)
            }
        };
    }

    fn read_sectors(&mut self, lba: u64, blocks: u32, fua: bool) -> Result<ReadResult, ScsiError> {
        let wire = self.cfg.mode.wire_sector_size();
        let needed = blocks as usize * wire;
        if self.io_buf.len() < needed {
            self.io_buf.resize(needed, 0);
        }
        let slice = &mut self.io_buf[..needed];
        match self.cfg.mode {
            ReadMode::Data2048 => {
                self.drive
                    .read_data_sectors(lba as u32, blocks, fua, slice, 30)?;
                Ok(ReadResult::Good { c2_errors: 0 })
            }
            ReadMode::RawCd2352 => {
                self.drive
                    .read_cd_raw(lba as u32, blocks, false, slice, 30)?;
                Ok(ReadResult::Good { c2_errors: 0 })
            }
            ReadMode::RawCd2352C2 => {
                self.drive
                    .read_cd_raw(lba as u32, blocks, true, slice, 30)?;
                let mut c2_total = 0usize;
                for i in 0..blocks as usize {
                    let c2_start = i * wire + RAW_CD_SECTOR_SIZE;
                    let c2_slice = &slice[c2_start..c2_start + C2_POINTER_SIZE];
                    c2_total += count_c2_errors(c2_slice);
                }
                Ok(ReadResult::Good {
                    c2_errors: c2_total,
                })
            }
        }
    }

    fn write_image_chunk(&mut self, start_lba: u64, blocks: usize) {
        let img_ss = self.cfg.mode.image_sector_size();
        let wire_ss = self.cfg.mode.wire_sector_size();
        let offset = start_lba * img_ss as u64;
        if let Err(e) = self.image.seek(SeekFrom::Start(offset)) {
            self.log(LogLevel::Error, format!("Seek-fejl ved LBA {start_lba}: {e}"));
            return;
        }
        let res = if img_ss == wire_ss {
            self.image.write_all(&self.io_buf[..blocks * img_ss])
        } else {
            let mut tmp = Vec::with_capacity(blocks * img_ss);
            for i in 0..blocks {
                let s = i * wire_ss;
                tmp.extend_from_slice(&self.io_buf[s..s + img_ss]);
            }
            self.image.write_all(&tmp)
        };
        if let Err(e) = res {
            self.log(LogLevel::Error, format!("Skrive-fejl ved LBA {start_lba}: {e}"));
            return;
        }
        let bytes = (blocks * img_ss) as u64;
        self.bytes_this_session += bytes;
        self.bytes_since_tick += bytes;
    }

    fn handle_transport_recovery(&mut self, err: &ScsiError) -> bool {
        if !err.needs_reopen() && err.sense_class() != Some(SenseClass::UnitAttention) {
            return false;
        }
        self.usb_resets += 1;
        self.status_banner = Some("USB/drev reset — genåbner forbindelse...".into());
        self.log(
            LogLevel::Warn,
            format!("Transport/reset fejl ({err}) — genåbner {}", self.cfg.drive_path),
        );
        self.publish_snapshot(true);

        for attempt in 1..=5 {
            thread::sleep(Duration::from_millis(500 * attempt));
            if self.drive.reopen().is_ok() {
                if wait_until_ready(&mut self.drive, Duration::from_secs(10)).is_ok() {
                    let spd = self.current_speed;
                    self.apply_speed(spd);
                    self.status_banner = None;
                    self.log(LogLevel::Ok, "Drevforbindelse genoprettet!");
                    return true;
                }
            }
        }
        self.status_banner = None;
        false
    }

    fn apply_speed(&mut self, mult: Option<u16>) {
        self.current_speed = mult;
        let kbps = mult.map(|m| self.cfg.disc_family.speed_1x_kbps().saturating_mul(m));
        self.drive.set_read_speed_both(kbps);
    }

    fn thermal_cooldown_if_needed(&mut self) {
        if self.cfg.thermal_cooldown_secs == 0 || self.consecutive_errors < 12 {
            return;
        }
        self.consecutive_errors = 0;
        let secs = self.cfg.thermal_cooldown_secs;
        self.status_banner = Some(format!("Termisk kølepause ({secs}s)..."));
        self.log(
            LogLevel::Warn,
            format!("Termisk kølepause ({secs}s) + laser-kalibrering efter 12 fejl i træk..."),
        );
        self.publish_snapshot(true);
        let _ = self.drive.recalibrate_laser();
        let deadline = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < deadline && !self.quit_requested {
            self.poll_commands();
            thread::sleep(Duration::from_millis(200));
        }
        let _ = wait_until_ready(&mut self.drive, Duration::from_secs(12));
        self.apply_speed(self.current_speed);
        self.status_banner = None;
    }

    fn recalibrate_drive_laser(&mut self) {
        self.status_banner = Some("Kalibrerer laser (spin down/up)...".into());
        self.log(
            LogLevel::Info,
            "Genkalibrerer laser/servo (spin down → spin up) for gammelt/ridset medie...",
        );
        self.publish_snapshot(true);
        match self.drive.recalibrate_laser() {
            Ok(()) => {
                let _ = wait_until_ready(&mut self.drive, Duration::from_secs(12));
                self.apply_speed(self.current_speed);
                self.log(LogLevel::Ok, "Laser genkalibreret!");
            }
            Err(e) => {
                self.log(LogLevel::Warn, format!("Laser-kalibrering fejlede: {e}"));
            }
        }
        self.status_banner = None;
    }

    fn enter_phase(&mut self, phase: Phase) {
        self.phase = phase;
        self.skip_phase_requested = false;
        self.map.meta.current_phase = phase.map_char();
        self.save_map_now();
        self.log(LogLevel::Info, format!("Skifter til {}", phase.name()));
        self.publish_snapshot(true);
    }

    fn poll_commands(&mut self) {
        while let Ok(cmd) = self.cmd_rx.try_recv() {
            match cmd {
                EngineCommand::PauseToggle => {
                    self.paused = !self.paused;
                    if self.paused {
                        self.save_map_now();
                        self.log(LogLevel::Info, "Sat på pause (mapfile gemt).");
                    } else {
                        self.log(LogLevel::Info, "Genoptaget.");
                    }
                    self.publish_snapshot(true);
                }
                EngineCommand::CycleSpeed => {
                    self.speed_idx = (self.speed_idx + 1) % SPEED_CYCLE.len();
                    let next = SPEED_CYCLE[self.speed_idx];
                    self.apply_speed(next);
                    self.log(
                        LogLevel::Info,
                        format!("Hastighed sat til {}", format_speed_label(next)),
                    );
                }
                EngineCommand::FlipDirection => {
                    self.reverse = !self.reverse;
                    self.log(
                        LogLevel::Info,
                        format!(
                            "Læseretning skiftet til {}",
                            if self.reverse { "BAGLÆNS" } else { "FORLÆNS" }
                        ),
                    );
                }
                EngineCommand::NextPhase => {
                    self.skip_phase_requested = true;
                    self.log(LogLevel::Warn, "Bruger sprang til næste fase.");
                }
                EngineCommand::ForceReseek => {
                    self.force_reseek_requested = true;
                    self.perform_laser_reseek(self.current_lba);
                    self.log(LogLevel::Info, "Manuel laser re-seek udført.");
                }
                EngineCommand::RecalibrateLaser => {
                    self.recalibrate_drive_laser();
                }
                EngineCommand::EjectToggle => {
                    let res = self.drive.start_stop_unit(true);
                    match res {
                        Ok(()) => self.log(LogLevel::Warn, "Skuffe skubbet ud."),
                        Err(e) => self.log(LogLevel::Error, format!("Eject fejlede: {e}")),
                    }
                }
                EngineCommand::Quit => {
                    self.quit_requested = true;
                    self.paused = false;
                }
            }
        }

        while self.paused && !self.quit_requested {
            thread::sleep(Duration::from_millis(80));
            self.poll_commands();
        }
    }

    fn maintenance_tick(&mut self) {
        if self.force_reseek_requested {
            self.force_reseek_requested = false;
        }
        let now = Instant::now();
        let dt = now.duration_since(self.last_speed_tick).as_secs_f64();
        if dt >= 0.5 {
            self.instant_mb_s = (self.bytes_since_tick as f64 / (1024.0 * 1024.0)) / dt;
            self.bytes_since_tick = 0;
            self.last_speed_tick = now;
        }
        if now.duration_since(self.last_save) >= MAP_SAVE_INTERVAL {
            self.save_map_now();
        }
        if now.duration_since(self.last_snap) >= Duration::from_millis(120) {
            self.publish_snapshot(false);
        }
    }

    fn save_map_now(&mut self) {
        self.map.meta.current_pos_lba = self.current_lba;
        self.map.meta.current_phase = self.phase.map_char();
        if let Err(e) = self.map.save_atomic(&self.cfg.map_path) {
            self.log(LogLevel::Error, format!("Kunne ikke gemme mapfile: {e}"));
        }
        self.last_save = Instant::now();
    }

    fn log_scsi_err(&mut self, lba: u64, err: &ScsiError) {
        let msg = format!("LBA {lba}: {err}");
        self.last_error = Some(msg.clone());
        self.log(LogLevel::Error, msg);
    }

    fn log(&mut self, level: LogLevel, message: impl Into<String>) {
        let entry = LogEntry {
            elapsed_secs: self.started_at.elapsed().as_secs(),
            level,
            message: message.into(),
        };
        if let Ok(mut snap) = self.snapshot.lock() {
            if snap.logs.len() >= MAX_LOG_LINES {
                snap.logs.pop_front();
            }
            snap.logs.push_back(entry);
        }
    }

    fn publish_snapshot(&mut self, force_heatmap: bool) {
        let stats = self.map.stats();
        let elapsed = self.started_at.elapsed().as_secs_f64().max(0.001);
        let avg_mb_s = (self.bytes_this_session as f64 / (1024.0 * 1024.0)) / elapsed;
        let rem_bytes = stats.remaining_for_recovery() * self.cfg.mode.image_sector_size() as u64;
        let eta_secs = if avg_mb_s > 0.01 && rem_bytes > 0 {
            Some(((rem_bytes as f64 / (1024.0 * 1024.0)) / avg_mb_s) as u64)
        } else {
            None
        };
        let heatmap = if force_heatmap || self.last_snap.elapsed() >= Duration::from_millis(200) {
            Some(self.map.heatmap(HEATMAP_BUCKETS))
        } else {
            None
        };
        self.last_snap = Instant::now();

        if let Ok(mut snap) = self.snapshot.lock() {
            snap.phase = self.phase;
            snap.stats = stats;
            snap.current_lba = self.current_lba;
            snap.reverse = self.reverse;
            snap.paused = self.paused;
            snap.speed_label = format_speed_label(self.current_speed);
            snap.pass_count = self.map.meta.pass_count;
            snap.elapsed_secs = elapsed as u64;
            snap.instant_mb_s = self.instant_mb_s;
            snap.avg_mb_s = avg_mb_s;
            snap.eta_secs = eta_secs;
            snap.c2_error_sectors = self.c2_error_sectors;
            snap.css_alerts = self.css_alerts;
            snap.usb_resets = self.usb_resets;
            snap.salvage_writes = self.salvage_writes;
            snap.last_error = self.last_error.clone();
            snap.status_banner = self.status_banner.clone();
            if let Some(h) = heatmap {
                snap.heatmap = h;
            }
        }
    }
}

enum ReadResult {
    Good { c2_errors: usize },
}

pub fn count_c2_errors(c2_bits: &[u8]) -> usize {
    c2_bits.iter().map(|b| b.count_ones() as usize).sum()
}

/// Byte-wise majority vote across multiple raw CD sector reads (falls back to lowest-C2 sample).
pub fn majority_vote_sector(samples: &[(usize, Vec<u8>)]) -> Vec<u8> {
    let best = &samples[0].1;
    if samples.len() < 3 {
        return best.clone();
    }
    let len = best.len();
    let mut out = vec![0u8; len];
    let mut counts: Vec<(u8, usize)> = Vec::with_capacity(samples.len());
    for i in 0..len {
        counts.clear();
        for (_, buf) in samples {
            let b = buf[i];
            if let Some(entry) = counts.iter_mut().find(|(v, _)| *v == b) {
                entry.1 += 1;
            } else {
                counts.push((b, 1));
            }
        }
        counts.sort_by(|a, b| b.1.cmp(&a.1));
        out[i] = if counts[0].1 >= 2 {
            counts[0].0
        } else {
            best[i]
        };
    }
    out
}

#[cfg(test)]
mod tests;
