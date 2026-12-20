pub mod media_id;
pub mod mmc;
pub mod sense;
pub mod spti;

pub use sense::{SenseClass, SenseData};
use thiserror::Error;

/// Direction of the SCSI data transfer phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataDirection {
    None,
    In,
    Out,
}

/// Result of executing a single SCSI Command Descriptor Block (CDB).
#[derive(Debug, Clone)]
pub struct ScsiOutcome {
    pub scsi_status: u8,
    pub bytes_transferred: usize,
    pub sense: Option<SenseData>,
}

impl ScsiOutcome {
    pub fn is_ok(&self) -> bool {
        self.scsi_status == 0x00
    }

    #[allow(dead_code)]
    pub fn is_check_condition(&self) -> bool {
        self.scsi_status == 0x02
    }

    #[allow(dead_code)]
    pub fn sense_class(&self) -> SenseClass {
        match &self.sense {
            Some(s) => s.classify(),
            None if self.is_ok() => SenseClass::NoError,
            None => SenseClass::Other,
        }
    }
}

/// Transport-level failures (Windows Win32 / USB bridge / access errors).
#[derive(Debug, Error)]
pub enum ScsiError {
    #[error("Adgang nægtet til drev {path}. Kør DiscReaper som Administrator!")]
    AccessDenied { path: String },

    #[error("Drev {path} blev ikke fundet (Win32 error {code})")]
    DriveNotFound { path: String, code: u32 },

    #[error("Transport/IO-fejl (Win32 error {code}): {message}")]
    Transport {
        code: u32,
        message: String,
        needs_reopen: bool,
    },

    #[error("SCSI CHECK CONDITION: {0}")]
    CheckCondition(SenseData),

    #[error("SCSI fejlstatus 0x{status:02X}{detail}")]
    BadStatus { status: u8, detail: String },

    #[error("Ugyldigt parameter: {0}")]
    InvalidArgument(String),
}

impl ScsiError {
    pub fn from_outcome(outcome: &ScsiOutcome) -> Self {
        if let Some(sense) = outcome.sense {
            Self::CheckCondition(sense)
        } else {
            Self::BadStatus {
                status: outcome.scsi_status,
                detail: String::new(),
            }
        }
    }

    pub fn needs_reopen(&self) -> bool {
        matches!(
            self,
            Self::Transport {
                needs_reopen: true,
                ..
            }
        )
    }

    pub fn sense(&self) -> Option<SenseData> {
        match self {
            Self::CheckCondition(s) => Some(*s),
            _ => None,
        }
    }

    pub fn sense_class(&self) -> Option<SenseClass> {
        self.sense().map(|s| s.classify())
    }
}

/// Abstraction over a raw SCSI pass-through transport so `mmc` and `engine`
/// can be unit-tested with a deterministic mock optical drive.
pub trait ScsiTransport: Send {
    fn device_path(&self) -> &str;

    fn execute(
        &mut self,
        cdb: &[u8],
        direction: DataDirection,
        data: &mut [u8],
        timeout_secs: u32,
    ) -> Result<ScsiOutcome, ScsiError>;

    /// Reopens the underlying device handle after a USB reset or timeout.
    fn reopen(&mut self) -> Result<(), ScsiError>;
}

/// Normalizes user drive input (`E`, `e:`, `E:\`, `\\.\E:`) into `\\.\E:`.
pub fn normalize_drive_path(input: &str) -> Result<String, ScsiError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(ScsiError::InvalidArgument("Tomt drev-navn".into()));
    }
    let upper = trimmed.to_ascii_uppercase();
    if let Some(rest) = upper.strip_prefix(r"\\.\") {
        let letter = rest.trim_end_matches('\\').trim_end_matches(':');
        if letter.len() == 1 && letter.as_bytes()[0].is_ascii_alphabetic() {
            return Ok(format!(r"\\.\{letter}:"));
        }
        if rest.starts_with("CDROM") {
            return Ok(format!(r"\\.\{}", rest.trim_end_matches('\\')));
        }
        return Err(ScsiError::InvalidArgument(format!(
            "Ugyldig enhedssti: {input}"
        )));
    }
    let clean = upper.trim_end_matches('\\').trim_end_matches(':');
    if clean.len() == 1 && clean.as_bytes()[0].is_ascii_alphabetic() {
        Ok(format!(r"\\.\{clean}:"))
    } else {
        Err(ScsiError::InvalidArgument(format!(
            "Ugyldigt drevbogstav: {input} (brug fx E: eller \\\\.\\E:)"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_drive_variants() {
        assert_eq!(normalize_drive_path("e").unwrap(), r"\\.\E:");
        assert_eq!(normalize_drive_path("E:").unwrap(), r"\\.\E:");
        assert_eq!(normalize_drive_path(r"e:\").unwrap(), r"\\.\E:");
        assert_eq!(normalize_drive_path(r"\\.\e:").unwrap(), r"\\.\E:");
        assert_eq!(normalize_drive_path(r"\\.\CdRom0").unwrap(), r"\\.\CDROM0");
        assert!(normalize_drive_path("").is_err());
        assert!(normalize_drive_path("XYZ:").is_err());
    }
}
