use std::collections::HashMap;
use std::fs;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

use crate::disc::{DiscFamily, ReadMode};
use crate::engine::{count_c2_errors, majority_vote_sector, EngineConfig, EngineSnapshot, RescueEngine};
use crate::mapfile::{SectorMap, SectorState};
use crate::scsi::mmc::{MmcDrive, C2_POINTER_SIZE, RAW_CD_C2_SECTOR_SIZE, RAW_CD_SECTOR_SIZE};
use crate::scsi::{DataDirection, ScsiError, ScsiOutcome, ScsiTransport, SenseData};

struct MockDisc {
    total_sectors: u64,
    mode: ReadMode,
    /// LBA -> number of times it fails before succeeding (u32::MAX = permanently bad)
    fail_counts: HashMap<u64, u32>,
    /// LBA -> number of times it returns C2 noise before returning clean
    c2_noisy_counts: HashMap<u64, u32>,
    /// Inject a USB transport reset once on this LBA
    reset_at_lba: Option<u64>,
    /// If set, this LBA only succeeds when current speed KB/s == required_kbps
    speed_gated_lba: Option<(u64, u16)>,
    current_speed_kbps: u16,
    seen_speeds: Vec<u16>,
    reopened: usize,
    attempts: HashMap<u64, u32>,
}

impl MockDisc {
    fn new(total_sectors: u64, mode: ReadMode) -> Self {
        Self {
            total_sectors,
            mode,
            fail_counts: HashMap::new(),
            c2_noisy_counts: HashMap::new(),
            reset_at_lba: None,
            speed_gated_lba: None,
            current_speed_kbps: 0xFFFF,
            seen_speeds: Vec::new(),
            reopened: 0,
            attempts: HashMap::new(),
        }
    }

    fn sector_bytes(&self, lba: u64, noisy: bool) -> Vec<u8> {
        let mut v = vec![(lba & 0xFF) as u8; self.mode.image_sector_size()];
        v[0..4].copy_from_slice(&(lba as u32).to_be_bytes());
        if noisy {
            v[10] ^= 0xFF;
        }
        v
    }
}

impl ScsiTransport for MockDisc {
    fn device_path(&self) -> &str {
        r"\\.\MOCK:"
    }

