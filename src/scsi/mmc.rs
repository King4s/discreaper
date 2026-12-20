use crate::scsi::{DataDirection, ScsiError, ScsiTransport, SenseClass};

pub const RAW_CD_SECTOR_SIZE: usize = 2352;
pub const C2_POINTER_SIZE: usize = 294;
pub const RAW_CD_C2_SECTOR_SIZE: usize = RAW_CD_SECTOR_SIZE + C2_POINTER_SIZE; // 2646

#[derive(Debug, Clone, Default)]
pub struct InquiryData {
    #[allow(dead_code)]
    pub device_type: u8,
    pub vendor: String,
    pub product: String,
    pub revision: String,
}

impl InquiryData {
    pub fn display_name(&self) -> String {
        format!("{} {} ({})", self.vendor, self.product, self.revision)
            .trim()
            .to_string()
    }
}

#[derive(Debug, Clone, Default)]
pub struct CapabilitiesPage {
    pub c2_pointers_supported: bool,
    pub max_read_speed_kbps: Option<u16>,
    #[allow(dead_code)]
    pub current_read_speed_kbps: Option<u16>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawTocTrack {
    pub track_number: u8,
    pub control: u8,
    pub start_lba: u32,
}

impl RawTocTrack {
    pub fn is_data(&self) -> bool {
        (self.control & 0x04) != 0
    }
}

#[derive(Debug, Clone, Default)]
pub struct DvdPhysicalFormat {
    pub start_psn: u32,
    pub end_psn: u32,
    pub layer0_end_psn: u32,
    pub is_dual_layer: bool,
}

impl DvdPhysicalFormat {
    pub fn estimated_sectors(&self) -> Option<u64> {
        if self.end_psn <= self.start_psn {
            return None;
        }
        if self.is_dual_layer && self.layer0_end_psn > self.start_psn {
            // Opposite Track Path (OTP) layout rough upper estimate: layer0 * 2
            let l0 = (self.layer0_end_psn - self.start_psn + 1) as u64;
            Some(l0 * 2)
        } else {
            Some((self.end_psn - self.start_psn + 1) as u64)
        }
    }
}

/// High-level MMC-6 SCSI command wrapper with automatic FUA and READ(12)->READ(10) fallbacks.
pub struct MmcDrive<T: ScsiTransport> {
    transport: T,
    pub fua_supported: bool,
    pub read12_supported: bool,
}

impl<T: ScsiTransport> MmcDrive<T> {
    pub fn new(transport: T) -> Self {
        Self {
            transport,
            fua_supported: true,
            read12_supported: true,
        }
    }

    pub fn device_path(&self) -> &str {
        self.transport.device_path()
    }

    pub fn reopen(&mut self) -> Result<(), ScsiError> {
        self.transport.reopen()
    }

    pub fn exec_in(
        &mut self,
        cdb: &[u8],
        buf: &mut [u8],
        timeout_secs: u32,
    ) -> Result<usize, ScsiError> {
        self.exec_checked(cdb, DataDirection::In, buf, timeout_secs)
    }

    fn exec_checked(
        &mut self,
        cdb: &[u8],
        dir: DataDirection,
        buf: &mut [u8],
        timeout_secs: u32,
    ) -> Result<usize, ScsiError> {
        let outcome = self.transport.execute(cdb, dir, buf, timeout_secs)?;
        if outcome.is_ok() {
            Ok(outcome.bytes_transferred)
        } else {
            Err(ScsiError::from_outcome(&outcome))
        }
    }

    pub fn inquiry(&mut self) -> Result<InquiryData, ScsiError> {
        let cdb = [0x12, 0x00, 0x00, 0x00, 36, 0x00];
        let mut buf = [0u8; 36];
        let n = self.exec_checked(&cdb, DataDirection::In, &mut buf, 10)?;
        if n < 36 {
            return Err(ScsiError::InvalidArgument("Short INQUIRY response".into()));
        }
        Ok(InquiryData {
            device_type: buf[0] & 0x1F,
            vendor: String::from_utf8_lossy(&buf[8..16]).trim().to_string(),
            product: String::from_utf8_lossy(&buf[16..32]).trim().to_string(),
            revision: String::from_utf8_lossy(&buf[32..36]).trim().to_string(),
        })
    }

