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
            0x00 | 0xBB | 0x55 => Ok(ScsiOutcome {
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