    fn execute(
        &mut self,
        cdb: &[u8],
        _direction: DataDirection,
        data: &mut [u8],
        _timeout_secs: u32,
    ) -> Result<ScsiOutcome, ScsiError> {
        match cdb[0] {
            0xBB => {
                let kbps = u16::from_be_bytes([cdb[2], cdb[3]]);
                self.current_speed_kbps = kbps;
                self.seen_speeds.push(kbps);
                Ok(ScsiOutcome {
                    scsi_status: 0,
                    bytes_transferred: 0,
                    sense: None,
                })
            }
            0xB6 => {
                if data.len() >= 16 && data[0] == 0x00 {
                    let kbps = u32::from_be_bytes([data[12], data[13], data[14], data[15]]) as u16;
                    self.current_speed_kbps = kbps;
                } else {
                    self.current_speed_kbps = 0xFFFF;
                }
                Ok(ScsiOutcome {
                    scsi_status: 0,
                    bytes_transferred: data.len(),
                    sense: None,
                })
            }
            0x00 | 0x55 | 0x1B => Ok(ScsiOutcome {
                scsi_status: 0,
                bytes_transferred: 0,
                sense: None,
            }),
            0xA8 | 0x28 | 0xBE => {
                let lba = u32::from_be_bytes([cdb[2], cdb[3], cdb[4], cdb[5]]) as u64;
                let blocks = if cdb[0] == 0xA8 {
                    u32::from_be_bytes([cdb[6], cdb[7], cdb[8], cdb[9]]) as u64
                } else if cdb[0] == 0x28 {
                    u16::from_be_bytes([cdb[7], cdb[8]]) as u64
                } else {
                    u32::from_be_bytes([0, cdb[6], cdb[7], cdb[8]]) as u64
                };

                if self.reset_at_lba == Some(lba) {
                    self.reset_at_lba = None;
                    return Err(ScsiError::Transport {
                        code: 1117,
                        message: "Simulated USB I/O error".into(),
                        needs_reopen: true,
                    });
                }

                for off in 0..blocks {
                    let s = lba + off;
                    if s >= self.total_sectors {
                        return Ok(ScsiOutcome {
                            scsi_status: 0x02,
                            bytes_transferred: 0,
                            sense: Some(SenseData {
                                response_code: 0x70,
                                key: 0x05,
                                asc: 0x21,
                                ascq: 0x00,
                                info: None,
                            }),
                        });
                    }
                    if let Some((gated_lba, req_kbps)) = self.speed_gated_lba {
                        if s == gated_lba && self.current_speed_kbps != req_kbps {
                            return Ok(ScsiOutcome {
                                scsi_status: 0x02,
                                bytes_transferred: 0,
                                sense: Some(SenseData {
                                    response_code: 0x70,
                                    key: 0x03,
                                    asc: 0x11,
                                    ascq: 0x05,
                                    info: Some(s as u32),
                                }),
                            });
                        }
                    }
                    let count = self.attempts.entry(s).or_insert(0);
                    *count += 1;
                    if let Some(&fail_n) = self.fail_counts.get(&s) {
                        if *count <= fail_n {
                            return Ok(ScsiOutcome {
                                scsi_status: 0x02,
                                bytes_transferred: 0,
                                sense: Some(SenseData {
                                    response_code: 0x70,
                                    key: 0x03,
                                    asc: 0x11,
                                    ascq: 0x05,
                                    info: Some(s as u32),
                                }),
                            });
                        }
                    }

                    let wire = self.mode.wire_sector_size();
                    let dst = &mut data[(off as usize) * wire..(off as usize + 1) * wire];
                    let noisy = self
                        .c2_noisy_counts
                        .get(&s)
                        .is_some_and(|&n| *count <= n);
                    let payload = self.sector_bytes(s, noisy);
                    dst[..payload.len()].copy_from_slice(&payload);
                    if self.mode.includes_c2() {
                        let c2 = &mut dst[RAW_CD_SECTOR_SIZE..RAW_CD_SECTOR_SIZE + C2_POINTER_SIZE];
                        c2.fill(0);
                        if noisy {
                            c2[0] = 0b0000_0101;
                        }
                    }
                }
                Ok(ScsiOutcome {
                    scsi_status: 0,
                    bytes_transferred: data.len(),
                    sense: None,
                })
            }
            _ => Ok(ScsiOutcome {
                scsi_status: 0,
                bytes_transferred: 0,
                sense: None,
            }),
        }
    }

    fn reopen(&mut self) -> Result<(), ScsiError> {
        self.reopened += 1;
        Ok(())
    }
}

fn temp_paths(tag: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let dir = std::env::temp_dir().join("discreaper_engine_tests");
    let _ = fs::create_dir_all(&dir);
    let img = dir.join(format!("{tag}.bin"));
    let map = dir.join(format!("{tag}.map"));
    let _ = fs::remove_file(&img);
    let _ = fs::remove_file(&map);
    (img, map)
}

