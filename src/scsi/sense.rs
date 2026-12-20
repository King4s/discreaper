use std::fmt;

/// Parsed SCSI Request Sense data (fixed format 0x70/0x71 and descriptor 0x72/0x73).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SenseData {
    pub response_code: u8,
    pub key: u8,
    pub asc: u8,
    pub ascq: u8,
    pub info: Option<u32>,
}

/// High-level semantic classification of a SCSI sense response for recovery logic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SenseClass {
    NoError,
    RecoveredError,
    MediumError,
    CssProtected,
    LbaOutOfRange,
    IllegalField,
    IllegalCommand,
    NotReadyBecomingReady,
    NoMedium,
    UnitAttention,
    HardwareError,
    AbortedCommand,
    Other,
}

impl SenseData {
    /// Parses a raw SCSI sense buffer. Returns `None` if empty or unrecognized.
    pub fn parse(buf: &[u8]) -> Option<Self> {
        let first = *buf.first()?;
        let response_code = first & 0x7F;
        match response_code {
            // Fixed format sense data (current 0x70 / deferred 0x71)
            0x70 | 0x71 => {
                if buf.len() < 14 {
                    return None;
                }
                let valid = (first & 0x80) != 0;
                let info = if valid {
                    Some(u32::from_be_bytes([buf[3], buf[4], buf[5], buf[6]]))
                } else {
                    None
                };
                let key = buf[2] & 0x0F;
                let asc = buf[12];
                let ascq = buf[13];
                Some(Self {
                    response_code,
                    key,
                    asc,
                    ascq,
                    info,
                })
            }
            // Descriptor format sense data (current 0x72 / deferred 0x73)
            0x72 | 0x73 => {
                if buf.len() < 4 {
                    return None;
                }
                let key = buf[1] & 0x0F;
                let asc = buf[2];
                let ascq = buf[3];
                let mut info = None;
                let add_len = buf.get(7).copied().unwrap_or(0) as usize;
                let desc_end = buf.len().min(8 + add_len);
                let mut idx = 8;
                while idx + 2 <= desc_end {
                    let dtype = buf[idx];
                    let dlen = buf[idx + 1] as usize;
                    if idx + 2 + dlen > desc_end {
                        break;
                    }
                    // Information descriptor (0x00, dlen=0x0A): 8-byte big-endian info at +4..+12
                    if dtype == 0x00 && dlen >= 10 {
                        let start = idx + 8;
                        info = Some(u32::from_be_bytes([
                            buf[start],
                            buf[start + 1],
                            buf[start + 2],
                            buf[start + 3],
                        ]));
                    }
                    idx += 2 + dlen;
                }
                Some(Self {
                    response_code,
                    key,
                    asc,
                    ascq,
                    info,
                })
            }
            _ => None,
        }
    }

    pub fn classify(&self) -> SenseClass {
        match (self.key, self.asc, self.ascq) {
            (0x00, 0x00, 0x00) => SenseClass::NoError,
            (0x01, _, _) => SenseClass::RecoveredError,
            (0x02, 0x04, 0x01) | (0x02, 0x04, 0x07) | (0x02, 0x04, 0x08) => {
                SenseClass::NotReadyBecomingReady
            }
            (0x02, 0x3A, _) => SenseClass::NoMedium,
            (0x03, _, _) => SenseClass::MediumError,
            (0x04, _, _) => SenseClass::HardwareError,
            (0x05, 0x6F, 0x03) | (0x05, 0x6F, 0x04) => SenseClass::CssProtected,
            (0x05, 0x21, 0x00) => SenseClass::LbaOutOfRange,
            (0x05, 0x24, 0x00) => SenseClass::IllegalField,
            (0x05, 0x20, 0x00) => SenseClass::IllegalCommand,
            (0x06, _, _) => SenseClass::UnitAttention,
            (0x0B, _, _) => SenseClass::AbortedCommand,
            _ => SenseClass::Other,
        }
    }

    pub fn short_code(&self) -> String {
        format!("{:02X}/{:02X}/{:02X}", self.key, self.asc, self.ascq)
    }