    pub fn test_unit_ready(&mut self) -> Result<(), ScsiError> {
        let cdb = [0x00; 6];
        self.exec_checked(&cdb, DataDirection::None, &mut [], 10)?;
        Ok(())
    }

    pub fn get_configuration_profile(&mut self) -> Result<u16, ScsiError> {
        let cdb = [0x46, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 8, 0x00];
        let mut buf = [0u8; 8];
        let n = self.exec_checked(&cdb, DataDirection::In, &mut buf, 10)?;
        if n < 8 {
            return Ok(0);
        }
        Ok(u16::from_be_bytes([buf[6], buf[7]]))
    }

    pub fn read_capacity(&mut self) -> Result<(u32, u32), ScsiError> {
        let cdb = [0x25, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
        let mut buf = [0u8; 8];
        let n = self.exec_checked(&cdb, DataDirection::In, &mut buf, 15)?;
        if n < 8 {
            return Err(ScsiError::InvalidArgument("Short READ CAPACITY".into()));
        }
        let last_lba = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]);
        let block_len = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
        Ok((last_lba, block_len))
    }

    pub fn read_toc(&mut self) -> Result<(Vec<RawTocTrack>, Option<u32>), ScsiError> {
        let mut buf = vec![0u8; 804];
        let alloc_len = (buf.len() as u16).to_be_bytes();
        // READ TOC/PMA/ATIP (0x43), MSF=0 (LBA), Format 0x00, starting track 0x01
        let cdb = [
            0x43,
            0x00,
            0x00,
            0x00,
            0x00,
            0x00,
            0x01,
            alloc_len[0],
            alloc_len[1],
            0x00,
        ];
        let n = self.exec_checked(&cdb, DataDirection::In, &mut buf, 15)?;
        if n < 4 {
            return Ok((Vec::new(), None));
        }
        let data_len = u16::from_be_bytes([buf[0], buf[1]]) as usize;
        let end = (data_len + 2).min(n);
        let mut tracks = Vec::new();
        let mut lead_out = None;
        let mut off = 4;
        while off + 8 <= end {
            let control = buf[off + 1] & 0x0F;
            let track_no = buf[off + 2];
            let lba = u32::from_be_bytes([buf[off + 4], buf[off + 5], buf[off + 6], buf[off + 7]]);
            if track_no == 0xAA {
                lead_out = Some(lba);
            } else {
                tracks.push(RawTocTrack {
                    track_number: track_no,
                    control,
                    start_lba: lba,
                });
            }
            off += 8;
        }
        Ok((tracks, lead_out))
    }

    /// Reads the start LBA of the first track in the last complete session (multisession CDs).
    /// Uses `READ TOC/PMA/ATIP (0x43)` Format `0x01`.
    pub fn read_last_session_start(&mut self) -> Result<u32, ScsiError> {
        let cdb = [0x43, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 12, 0x00];
        let mut buf = [0u8; 12];
        let n = self.exec_checked(&cdb, DataDirection::In, &mut buf, 10)?;
        if n < 12 {
            return Ok(0);
        }
        Ok(u32::from_be_bytes([buf[8], buf[9], buf[10], buf[11]]))
    }

    pub fn read_track_info_last(&mut self) -> Result<u64, ScsiError> {
        // Track address 0xFF (invisible/last) or track 1
        for track in [0xFFu32, 0x01u32] {
            let t = track.to_be_bytes();
            let cdb = [
                0x52, 0x01, t[0], t[1], t[2], t[3], 0x00, 0x00, 36, 0x00, 0x00, 0x00,
            ];
            let mut buf = [0u8; 36];
            if let Ok(n) = self.exec_checked(&cdb, DataDirection::In, &mut buf, 15) {
                if n >= 28 {
                    let start = u32::from_be_bytes([buf[8], buf[9], buf[10], buf[11]]) as u64;
                    let size = u32::from_be_bytes([buf[24], buf[25], buf[26], buf[27]]) as u64;
                    if size > 0 {
                        return Ok(start + size);
                    }
                }
            }
        }
        Err(ScsiError::InvalidArgument(
            "READ TRACK INFORMATION returned no size".into(),
        ))
    }

