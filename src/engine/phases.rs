use std::io::{Seek, SeekFrom, Write};

use crate::cd_ecc::verify_mode1_edc;
use crate::disc::{extract_cd_user_data_2048, DiscFamily};
use crate::engine::{
    format_speed_label, majority_vote_sector, LogLevel, Phase, ReadResult, RescueEngine,
    SPEED_CYCLE,
};
use crate::mapfile::{Extent, SectorState};
use crate::scsi::mmc::RAW_CD_SECTOR_SIZE;
use crate::scsi::{ScsiTransport, SenseClass};

impl<T: ScsiTransport> RescueEngine<T> {
    fn in_target(&self, lba: u64) -> bool {
        match &self.cfg.target_ranges {
            None => true,
            Some(ranges) => ranges.iter().any(|&(s, e)| lba >= s && lba < e),
        }
    }

    fn find_next_targeted_range(
        &self,
        states: &[SectorState],
        from_lba: u64,
        reverse: bool,
    ) -> Option<Extent> {
        let Some(ranges) = &self.cfg.target_ranges else {
            return self.map.find_next_range(states, from_lba, reverse);
        };
        if !reverse {
            let clamped = from_lba.min(self.map.total_sectors());
            for ext in self.map.extents() {
                if ext.end() <= clamped || !states.contains(&ext.state) {
                    continue;
                }
                let es = ext.start.max(clamped);
                let ee = ext.end();
                for &(rs, re) in ranges {
                    let s = es.max(rs);
                    let e = ee.min(re);
                    if e > s {
                        return Some(Extent {
                            start: s,
                            len: e - s,
                            state: ext.state,
                        });
                    }
                }
            }
            None
        } else {
            let clamped = from_lba.min(self.map.total_sectors());
            for ext in self.map.extents().iter().rev() {
                if ext.start >= clamped || !states.contains(&ext.state) {
                    continue;
                }
                let es = ext.start;
                let ee = ext.end().min(clamped);
                for &(rs, re) in ranges.iter().rev() {
                    let s = es.max(rs);
                    let e = ee.min(re);
                    if e > s {
                        return Some(Extent {
                            start: s,
                            len: e - s,
                            state: ext.state,
                        });
                    }
                }
            }
            None
        }
    }

    /// Priority-reads key filesystem headers so a fast ISO dump is immediately mountable/browsable.
    pub(super) fn ensure_metadata_readable(&mut self) {
        let total = self.map.total_sectors();
        let mut ranges = vec![(0u64, 32u64.min(total))];
        let ses = self.cfg.session_start_lba;
        if ses > 0 && ses + 16 < total {
            ranges.push((ses + 16, (ses + 32).min(total)));
        }
        if self.cfg.disc_family == DiscFamily::Dvd && 256 < total {
            ranges.push((256, 260u64.min(total)));
        }
        for (start, end) in ranges {
            for lba in start..end {
                if self.quit_requested {
                    return;
                }
                let st = self.map.count_states_in_range(lba, 1);
                if st.finished > 0 {
                    continue;
                }
                if let Ok(ReadResult::Good { c2_errors: 0 }) = self.read_sectors(lba, 1, false) {
                    self.write_image_chunk(lba, 1);
                    self.map.set_range(lba, 1, SectorState::Finished);
                }
            }
        }
    }