    pub fn key_name(&self) -> &'static str {
        match self.key {
            0x00 => "NO SENSE",
            0x01 => "RECOVERED ERROR",
            0x02 => "NOT READY",
            0x03 => "MEDIUM ERROR",
            0x04 => "HARDWARE ERROR",
            0x05 => "ILLEGAL REQUEST",
            0x06 => "UNIT ATTENTION",
            0x07 => "DATA PROTECT",
            0x08 => "BLANK CHECK",
            0x0B => "ABORTED COMMAND",
            _ => "UNKNOWN KEY",
        }
    }

    pub fn description(&self) -> &'static str {
        match (self.key, self.asc, self.ascq) {
            (0x00, 0x00, 0x00) => "No additional sense information",
            (0x01, 0x17, _) => "Recovered data with retries",
            (0x01, 0x18, _) => "Recovered data with error correction",
            (0x02, 0x04, 0x00) => "Logical unit not ready, cause not reportable",
            (0x02, 0x04, 0x01) => "Logical unit is in process of becoming ready",
            (0x02, 0x04, 0x07) => "Logical unit not ready, operation in progress",
            (0x02, 0x04, 0x08) => "Logical unit not ready, long write in progress",
            (0x02, 0x30, 0x00) => "Incompatible medium installed",
            (0x02, 0x30, 0x01) => "Cannot read medium - unknown format",
            (0x02, 0x30, 0x02) => "Cannot read medium - incompatible format",
            (0x02, 0x3A, 0x00) => "Medium not present",
            (0x02, 0x3A, 0x01) => "Medium not present - tray closed",
            (0x02, 0x3A, 0x02) => "Medium not present - tray open",
            (0x02, 0x3A, 0x03) => "Medium not present - loadable",
            (0x03, 0x02, 0x00) => "No seek complete",
            (0x03, 0x06, 0x00) => "No reference position found",
            (0x03, 0x09, _) => "Track following error",
            (0x03, 0x11, 0x00) => "Unrecovered read error",
            (0x03, 0x11, 0x01) => "Read retries exhausted",
            (0x03, 0x11, 0x02) => "Error too long to correct",
            (0x03, 0x11, 0x05) => "L-EC uncorrectable error",
            (0x03, 0x11, 0x06) => "CIRC unrecovered error",
            (0x03, 0x14, 0x00) => "Recorded entity not found",
            (0x03, 0x15, _) => "Random positioning error",
            (0x03, 0x31, 0x00) => "Medium format corrupted",
            (0x03, 0x57, 0x00) => "Unable to recover table-of-contents",
            (0x03, 0x64, 0x00) => "Illegal mode for this track",
            (0x03, 0x64, 0x01) => "Invalid packet size",
            (0x03, 0x73, _) => "CD control / PMA error",
            (0x04, 0x08, _) => "Logical unit communication failure",
            (0x04, 0x09, _) => "Track following / servo error",
            (0x04, 0x15, _) => "Random positioning error (hardware)",
            (0x04, 0x44, _) => "Internal target failure",
            (0x05, 0x20, 0x00) => "Invalid command operation code",
            (0x05, 0x21, 0x00) => "Logical block address out of range",
            (0x05, 0x24, 0x00) => "Invalid field in CDB",
            (0x05, 0x26, 0x00) => "Invalid field in parameter list",
            (0x05, 0x64, 0x00) => "Illegal mode for this track",
            (0x05, 0x6F, 0x00) => "Copy protection key exchange failure - authentication failure",
            (0x05, 0x6F, 0x01) => "Copy protection key exchange failure - key not present",
            (0x05, 0x6F, 0x02) => "Copy protection key exchange failure - key not established",
            (0x05, 0x6F, 0x03) => "Read of scrambled sector without authentication (CSS/CPPM)",
            (0x05, 0x6F, 0x04) => "Media region code is mismatched to logical unit region",
            (0x06, 0x28, 0x00) => "Not ready to ready change, medium may have changed",
            (0x06, 0x29, _) => "Power on, reset, or bus device reset occurred",
            (0x06, 0x2A, _) => "Parameters changed",
            (0x06, 0x5A, 0x00) => "Operator request or state change input",
            (0x0B, 0x08, _) => "Communication failure (aborted)",
            (0x0B, 0x47, _) => "SCSI parity / CRC error",
            (0x0B, 0x4E, 0x00) => "Overlapped commands attempted",
            _ => "SCSI sense error",
        }
    }
}

impl fmt::Display for SenseData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "[{}] {} - {}",
            self.short_code(),
            self.key_name(),
            self.description()
        )?;
        if let Some(info) = self.info {
            write!(f, " (info={info})")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_fixed_sense_with_info() {
        let mut buf = [0u8; 18];
        buf[0] = 0xF0; // valid bit + 0x70
        buf[2] = 0x03; // MEDIUM ERROR
        buf[3..7].copy_from_slice(&12345u32.to_be_bytes());
        buf[12] = 0x11;
        buf[13] = 0x05; // L-EC uncorrectable
        let s = SenseData::parse(&buf).unwrap();
        assert_eq!(s.key, 0x03);
        assert_eq!(s.asc, 0x11);
        assert_eq!(s.ascq, 0x05);
        assert_eq!(s.info, Some(12345));
        assert_eq!(s.classify(), SenseClass::MediumError);
        assert!(s.to_string().contains("03/11/05"));
    }

    #[test]
    fn parse_fixed_sense_css() {
        let mut buf = [0u8; 18];
        buf[0] = 0x70;
        buf[2] = 0x05;
        buf[12] = 0x6F;
        buf[13] = 0x03;
        let s = SenseData::parse(&buf).unwrap();
        assert_eq!(s.classify(), SenseClass::CssProtected);
        assert_eq!(s.info, None);
    }

    #[test]
    fn parse_descriptor_sense() {
        let buf = [
            0x72, 0x05, 0x21, 0x00, 0x00, 0x00, 0x00, 0x0C, // header (add_len=12)
            0x00, 0x0A, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, // info=65536
        ];
        let s = SenseData::parse(&buf).unwrap();
        assert_eq!(s.classify(), SenseClass::LbaOutOfRange);
        assert_eq!(s.info, Some(65536));
    }

    #[test]
    fn parse_short_buffer_returns_none() {
        assert_eq!(SenseData::parse(&[]), None);
        assert_eq!(SenseData::parse(&[0x70, 0x00]), None);
    }
}