#[test]
fn full_pipeline_recovers_flaky_sector_and_resets() {
    let (img, map_path) = temp_paths("flaky_reset");
    let mut mock = MockDisc::new(64, ReadMode::Data2048);
    // Sector 18 fails during Copy, Trim, Scrape, and succeeds in Hammer!
    mock.fail_counts.insert(18, 4);
    // Sector 40 is permanently dead
    mock.fail_counts.insert(40, u32::MAX);
    // Simulate a USB reset at LBA 16
    mock.reset_at_lba = Some(16);

    let cfg = EngineConfig {
        drive_path: r"\\.\MOCK:".into(),
        drive_model: "MOCK".into(),
        disc_profile_name: "DVD-ROM".into(),
        disc_family: DiscFamily::Dvd,
        mode: ReadMode::Data2048,
        image_path: img.clone(),
        map_path: map_path.clone(),
        fingerprint: "deadbeef01020304".into(),
        session_start_lba: 0,
        chunk_sectors: 8,
        skip_sectors: 8,
        max_skip_sectors: 16,
        retries: 6,
        infinite: false,
        reseek_distance: 8,
        c2_votes: 3,
        salvage_raw: false,
        initial_speed_mult: Some(4),
        capacity_is_estimated: false,
        tune_error_recovery: false,
        fast_only: false,
        stop_after_stale: None,
        per_sector_speed_sweep: true,
        target_ranges: None,
        outer_first: false,
        thermal_cooldown_secs: 0,
    };
    let map = SectorMap::new(64, 2048);
    let snap = Arc::new(Mutex::new(EngineSnapshot::new(&cfg, map.stats())));
    let (_tx, rx) = mpsc::channel();
    let mut engine = RescueEngine::new(MmcDrive::new(mock), cfg, map, snap.clone(), rx).unwrap();
    engine.run();

    let final_snap = snap.lock().unwrap();
    assert!(final_snap.finished);
    assert_eq!(final_snap.stats.finished, 63);
    assert_eq!(final_snap.stats.bad, 1);
    assert_eq!(final_snap.usb_resets, 1);

    let bytes = fs::read(&img).unwrap();
    assert_eq!(bytes.len(), 64 * 2048);
    // Verify recovered sector 18 has exact LBA tag
    let s18 = 18 * 2048;
    assert_eq!(u32::from_be_bytes(bytes[s18..s18 + 4].try_into().unwrap()), 18);

    let _ = fs::remove_file(&img);
    let _ = fs::remove_file(&map_path);
}

#[test]
fn resume_preserves_previously_recovered_sectors() {
    let (img, map_path) = temp_paths("resume");
    let mut map = SectorMap::new(32, 2048);
    map.set_range(0, 16, SectorState::Finished);
    map.save_atomic(&map_path).unwrap();

    let loaded = SectorMap::load(&map_path, 2048).unwrap();
    let mock = MockDisc::new(32, ReadMode::Data2048);
    let cfg = EngineConfig {
        drive_path: r"\\.\MOCK:".into(),
        drive_model: "DRIVE-2".into(),
        disc_profile_name: "DVD-ROM".into(),
        disc_family: DiscFamily::Dvd,
        mode: ReadMode::Data2048,
        image_path: img.clone(),
        map_path: map_path.clone(),
        fingerprint: String::new(),
        session_start_lba: 0,
        chunk_sectors: 4,
        skip_sectors: 4,
        max_skip_sectors: 8,
        retries: 2,
        infinite: false,
        reseek_distance: 4,
        c2_votes: 3,
        salvage_raw: false,
        initial_speed_mult: None,
        capacity_is_estimated: false,
        tune_error_recovery: false,
        fast_only: false,
        stop_after_stale: None,
        per_sector_speed_sweep: false,
        target_ranges: None,
        outer_first: false,
        thermal_cooldown_secs: 0,
    };
    let snap = Arc::new(Mutex::new(EngineSnapshot::new(&cfg, loaded.stats())));
    let (_tx, rx) = mpsc::channel();
    let mut engine = RescueEngine::new(MmcDrive::new(mock), cfg, loaded, snap.clone(), rx).unwrap();
    engine.run();

    // Sectors 0..16 were already Finished so mock drive was NEVER touched for them!
    let final_snap = snap.lock().unwrap();
    assert_eq!(final_snap.stats.finished, 32);
    assert_eq!(final_snap.stats.bad, 0);

    let _ = fs::remove_file(&img);
    let _ = fs::remove_file(&map_path);
}