    pub fn read_dvd_physical_format(&mut self) -> Result<DvdPhysicalFormat, ScsiError> {
        // READ DISC STRUCTURE (0xAD), Format 0x00 (Physical Format Info), alloc 2052
        let mut buf = vec![0u8; 2052];
        let alloc = (buf.len() as u16).to_be_bytes();
        let cdb = [
            0xAD, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, alloc[0], alloc[1], 0x00, 0x00,
        ];
        let n = self.exec_checked(&cdb, DataDirection::In, &mut buf, 15)?;
        if n < 20 {
            return Err(ScsiError::InvalidArgument(
                "Short DVD physical format".into(),
            ));
        }
        // Header is 4 bytes; descriptor starts at offset 4.
        let d = &buf[4..];
        let num_layers = ((d[2] >> 5) & 0x03) + 1;
        let start_psn = u32::from_be_bytes([0, d[5], d[6], d[7]]);
        let end_psn = u32::from_be_bytes([0, d[9], d[10], d[11]]);
        let layer0_end_psn = u32::from_be_bytes([0, d[13], d[14], d[15]]);
        Ok(DvdPhysicalFormat {
            start_psn,
            end_psn,
            layer0_end_psn,
            is_dual_layer: num_layers > 1,
        })
    }

    pub fn read_capabilities_page(&mut self) -> Result<CapabilitiesPage, ScsiError> {
        let mut buf = vec![0u8; 128];
        let alloc = (buf.len() as u16).to_be_bytes();
        // MODE SENSE (10) (0x5A), page 0x2A (CD/DVD Capabilities and Mechanical Status)
        let cdb = [0x5A, 0x00, 0x2A, 0x00, 0x00, 0x00, 0x00, alloc[0], alloc[1], 0x00];
        let n = self.exec_checked(&cdb, DataDirection::In, &mut buf, 10)?;
        if n < 16 {
            return Ok(CapabilitiesPage::default());
        }
        let page = &buf[8..n];
        let page_len = page.get(1).copied().unwrap_or(0) as usize;
        let end = (2 + page_len).min(page.len());
        let p = &page[..end];
        let c2_pointers_supported = p.get(5).map(|b| (b & 0x10) != 0).unwrap_or(false);
        let max_read_speed_kbps = if p.len() >= 10 {
            let v = u16::from_be_bytes([p[8], p[9]]);
            (v > 0).then_some(v)
        } else {
            None
        };
        let current_read_speed_kbps = if p.len() >= 16 {
            let v = u16::from_be_bytes([p[14], p[15]]);
            (v > 0).then_some(v)
        } else {
            None
        };
        Ok(CapabilitiesPage {
            c2_pointers_supported,
            max_read_speed_kbps,
            current_read_speed_kbps,
        })
    }

