use std::io::{Seek, SeekFrom, Write};

use crate::disc::extract_cd_user_data_2048;
use crate::engine::{format_speed_label, majority_vote_sector, LogLevel, Phase, ReadResult, RescueEngine, SPEED_CYCLE};
use crate::mapfile::SectorState;
use crate::scsi::mmc::RAW_CD_SECTOR_SIZE;
use crate::scsi::{ScsiTransport, SenseClass};

impl<T: ScsiTransport> RescueEngine<T> {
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
                .map
                .find_next_range(&[SectorState::Untried], cursor, self.reverse)
                .or_else(|| {
                    wrapped = true;
                    let restart = if self.reverse {
                        self.map.total_sectors()
                    } else {
                        0
                    };
                    self.map
                        .find_next_range(&[SectorState::Untried], restart, self.reverse)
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
                            format!("LBA {lba}: C2-fejl ({c2_errors} bits) — markeret til trim"),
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
                                format!("LBA {lba} uden for disk — beskærer estimeret størrelse"),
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
                            format!("CSS/CPPM beskyttet sektor ved LBA {lba}! [05/6F/03]"),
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
                        format!("Fandt faktisk slut-LBA ved {lba} — beskærer kort"),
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
                .map
                .find_next_range(&[SectorState::NonTrimmed], cursor, false)
                .or_else(|| {
                    self.map
                        .find_next_range(&[SectorState::NonTrimmed], 0, false)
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
                .map
                .find_next_range(&[SectorState::NonScraped], cursor, self.reverse)
                .or_else(|| {
                    let restart = if self.reverse {
                        self.map.total_sectors()
                    } else {
                        0
                    };
                    self.map
                        .find_next_range(&[SectorState::NonScraped], restart, self.reverse)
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
                    self.write_image_chunk(lba, 1);
                    self.map.set_range(lba, 1, SectorState::Finished);
                    self.log(LogLevel::Ok, format!("Scrape reddede LBA {lba}!"));
                }
                Ok(ReadResult::Good { c2_errors }) => {
                    self.c2_error_sectors += 1;
                    self.write_image_chunk(lba, 1);
                    self.map.set_range(lba, 1, SectorState::Bad);
                    self.log(
                        LogLevel::Warn,
                        format!("Scrape LBA {lba}: {c2_errors} C2-fejl → til Hammer"),
                    );
                }
                Err(e) => {
                    self.log_scsi_err(lba, &e);
                    if self.handle_transport_recovery(&e) {
                        continue;
                    }
                    self.map.set_range(lba, 1, SectorState::Bad);
                }
            }
            cursor = if self.reverse { lba } else { lba + 1 };
            self.maintenance_tick();
        }
    }

    pub(super) fn run_hammer_phase(&mut self) {
        if self.map.stats().bad == 0 {
            return;
        }
        self.enter_phase(Phase::Hammer);
        let mut pass: u32 = 0;

        while !self.quit_requested && !self.skip_phase_requested {
            if !self.cfg.infinite && pass >= self.cfg.retries {
                break;
            }
            if self.map.stats().bad == 0 {
                self.log(LogLevel::Ok, "Alle dårlige sektorer reddet i Hammer!");
                break;
            }

            pass += 1;
            self.map.meta.pass_count = self.map.meta.pass_count.max(pass);
            self.reverse = pass % 2 == 0;
            let spd = SPEED_CYCLE[((pass - 1) as usize) % SPEED_CYCLE.len()];
            self.apply_speed(spd);
            self.log(
                LogLevel::Info,
                format!(
                    "Hammer runde {pass}{} | retning={} | fart={}",
                    if self.cfg.infinite {
                        " (∞)".into()
                    } else {
                        format!("/{}", self.cfg.retries)
                    },
                    if self.reverse { "BAGLÆNS" } else { "FORLÆNS" },
                    format_speed_label(spd)
                ),
            );

            // Track visited LBAs in this pass by collecting current bad extents snapshot.
            let mut targets: Vec<u64> = Vec::new();
            for ext in self.map.extents() {
                if ext.state == SectorState::Bad {
                    for lba in ext.start..ext.end() {
                        targets.push(lba);
                    }
                }
            }
            if self.reverse {
                targets.reverse();
            }

            for lba in targets {
                self.poll_commands();
                if self.quit_requested || self.skip_phase_requested {
                    break;
                }
                self.current_lba = lba;
                self.perform_laser_reseek(lba);

                if self.cfg.mode.includes_c2() {
                    self.hammer_single_c2(lba);
                } else {
                    match self.read_sectors(lba, 1, true) {
                        Ok(ReadResult::Good { .. }) => {
                            self.write_image_chunk(lba, 1);
                            self.map.set_range(lba, 1, SectorState::Finished);
                            self.log(
                                LogLevel::Ok,
                                format!("HAMMER REDNING! LBA {lba} (runde {pass})"),
                            );
                        }
                        Err(e) => {
                            self.log_scsi_err(lba, &e);
                            let _ = self.handle_transport_recovery(&e);
                        }
                    }
                }
                self.maintenance_tick();
            }
            self.save_map_now();
        }
    }

    fn hammer_single_c2(&mut self, lba: u64) {
        let votes = self.cfg.c2_votes.max(1);
        let mut samples: Vec<(usize, Vec<u8>)> = Vec::with_capacity(votes);

        for _ in 0..votes {
            match self.read_sectors(lba, 1, true) {
                Ok(ReadResult::Good { c2_errors: 0 }) => {
                    self.write_image_chunk(lba, 1);
                    self.map.set_range(lba, 1, SectorState::Finished);
                    self.log(LogLevel::Ok, format!("HAMMER C2-REN! LBA {lba}"));
                    return;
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
            return;
        }
        samples.sort_by_key(|(c2, _)| *c2);
        let voted = majority_vote_sector(&samples);
        self.io_buf[..RAW_CD_SECTOR_SIZE].copy_from_slice(&voted);
        self.write_image_chunk(lba, 1);
        self.c2_error_sectors += 1;
        self.log(
            LogLevel::Warn,
            format!(
                "LBA {lba}: C2 majority vote ({} samples, bedste={} C2-bits) — skrevet, holdes som '-'",
                samples.len(),
                samples[0].0
            ),
        );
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
                    targets.push(lba);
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
                                format!("RAW salvage skrev best-effort 2048B for LBA {lba} (beholdes '-')"),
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