#[test]
fn c2_majority_voting_and_hammer_clean() {
    let (img, map_path) = temp_paths("c2_vote");
    let mut mock = MockDisc::new(16, ReadMode::RawCd2352C2);
    mock.c2_noisy_counts.insert(5, 3); // noisy first 3 reads, clean on 4th

    let cfg = EngineConfig {
        drive_path: r"\\.\MOCK:".into(),
        drive_model: "MOCK-CD".into(),
        disc_profile_name: "CD-ROM".into(),
        disc_family: DiscFamily::Cd,
        mode: ReadMode::RawCd2352C2,
        image_path: img.clone(),
        map_path: map_path.clone(),
        fingerprint: String::new(),
        session_start_lba: 0,
        chunk_sectors: 1,
        skip_sectors: 1,
        max_skip_sectors: 4,
        retries: 3,
        infinite: false,
        reseek_distance: 4,
        c2_votes: 5,
        salvage_raw: false,
        initial_speed_mult: Some(4),
        capacity_is_estimated: false,
        tune_error_recovery: false,
        fast_only: false,
        stop_after_stale: None,
        per_sector_speed_sweep: false,
        target_ranges: None,
        outer_first: false,
        thermal_cooldown_secs: 0,
    };
    let map = SectorMap::new(16, RAW_CD_SECTOR_SIZE as u64);
    let snap = Arc::new(Mutex::new(EngineSnapshot::new(&cfg, map.stats())));
    let (_tx, rx) = mpsc::channel();
    let mut engine = RescueEngine::new(MmcDrive::new(mock), cfg, map, snap.clone(), rx).unwrap();
    engine.run();

    let final_snap = snap.lock().unwrap();
    assert_eq!(final_snap.stats.finished, 16);
    assert_eq!(final_snap.stats.bad, 0);

    // Direct unit check on majority_vote_sector and count_c2_errors
    assert_eq!(count_c2_errors(&[0b1010_0001, 0b0000_0010]), 4);
    let s1 = (2, vec![10, 20, 30, 40]);
    let s2 = (3, vec![10, 99, 30, 40]);
    let s3 = (4, vec![10, 20, 88, 40]);
    assert_eq!(majority_vote_sector(&[s1, s2, s3]), vec![10, 20, 30, 40]);

    let _ = fs::remove_file(&img);
    let _ = fs::remove_file(&map_path);
}

#[test]
fn raw_cd_c2_size_constant_sanity() {
    assert_eq!(RAW_CD_C2_SECTOR_SIZE, 2646);
}

fn base_cfg(img: &std::path::Path, map: &std::path::Path) -> EngineConfig {
    EngineConfig {
        drive_path: r"\\.\MOCK:".into(),
        drive_model: "MOCK".into(),
        disc_profile_name: "DVD-ROM".into(),
        disc_family: DiscFamily::Dvd,
        mode: ReadMode::Data2048,
        image_path: img.to_path_buf(),
        map_path: map.to_path_buf(),
        fingerprint: "cafebabe00001111".into(),
        session_start_lba: 0,
        chunk_sectors: 8,
        skip_sectors: 8,
        max_skip_sectors: 16,
        retries: 8,
        infinite: false,
        reseek_distance: 8,
        c2_votes: 3,
        salvage_raw: false,
        initial_speed_mult: Some(4),
        capacity_is_estimated: false,
        tune_error_recovery: false,
        fast_only: false,
        stop_after_stale: None,
        per_sector_speed_sweep: true,
        target_ranges: None,
        outer_first: false,
        thermal_cooldown_secs: 0,
    }
}