    pub(super) fn run_copy_phase(&mut self) {
        self.enter_phase(Phase::Copy);
        let chunk = self.cfg.chunk_sectors.max(1) as u64;
        let mut adaptive_skip = self.cfg.skip_sectors.max(1);
        let mut cursor = 0u64;
        let mut wrapped = false;

        while !self.quit_requested && !self.skip_phase_requested {
            self.poll_commands();
            if self.quit_requested || self.skip_phase_requested {
                break;
            }
            let Some(ext) = self
                .find_next_targeted_range(&[SectorState::Untried], cursor, self.reverse)
                .or_else(|| {
                    wrapped = true;
                    let restart = if self.reverse {
                        self.map.total_sectors()
                    } else {
                        0
                    };
                    self.find_next_targeted_range(&[SectorState::Untried], restart, self.reverse)
                })
            else {
                break;
            };

            let read_len = ext.len.min(chunk);
            let lba = if self.reverse {
                ext.end() - read_len
            } else {
                ext.start
            };
            self.current_lba = lba;

            match self.read_sectors(lba, read_len as u32, false) {
                Ok(ReadResult::Good { c2_errors: 0 }) => {
                    self.write_image_chunk(lba, read_len as usize);
                    self.map.set_range(lba, read_len, SectorState::Finished);
                    adaptive_skip = self.cfg.skip_sectors.max(1);
                    cursor = if self.reverse { lba } else { lba + read_len };
                }
                Ok(ReadResult::Good { c2_errors }) => {
                    self.c2_error_sectors += 1;
                    self.write_image_chunk(lba, read_len as usize);
                    if read_len == 1 {
                        self.map.set_range(lba, 1, SectorState::NonTrimmed);
                        self.log(
                            LogLevel::Warn,
                            format!("LBA {lba}: C2 errors ({c2_errors} bits) - queued for trim"),
                        );
                    } else {
                        self.map.set_range(lba, read_len, SectorState::NonTrimmed);
                    }
                    cursor = if self.reverse { lba } else { lba + read_len };
                }
                Err(e) => {
                    let cls = e.sense_class();
                    if cls == Some(SenseClass::LbaOutOfRange) {
                        if self.cfg.capacity_is_estimated && read_len == 1 && lba > 0 {
                            self.log(
                                LogLevel::Warn,
                                format!("LBA {lba} out of range - truncating estimated capacity"),
                            );
                            self.map.truncate_to(lba);
                            continue;
                        }
                        if read_len > 1 && self.cfg.capacity_is_estimated {
                            // Probe start of chunk 1 sector at a time to locate exact EOF.
                            self.probe_eof_in_chunk(lba, read_len);
                            continue;
                        }
                    }
                    if cls == Some(SenseClass::CssProtected) {
                        self.css_alerts += 1;
                        self.log(
                            LogLevel::Error,
                            format!("CSS/CPPM protected sector at LBA {lba}! [05/6F/03]"),
                        );
                    } else {
                        self.log_scsi_err(lba, &e);
                    }

                    if self.handle_transport_recovery(&e) {
                        continue;
                    }

                    self.map.set_range(lba, read_len, SectorState::NonTrimmed);
                    if !wrapped {
                        let jump = adaptive_skip;
                        cursor = if self.reverse {
                            lba.saturating_sub(jump)
                        } else {
                            (lba + read_len + jump).min(self.map.total_sectors())
                        };
                        adaptive_skip =
                            (adaptive_skip * 2).min(self.cfg.max_skip_sectors.max(chunk));
                    } else {
                        cursor = if self.reverse { lba } else { lba + read_len };
                    }
                }
            }
            self.maintenance_tick();
        }
    }

    fn probe_eof_in_chunk(&mut self, start_lba: u64, len: u64) {
        for off in 0..len {
            let lba = start_lba + off;
            match self.read_sectors(lba, 1, false) {
                Ok(ReadResult::Good { .. }) => {
                    self.write_image_chunk(lba, 1);
                    self.map.set_range(lba, 1, SectorState::Finished);
                }
                Err(e) if e.sense_class() == Some(SenseClass::LbaOutOfRange) => {
                    self.log(
                        LogLevel::Warn,
                        format!("Found actual end LBA at {lba} - truncating map"),
                    );
                    self.map.truncate_to(lba);
                    return;
                }
                Err(e) => {
                    self.log_scsi_err(lba, &e);
                    self.map.set_range(lba, 1, SectorState::NonTrimmed);
                }
            }
        }
    }