    /// Best-effort tuning of Error Recovery Parameters (mode page 0x01).
    /// Returns `Ok(true)` if applied, `Ok(false)` if drive rejected it harmlessly.
    pub fn set_error_recovery(
        &mut self,
        read_retry_count: u8,
        transfer_block: bool,
        disable_correction: bool,
    ) -> Result<bool, ScsiError> {
        let mut buf = [0u8; 32];
        let cdb_sense = [0x5A, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 32, 0x00];
        let n = match self.exec_checked(&cdb_sense, DataDirection::In, &mut buf, 10) {
            Ok(n) if n >= 16 => n,
            Ok(_) => return Ok(false),
            Err(e) if matches!(e.sense_class(), Some(SenseClass::IllegalField | SenseClass::IllegalCommand)) => {
                return Ok(false);
            }
            Err(e) => return Err(e),
        };
        // Zero mode data length header for MODE SELECT (10)
        buf[0] = 0;
        buf[1] = 0;
        let page_len = (buf[9] as usize).min(n.saturating_sub(10));
        let send_len = (10 + page_len).min(n);
        if send_len < 12 {
            return Ok(false);
        }
        // Page byte 0 (offset 8) mask PS bit
        buf[8] &= 0x3F;
        // Byte 2 of page (offset 10): TB (bit 5), PER (bit 2), DCR (bit 0)
        let mut flags = buf[10] & !(0x20 | 0x04 | 0x01);
        if transfer_block {
            flags |= 0x20;
        }
        if disable_correction {
            flags |= 0x01;
        }
        buf[10] = flags;
        // Byte 3 of page (offset 11): Read Retry Count
        buf[11] = read_retry_count;

        let cdb_select = [
            0x55,
            0x10, // PF=1 (SCSI-2 page format)
            0x00,
            0x00,
            0x00,
            0x00,
            0x00,
            0x00,
            send_len as u8,
            0x00,
        ];
        match self.exec_checked(&cdb_select, DataDirection::Out, &mut buf[..send_len], 10) {
            Ok(_) => Ok(true),
            Err(e) if e.sense().is_some() => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Sets optical read speed in KB/s (`0xFFFF` requests max speed).
    pub fn set_cd_speed(&mut self, read_kbps: u16) -> Result<bool, ScsiError> {
        let s = read_kbps.to_be_bytes();
        let cdb = [
            0xBB, 0x00, s[0], s[1], 0xFF, 0xFF, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        match self.exec_checked(&cdb, DataDirection::None, &mut [], 10) {
            Ok(_) => Ok(true),
            Err(e) if e.sense().is_some() => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Sets optical streaming read speed via MMC-4 `SET STREAMING (0xB6)`.
    /// `None` sets the Restore Defaults flag (MAX speed). Best-effort: returns `Ok(false)` on sense error.
    pub fn set_streaming_speed(&mut self, read_kbps: Option<u32>) -> Result<bool, ScsiError> {
        let mut desc = [0u8; 28];
        if let Some(kbps) = read_kbps {
            // Start LBA = 0, End LBA = 0xFFFF_FFFF
            desc[4..8].copy_from_slice(&0u32.to_be_bytes());
            desc[8..12].copy_from_slice(&u32::MAX.to_be_bytes());
            desc[12..16].copy_from_slice(&kbps.to_be_bytes());
            desc[16..20].copy_from_slice(&1000u32.to_be_bytes());
            desc[20..24].copy_from_slice(&kbps.to_be_bytes());
            desc[24..28].copy_from_slice(&1000u32.to_be_bytes());
        } else {
            // Restore Defaults (RDD bit = 0x04)
            desc[0] = 0x04;
        }
        let cdb = [
            0xB6, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 28, 0x00, 0x00,
        ];
        match self.exec_checked(&cdb, DataDirection::Out, &mut desc, 10) {
            Ok(_) => Ok(true),
            Err(e) if e.sense().is_some() => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Applies read speed using BOTH `SET CD SPEED (0xBB)` and `SET STREAMING (0xB6)`
    /// so modern USB/DVD drives reliably adjust spindle RPM.
    pub fn set_read_speed_both(&mut self, read_kbps: Option<u16>) {
        let _ = self.set_cd_speed(read_kbps.unwrap_or(0xFFFF));
        let _ = self.set_streaming_speed(read_kbps.map(|k| k as u32));
    }

    /// Forces the drive to spin down and spin back up (without ejecting), triggering
    /// fresh firmware laser focus/gain/servo calibration on aged or faded media.
    pub fn recalibrate_laser(&mut self) -> Result<(), ScsiError> {
        let stop_cdb = [0x1B, 0x00, 0x00, 0x00, 0x00, 0x00];
        let _ = self.exec_checked(&stop_cdb, DataDirection::None, &mut [], 15);
        std::thread::sleep(std::time::Duration::from_millis(800));
        let start_cdb = [0x1B, 0x00, 0x00, 0x00, 0x01, 0x00];
        self.exec_checked(&start_cdb, DataDirection::None, &mut [], 20)?;
        Ok(())
    }

    pub fn start_stop_unit(&mut self, eject: bool) -> Result<(), ScsiError> {
        // LoEj=1, Start=0 ejects; LoEj=1, Start=1 loads.
        let byte4 = if eject { 0x02 } else { 0x03 };
        let cdb = [0x1B, 0x00, 0x00, 0x00, byte4, 0x00];
        self.exec_checked(&cdb, DataDirection::None, &mut [], 20)?;
        Ok(())
    }

    pub fn read_12(
        &mut self,
        lba: u32,
        blocks: u32,
        fua: bool,
        buf: &mut [u8],
        timeout_secs: u32,
    ) -> Result<usize, ScsiError> {
        let l = lba.to_be_bytes();
        let b = blocks.to_be_bytes();
        let cdb = [
            0xA8,
            if fua { 0x08 } else { 0x00 },
            l[0],
            l[1],
            l[2],
            l[3],
            b[0],
            b[1],
            b[2],
            b[3],
            0x00,
            0x00,
        ];
        self.exec_checked(&cdb, DataDirection::In, buf, timeout_secs)
    }

    pub fn read_10(
        &mut self,
        lba: u32,
        blocks: u16,
        fua: bool,
        buf: &mut [u8],
        timeout_secs: u32,
    ) -> Result<usize, ScsiError> {
        let l = lba.to_be_bytes();
        let b = blocks.to_be_bytes();
        let cdb = [
            0x28,
            if fua { 0x08 } else { 0x00 },
            l[0],
            l[1],
            l[2],
            l[3],
            0x00,
            b[0],
            b[1],
            0x00,
        ];
        self.exec_checked(&cdb, DataDirection::In, buf, timeout_secs)
    }

    /// Reads 2048-byte data sectors with automatic FUA and READ(12)->READ(10) fallback.
    pub fn read_data_sectors(
        &mut self,
        lba: u32,
        blocks: u32,
        request_fua: bool,
        buf: &mut [u8],
        timeout_secs: u32,
    ) -> Result<usize, ScsiError> {
        let use_fua = request_fua && self.fua_supported;
        if self.read12_supported {
            match self.read_12(lba, blocks, use_fua, buf, timeout_secs) {
                Ok(n) => return Ok(n),
                Err(e) if e.sense_class() == Some(SenseClass::IllegalField) && use_fua => {
                    self.fua_supported = false;
                    return self.read_12(lba, blocks, false, buf, timeout_secs);
                }
                Err(e) if e.sense_class() == Some(SenseClass::IllegalCommand) => {
                    self.read12_supported = false;
                    // Fall through to READ(10)
                }
                Err(e) => return Err(e),
            }
        }
        let blocks16 = blocks.min(u16::MAX as u32) as u16;
        let use_fua = request_fua && self.fua_supported;
        match self.read_10(lba, blocks16, use_fua, buf, timeout_secs) {
            Ok(n) => Ok(n),
            Err(e) if e.sense_class() == Some(SenseClass::IllegalField) && use_fua => {
                self.fua_supported = false;
                self.read_10(lba, blocks16, false, buf, timeout_secs)
            }
            Err(e) => Err(e),
        }
    }

    /// Raw `READ CD` (0xBE): 2352 B/sector, or 2646 B/sector when `include_c2` is true.
    pub fn read_cd_raw(
        &mut self,
        lba: u32,
        blocks: u32,
        include_c2: bool,
        buf: &mut [u8],
        timeout_secs: u32,
    ) -> Result<usize, ScsiError> {
        let l = lba.to_be_bytes();
        let flags = if include_c2 { 0xFA } else { 0xF8 };
        // byte 6..=8: 24-bit transfer length
        let cdb = [
            0xBE,
            0x00, // expected sector type: any
            l[0],
            l[1],
            l[2],
            l[3],
            ((blocks >> 16) & 0xFF) as u8,
            ((blocks >> 8) & 0xFF) as u8,
            (blocks & 0xFF) as u8,
            flags,
            0x00,
            0x00,
        ];
        self.exec_checked(&cdb, DataDirection::In, buf, timeout_secs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scsi::ScsiOutcome;

    struct RecordingTransport {
        last_cdb: Vec<u8>,
        next_sense: Option<(u8, u8, u8)>,
        response: Vec<u8>,
    }

    impl ScsiTransport for RecordingTransport {
        fn device_path(&self) -> &str {
            r"\\.\Z:"
        }
        fn execute(
            &mut self,
            cdb: &[u8],
            _direction: DataDirection,
            data: &mut [u8],
            _timeout_secs: u32,
        ) -> Result<ScsiOutcome, ScsiError> {
            self.last_cdb = cdb.to_vec();
            if let Some((k, a, q)) = self.next_sense.take() {
                return Ok(ScsiOutcome {
                    scsi_status: 0x02,
                    bytes_transferred: 0,
                    sense: Some(crate::scsi::SenseData {
                        response_code: 0x70,
                        key: k,
                        asc: a,
                        ascq: q,
                        info: None,
                    }),
                });
            }
            let n = data.len().min(self.response.len());
            data[..n].copy_from_slice(&self.response[..n]);
            Ok(ScsiOutcome {
                scsi_status: 0x00,
                bytes_transferred: n,
                sense: None,
            })
        }
        fn reopen(&mut self) -> Result<(), ScsiError> {
            Ok(())
        }
    }

    #[test]
    fn fua_fallback_works() {
        let transport = RecordingTransport {
            last_cdb: Vec::new(),
            next_sense: Some((0x05, 0x24, 0x00)), // ILLEGAL FIELD
            response: vec![0xAA; 2048],
        };
        let mut drv = MmcDrive::new(transport);
        let mut buf = vec![0u8; 2048];
        let n = drv.read_data_sectors(42, 1, true, &mut buf, 10).unwrap();
        assert_eq!(n, 2048);
        assert!(!drv.fua_supported);
        assert_eq!(drv.transport.last_cdb[0], 0xA8);
        assert_eq!(drv.transport.last_cdb[1], 0x00); // retried without FUA
        assert_eq!(&drv.transport.last_cdb[2..6], &42u32.to_be_bytes());
    }

    #[test]
    fn read_cd_raw_cdb_encoding() {
        let transport = RecordingTransport {
            last_cdb: Vec::new(),
            next_sense: None,
            response: vec![0x55; RAW_CD_C2_SECTOR_SIZE * 2],
        };
        let mut drv = MmcDrive::new(transport);
        let mut buf = vec![0u8; RAW_CD_C2_SECTOR_SIZE * 2];
        let n = drv.read_cd_raw(150, 2, true, &mut buf, 20).unwrap();
        assert_eq!(n, RAW_CD_C2_SECTOR_SIZE * 2);
        assert_eq!(drv.transport.last_cdb[0], 0xBE);
        assert_eq!(drv.transport.last_cdb[8], 2);
        assert_eq!(drv.transport.last_cdb[9], 0xFA);
    }

    #[test]
    fn read12_falls_back_to_read10() {
        let transport = RecordingTransport {
            last_cdb: Vec::new(),
            next_sense: Some((0x05, 0x20, 0x00)), // INVALID COMMAND
            response: vec![0x77; 2048],
        };
        let mut drv = MmcDrive::new(transport);
        let mut buf = vec![0u8; 2048];
        let n = drv.read_data_sectors(10, 1, false, &mut buf, 10).unwrap();
        assert_eq!(n, 2048);
        assert!(!drv.read12_supported);
        assert_eq!(drv.transport.last_cdb[0], 0x28);
    }
}