#[test]
fn fast_only_skips_trim_scrape_hammer() {
    let (img, map_path) = temp_paths("fast_only");
    let mut mock = MockDisc::new(64, ReadMode::Data2048);
    // Sector 42 is outside 0..32 metadata pre-read, fails once during Copy chunk 40..48
    mock.fail_counts.insert(42, 1);

    let mut cfg = base_cfg(&img, &map_path);
    cfg.fast_only = true;
    let map = SectorMap::new(64, 2048);
    let snap = Arc::new(Mutex::new(EngineSnapshot::new(&cfg, map.stats())));
    let (_tx, rx) = mpsc::channel();
    let mut engine = RescueEngine::new(MmcDrive::new(mock), cfg, map, snap.clone(), rx).unwrap();
    engine.run();

    let st = snap.lock().unwrap().stats;
    assert_eq!(st.non_trimmed, 8);
    assert_eq!(st.bad, 0);
    assert_eq!(st.finished, 56);
    let _ = fs::remove_file(&img);
    let _ = fs::remove_file(&map_path);
}

#[test]
fn surgical_target_ranges_only_repairs_selected_sectors() {
    let (img, map_path) = temp_paths("surgical");
    let mock = MockDisc::new(64, ReadMode::Data2048);
    let mut map = SectorMap::new(64, 2048);
    map.set_range(0, 64, SectorState::Finished);
    map.set_range(10, 2, SectorState::Bad);
    map.set_range(40, 2, SectorState::Bad);

    let mut cfg = base_cfg(&img, &map_path);
    cfg.target_ranges = Some(vec![(10, 12)]);
    let snap = Arc::new(Mutex::new(EngineSnapshot::new(&cfg, map.stats())));
    let (_tx, rx) = mpsc::channel();
    let mut engine = RescueEngine::new(MmcDrive::new(mock), cfg, map, snap.clone(), rx).unwrap();
    engine.run();

    let st = snap.lock().unwrap().stats;
    assert_eq!(st.finished, 62);
    assert_eq!(st.bad, 2); // 40..42 left untouched!
    let _ = fs::remove_file(&img);
    let _ = fs::remove_file(&map_path);
}

#[test]
fn stop_after_stale_halts_early() {
    let (img, map_path) = temp_paths("stale");
    let mut mock = MockDisc::new(16, ReadMode::Data2048);
    mock.fail_counts.insert(5, u32::MAX);
    let mut map = SectorMap::new(16, 2048);
    map.set_range(0, 16, SectorState::Finished);
    map.set_range(5, 1, SectorState::Bad);

    let mut cfg = base_cfg(&img, &map_path);
    cfg.retries = 10;
    cfg.stop_after_stale = Some(2);
    cfg.per_sector_speed_sweep = false;
    let snap = Arc::new(Mutex::new(EngineSnapshot::new(&cfg, map.stats())));
    let (_tx, rx) = mpsc::channel();
    let mut engine = RescueEngine::new(MmcDrive::new(mock), cfg, map, snap.clone(), rx).unwrap();
    engine.run();

    assert_eq!(snap.lock().unwrap().pass_count, 2);
    let _ = fs::remove_file(&img);
    let _ = fs::remove_file(&map_path);
}

#[test]
fn per_sector_speed_sweep_recovers_at_2x() {
    let (img, map_path) = temp_paths("sweep2x");
    let mut mock = MockDisc::new(16, ReadMode::Data2048);
    // Sector 5 ONLY succeeds at DVD 2x (2 * 1385 = 2770 KB/s)
    mock.speed_gated_lba = Some((5, 2 * 1385));
    let mut map = SectorMap::new(16, 2048);
    map.set_range(0, 16, SectorState::Finished);
    map.set_range(5, 1, SectorState::Bad);

    let mut cfg = base_cfg(&img, &map_path);
    cfg.retries = 1;
    cfg.per_sector_speed_sweep = true;
    let snap = Arc::new(Mutex::new(EngineSnapshot::new(&cfg, map.stats())));
    let (_tx, rx) = mpsc::channel();
    let mut engine = RescueEngine::new(MmcDrive::new(mock), cfg, map, snap.clone(), rx).unwrap();
    engine.run();

    let st = snap.lock().unwrap().stats;
    assert_eq!(st.finished, 16);
    assert_eq!(st.bad, 0);
    assert_eq!(snap.lock().unwrap().pass_count, 1); // recovered on very first Hammer pass!
    let _ = fs::remove_file(&img);
    let _ = fs::remove_file(&map_path);
}