    pub(super) fn run_trim_phase(&mut self) {
        self.enter_phase(Phase::Trim);
        let mut cursor = 0u64;
        while !self.quit_requested && !self.skip_phase_requested {
            self.poll_commands();
            if self.quit_requested || self.skip_phase_requested {
                break;
            }
            let Some(ext) = self
                .find_next_targeted_range(&[SectorState::NonTrimmed], cursor, false)
                .or_else(|| {
                    self.find_next_targeted_range(&[SectorState::NonTrimmed], 0, false)
                })
            else {
                break;
            };

            let mut front = ext.start;
            let mut back = ext.end();

            // Trim forward from left edge until first failure
            while front < back && !self.quit_requested && !self.skip_phase_requested {
                self.poll_commands();
                self.current_lba = front;
                match self.read_sectors(front, 1, true) {
                    Ok(ReadResult::Good { c2_errors: 0 }) => {
                        self.write_image_chunk(front, 1);
                        self.map.set_range(front, 1, SectorState::Finished);
                        front += 1;
                    }
                    Ok(ReadResult::Good { .. }) => {
                        self.c2_error_sectors += 1;
                        self.write_image_chunk(front, 1);
                        self.map.set_range(front, 1, SectorState::NonScraped);
                        front += 1;
                        break;
                    }
                    Err(e) => {
                        self.log_scsi_err(front, &e);
                        if self.handle_transport_recovery(&e) {
                            continue;
                        }
                        self.map.set_range(front, 1, SectorState::NonScraped);
                        front += 1;
                        break;
                    }
                }
                self.maintenance_tick();
            }

            // Trim backward from right edge until first failure
            while back > front && !self.quit_requested && !self.skip_phase_requested {
                self.poll_commands();
                let lba = back - 1;
                self.current_lba = lba;
                match self.read_sectors(lba, 1, true) {
                    Ok(ReadResult::Good { c2_errors: 0 }) => {
                        self.write_image_chunk(lba, 1);
                        self.map.set_range(lba, 1, SectorState::Finished);
                        back -= 1;
                    }
                    Ok(ReadResult::Good { .. }) => {
                        self.c2_error_sectors += 1;
                        self.write_image_chunk(lba, 1);
                        self.map.set_range(lba, 1, SectorState::NonScraped);
                        back -= 1;
                        break;
                    }
                    Err(e) => {
                        self.log_scsi_err(lba, &e);
                        if self.handle_transport_recovery(&e) {
                            continue;
                        }
                        self.map.set_range(lba, 1, SectorState::NonScraped);
                        back -= 1;
                        break;
                    }
                }
                self.maintenance_tick();
            }

            if front < back {
                self.map
                    .set_range(front, back - front, SectorState::NonScraped);
            }
            cursor = back;
            self.maintenance_tick();
        }
    }

    pub(super) fn run_scrape_phase(&mut self) {
        self.enter_phase(Phase::Scrape);
        self.apply_speed(Some(4));
        let mut cursor = if self.reverse {
            self.map.total_sectors()
        } else {
            0
        };

        while !self.quit_requested && !self.skip_phase_requested {
            self.poll_commands();
            if self.quit_requested || self.skip_phase_requested {
                break;
            }
            let Some(ext) = self
                .find_next_targeted_range(&[SectorState::NonScraped], cursor, self.reverse)
                .or_else(|| {
                    let restart = if self.reverse {
                        self.map.total_sectors()
                    } else {
                        0
                    };
                    self.find_next_targeted_range(
                        &[SectorState::NonScraped],
                        restart,
                        self.reverse,
                    )
                })
            else {
                break;
            };

            let lba = if self.reverse {
                ext.end() - 1
            } else {
                ext.start
            };
            self.current_lba = lba;
            match self.read_sectors(lba, 1, true) {
                Ok(ReadResult::Good { c2_errors: 0 }) => {
                    self.consecutive_errors = 0;
                    self.write_image_chunk(lba, 1);
                    self.map.set_range(lba, 1, SectorState::Finished);
                    self.log(LogLevel::Ok, format!("Scrape recovered LBA {lba}!"));
                }
                Ok(ReadResult::Good { c2_errors }) => {
                    self.consecutive_errors += 1;
                    self.c2_error_sectors += 1;
                    self.write_image_chunk(lba, 1);
                    self.map.set_range(lba, 1, SectorState::Bad);
                    self.log(
                        LogLevel::Warn,
                        format!("Scrape LBA {lba}: {c2_errors} C2 errors -> sent to Hammer"),
                    );
                    self.thermal_cooldown_if_needed();
                }
                Err(e) => {
                    self.consecutive_errors += 1;
                    self.log_scsi_err(lba, &e);
                    if self.handle_transport_recovery(&e) {
                        continue;
                    }
                    self.map.set_range(lba, 1, SectorState::Bad);
                    self.thermal_cooldown_if_needed();
                }
            }
            cursor = if self.reverse { lba } else { lba + 1 };
            self.maintenance_tick();
        }
    }

    pub(super) fn run_hammer_phase(&mut self) {
        let has_targeted_bad = self.map.extents().iter().any(|ext| {
            ext.state == SectorState::Bad && (ext.start..ext.end()).any(|l| self.in_target(l))
        });
        if !has_targeted_bad {
            return;
        }
        self.enter_phase(Phase::Hammer);
        let mut pass: u32 = 0;
        let mut stale_passes: u32 = 0;
        let mut recalibrated_in_streak = false;

        while !self.quit_requested && !self.skip_phase_requested {
            if !self.cfg.infinite && pass >= self.cfg.retries {
                break;
            }
            if let Some(max_stale) = self.cfg.stop_after_stale {
                if stale_passes >= max_stale {
                    self.log(
                        LogLevel::Info,
                        format!(
                            "Smart stop: {stale_passes} consecutive passes with no newly recovered sectors."
                        ),
                    );
                    break;
                }
            }

            let mut targets: Vec<u64> = Vec::new();
            for ext in self.map.extents() {
                if ext.state == SectorState::Bad {
                    for lba in ext.start..ext.end() {
                        if self.in_target(lba) {
                            targets.push(lba);
                        }
                    }
                }
            }
            if targets.is_empty() {
                self.log(LogLevel::Ok, "All selected bad sectors recovered in Hammer!");
                break;
            }

            pass += 1;
            self.map.meta.pass_count = self.map.meta.pass_count.max(pass);
            self.reverse = pass % 2 == 0;
            let spd = self
                .winning_speed
                .unwrap_or_else(|| SPEED_CYCLE[((pass - 1) as usize) % SPEED_CYCLE.len()]);
            self.apply_speed(spd);
            self.log(
                LogLevel::Info,
                format!(
                    "Hammer pass {pass}{} | dir={} | speed={}",
                    if self.cfg.infinite {
                        " (inf)".into()
                    } else {
                        format!("/{}", self.cfg.retries)
                    },
                    if self.reverse { "REVERSE" } else { "FORWARD" },
                    format_speed_label(spd)
                ),
            );

            if self.reverse {
                targets.reverse();
            }

            let mut recovered_in_pass = 0u64;
            for lba in targets {
                self.poll_commands();
                if self.quit_requested || self.skip_phase_requested {
                    break;
                }
                self.current_lba = lba;
                self.perform_laser_reseek(lba);

                if self.hammer_sector(lba, pass, spd) {
                    recovered_in_pass += 1;
                }
                self.maintenance_tick();
            }

            if recovered_in_pass > 0 {
                stale_passes = 0;
                recalibrated_in_streak = false;
            } else {
                stale_passes += 1;
                if !recalibrated_in_streak && !self.quit_requested && !self.skip_phase_requested {
                    self.recalibrate_drive_laser();
                    recalibrated_in_streak = true;
                }
            }
            self.save_map_now();
        }
    }

    fn hammer_sector(&mut self, lba: u64, pass: u32, base_speed: Option<u16>) -> bool {
        let mut sweep: Vec<Option<u16>> = Vec::with_capacity(SPEED_CYCLE.len());
        sweep.push(base_speed);
        if self.cfg.per_sector_speed_sweep {
            if let Some(win) = self.winning_speed {
                if win != base_speed {
                    sweep.push(win);
                }
            }
            for &s in &SPEED_CYCLE {
                if !sweep.contains(&s) {
                    sweep.push(s);
                }
            }
        }

        for (idx, &spd) in sweep.iter().enumerate() {
            if idx > 0 {
                self.poll_commands();
                if self.quit_requested || self.skip_phase_requested {
                    return false;
                }
                self.perform_laser_reseek(lba);
                self.apply_speed(spd);
            }
            if self.cfg.mode.includes_c2() {
                if self.hammer_single_c2(lba, spd) {
                    return true;
                }
            } else {
                match self.read_sectors(lba, 1, true) {
                    Ok(ReadResult::Good { .. }) => {
                        self.consecutive_errors = 0;
                        self.write_image_chunk(lba, 1);
                        self.map.set_range(lba, 1, SectorState::Finished);
                        self.winning_speed = Some(spd);
                        self.log(
                            LogLevel::Ok,
                            format!(
                                "HAMMER RECOVERY! LBA {lba} (pass {pass}) at {} (saved as sweet-spot)",
                                format_speed_label(spd)
                            ),
                        );
                        return true;
                    }
                    Err(e) => {
                        self.consecutive_errors += 1;
                        self.log_scsi_err(lba, &e);
                        let _ = self.handle_transport_recovery(&e);
                        self.thermal_cooldown_if_needed();
                    }
                }
            }
        }
        false
    }