#[test]
fn outer_first_starts_copy_in_reverse() {
    let (img, map_path) = temp_paths("outer_first");
    let mock = MockDisc::new(32, ReadMode::Data2048);
    let mut cfg = base_cfg(&img, &map_path);
    cfg.outer_first = true;
    let map = SectorMap::new(32, 2048);
    let snap = Arc::new(Mutex::new(EngineSnapshot::new(&cfg, map.stats())));
    let (_tx, rx) = mpsc::channel();
    let mut engine = RescueEngine::new(MmcDrive::new(mock), cfg, map, snap.clone(), rx).unwrap();
    engine.run();

    let s = snap.lock().unwrap();
    assert!(s.reverse);
    assert_eq!(s.stats.finished, 32);
    let _ = fs::remove_file(&img);
    let _ = fs::remove_file(&map_path);
}

#[test]
fn hammer_c2_promotes_mode1_sector_when_edc_valid() {
    use crate::cd_ecc::compute_mode1_edc;

    struct ValidMode1NoisyMock {
        calls: u32,
    }
    impl ScsiTransport for ValidMode1NoisyMock {
        fn device_path(&self) -> &str {
            r"\\.\M1:"
        }
        fn execute(
            &mut self,
            cdb: &[u8],
            _direction: DataDirection,
            data: &mut [u8],
            _timeout_secs: u32,
        ) -> Result<ScsiOutcome, ScsiError> {
            if cdb[0] != 0xBE {
                return Ok(ScsiOutcome {
                    scsi_status: 0,
                    bytes_transferred: 0,
                    sense: None,
                });
            }
            self.calls += 1;
            let mut s = vec![0u8; 2352];
            s[..12].copy_from_slice(&[
                0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00,
            ]);
            s[15] = 0x01;
            s[16..2064].fill(0x33);
            let edc = compute_mode1_edc(&s[..2064]);
            s[2064..2068].copy_from_slice(&edc.to_le_bytes());
            // Corrupt a different byte on each read so majority vote recovers exact valid Mode-1!
            let corrupt_idx = 20 + (self.calls as usize % 5);
            s[corrupt_idx] ^= 0xFF;
            data[..2352].copy_from_slice(&s);
            data[2352..2646].fill(0);
            data[2352] = 0x01; // always report 1 C2 error bit
            Ok(ScsiOutcome {
                scsi_status: 0,
                bytes_transferred: 2646,
                sense: None,
            })
        }
        fn reopen(&mut self) -> Result<(), ScsiError> {
            Ok(())
        }
    }

    let (img, map_path) = temp_paths("edc_vote");
    let mut map = SectorMap::new(4, 2352);
    map.set_range(0, 4, SectorState::Finished);
    map.set_range(2, 1, SectorState::Bad);
    let mut cfg = base_cfg(&img, &map_path);
    cfg.mode = ReadMode::RawCd2352C2;
    cfg.disc_family = DiscFamily::Cd;
    cfg.retries = 1;
    cfg.c2_votes = 5;
    cfg.per_sector_speed_sweep = false;
    let snap = Arc::new(Mutex::new(EngineSnapshot::new(&cfg, map.stats())));
    let (_tx, rx) = mpsc::channel();
    let mut engine = RescueEngine::new(
        MmcDrive::new(ValidMode1NoisyMock { calls: 0 }),
        cfg,
        map,
        snap.clone(),
        rx,
    )
    .unwrap();
    engine.run();

    let st = snap.lock().unwrap().stats;
    assert_eq!(st.finished, 4);
    assert_eq!(st.bad, 0);
    let _ = fs::remove_file(&img);
    let _ = fs::remove_file(&map_path);
}