    fn hammer_single_c2(&mut self, lba: u64, spd: Option<u16>) -> bool {
        let votes = self.cfg.c2_votes.max(1);
        let mut samples: Vec<(usize, Vec<u8>)> = Vec::with_capacity(votes);

        for _ in 0..votes {
            match self.read_sectors(lba, 1, true) {
                Ok(ReadResult::Good { c2_errors: 0 }) => {
                    self.write_image_chunk(lba, 1);
                    self.map.set_range(lba, 1, SectorState::Finished);
                    self.winning_speed = Some(spd);
                    self.log(
                        LogLevel::Ok,
                        format!(
                            "HAMMER C2-CLEAN! LBA {lba} at {} (saved as sweet-spot)",
                            format_speed_label(spd)
                        ),
                    );
                    return true;
                }
                Ok(ReadResult::Good { c2_errors }) => {
                    let data = self.io_buf[..RAW_CD_SECTOR_SIZE].to_vec();
                    samples.push((c2_errors, data));
                }
                Err(e) => {
                    self.log_scsi_err(lba, &e);
                    let _ = self.handle_transport_recovery(&e);
                }
            }
        }

        if samples.is_empty() {
            return false;
        }
        samples.sort_by_key(|(c2, _)| *c2);
        let voted = majority_vote_sector(&samples);
        self.io_buf[..RAW_CD_SECTOR_SIZE].copy_from_slice(&voted);
        self.write_image_chunk(lba, 1);
        if verify_mode1_edc(&voted) {
            self.consecutive_errors = 0;
            self.map.set_range(lba, 1, SectorState::Finished);
            self.winning_speed = Some(spd);
            self.log(
                LogLevel::Ok,
                format!(
                    "HAMMER EDC-VERIFIED! LBA {lba} reconstructed 100% clean via majority-vote + CRC-32"
                ),
            );
            return true;
        }
        self.c2_error_sectors += 1;
        self.log(
            LogLevel::Warn,
            format!(
                "LBA {lba}: C2 majority vote ({} samples, best={} C2 bits) - written, kept as '-'",
                samples.len(),
                samples[0].0
            ),
        );
        false
    }

    pub(super) fn run_raw_salvage_phase(&mut self) {
        if self.map.stats().bad == 0 {
            return;
        }
        self.enter_phase(Phase::RawSalvage);
        let mut targets: Vec<u64> = Vec::new();
        for ext in self.map.extents() {
            if ext.state == SectorState::Bad {
                for lba in ext.start..ext.end() {
                    if self.in_target(lba) {
                        targets.push(lba);
                    }
                }
            }
        }

        let mut raw_buf = vec![0u8; RAW_CD_SECTOR_SIZE];
        for lba in targets {
            self.poll_commands();
            if self.quit_requested || self.skip_phase_requested {
                break;
            }
            self.current_lba = lba;
            match self.drive.read_cd_raw(lba as u32, 1, false, &mut raw_buf, 30) {
                Ok(n) if n >= RAW_CD_SECTOR_SIZE => {
                    if let Some(payload) = extract_cd_user_data_2048(&raw_buf) {
                        let off = lba * self.cfg.mode.image_sector_size() as u64;
                        if self.image.seek(SeekFrom::Start(off)).is_ok()
                            && self.image.write_all(payload).is_ok()
                        {
                            self.salvage_writes += 1;
                            self.log(
                                LogLevel::Warn,
                                format!("RAW salvage wrote best-effort 2048B for LBA {lba} (kept as '-')"),
                            );
                        }
                    }
                }
                Ok(_) => {}
                Err(e) => {
                    self.log_scsi_err(lba, &e);
                    let _ = self.handle_transport_recovery(&e);
                }
            }
            self.maintenance_tick();
        }
    }
}
