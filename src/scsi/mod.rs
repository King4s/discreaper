pub mod buffer;
pub mod iokit;
pub mod iokit_ffi;
pub mod media_id;
pub mod mmc;
pub mod sense;
pub mod sgio;
pub mod spti;

pub use buffer::atomic_replace_file;
pub use sense::{SenseClass, SenseData};
use thiserror::Error;

#[cfg(windows)]
pub type NativeScsiTransport = spti::SptiTransport;
#[cfg(target_os = "linux")]
pub type NativeScsiTransport = sgio::SgIoTransport;
#[cfg(target_os = "macos")]
pub type NativeScsiTransport = iokit::IokitTransport;
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub type NativeScsiTransport = spti::SptiTransport;

/// Enumerates optical drives on the current operating system.
pub fn enumerate_optical_drives() -> Vec<String> {
    #[cfg(windows)]
    {
        spti::enumerate_windows_optical_drives()
    }
    #[cfg(target_os = "linux")]
    {
        sgio::enumerate_linux_optical_drives()
    }
    #[cfg(target_os = "macos")]
    {
        iokit::enumerate_macos_optical_drives()
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        Vec::new()
    }
}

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

/// Transport-level failures (OS pass-through / USB bridge / access errors).
#[derive(Debug, Error)]
pub enum ScsiError {
    #[error("Access denied to drive {path}")]
    AccessDenied { path: String },

    #[error("Drive {path} not found (OS error {code})")]
    DriveNotFound { path: String, code: u32 },

    #[error("Transport/IO error (OS error {code}): {message}")]
    Transport {
        code: u32,
        message: String,
        needs_reopen: bool,
    },

    #[error("SCSI CHECK CONDITION: {0}")]
    CheckCondition(SenseData),

    #[error("SCSI error status 0x{status:02X}{detail}")]
    BadStatus { status: u8, detail: String },

    #[error("Invalid parameter: {0}")]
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

/// Normalizes Windows drive input (`E`, `e:`, `E:\`, `\\.\E:`) into `\\.\E:`.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn normalize_windows_drive_path(input: &str) -> Result<String, ScsiError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(ScsiError::InvalidArgument("Empty drive name".into()));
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
            "Invalid device path: {input}"
        )));
    }
    let clean = upper.trim_end_matches('\\').trim_end_matches(':');
    if clean.len() == 1 && clean.as_bytes()[0].is_ascii_alphabetic() {
        Ok(format!(r"\\.\{clean}:"))
    } else {
        Err(ScsiError::InvalidArgument(format!(
            "Invalid drive letter: {input} (use e.g. E: or \\\\.\\E:)"
        )))
    }
}

/// Normalizes Linux optical device input (`sr0`, `cdrom`, `/dev/sr0`, `/dev/sg2`).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn normalize_linux_drive_path(input: &str) -> Result<String, ScsiError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(ScsiError::InvalidArgument("Empty drive path".into()));
    }
    if trimmed.starts_with("/dev/") {
        return Ok(trimmed.to_string());
    }
    if trimmed.starts_with("sr")
        || trimmed.starts_with("sg")
        || trimmed.starts_with("cdrom")
        || trimmed.starts_with("dvd")
    {
        return Ok(format!("/dev/{trimmed}"));
    }
    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(format!("/dev/sr{trimmed}"));
    }
    Err(ScsiError::InvalidArgument(format!(
        "Invalid Linux optical device: {input} (use e.g. /dev/sr0 or sr0)"
    )))
}

/// Normalizes macOS optical device input (`optical0`, `iokit:0`, `disk2`, `/dev/rdisk2`).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn normalize_macos_drive_path(input: &str) -> Result<String, ScsiError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(ScsiError::InvalidArgument("Empty drive path".into()));
    }
    if let Some(rest) = trimmed.strip_prefix("optical") {
        if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(format!("optical{rest}"));
        }
    }
    if let Some(rest) = trimmed.strip_prefix("iokit:") {
        if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(format!("optical{rest}"));
        }
    }
    if let Some(rest) = trimmed.strip_prefix("/dev/rdisk") {
        if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(format!("/dev/rdisk{rest}"));
        }
    }
    if let Some(rest) = trimmed.strip_prefix("/dev/disk") {
        if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(format!("/dev/rdisk{rest}"));
        }
    }
    if let Some(rest) = trimmed.strip_prefix("rdisk") {
        if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(format!("/dev/rdisk{rest}"));
        }
    }
    if let Some(rest) = trimmed.strip_prefix("disk") {
        if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(format!("/dev/rdisk{rest}"));
        }
    }
    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(format!("optical{trimmed}"));
    }
    Err(ScsiError::InvalidArgument(format!(
        "Invalid macOS optical device: {input} (use e.g. /dev/rdisk2, disk2, or optical0)"
    )))
}

/// Normalizes user drive input for the current operating system.
pub fn normalize_drive_path(input: &str) -> Result<String, ScsiError> {
    #[cfg(windows)]
    {
        normalize_windows_drive_path(input)
    }
    #[cfg(target_os = "linux")]
    {
        normalize_linux_drive_path(input)
    }
    #[cfg(target_os = "macos")]
    {
        normalize_macos_drive_path(input)
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        normalize_windows_drive_path(input)
    }
}

/// Returns `true` if `s` looks like a live optical drive identifier on any supported OS.
pub fn looks_like_drive_path(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() {
        return false;
    }
    // Windows drive letters / device paths
    if t.starts_with(r"\\.\") || (t.len() <= 3 && t.ends_with(':')) {
        return true;
    }
    // Linux optical device nodes
    if t.starts_with("/dev/sr")
        || t.starts_with("/dev/sg")
        || t.starts_with("/dev/cdrom")
        || t.starts_with("/dev/dvd")
    {
        return true;
    }
    // macOS optical device selectors / BSD raw disk nodes
    if t.starts_with("/dev/rdisk")
        || t.starts_with("/dev/disk")
        || t.starts_with("optical")
        || t.starts_with("iokit:")
    {
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_windows_variants() {
        assert_eq!(normalize_windows_drive_path("e").unwrap(), r"\\.\E:");
        assert_eq!(normalize_windows_drive_path("E:").unwrap(), r"\\.\E:");
        assert_eq!(normalize_windows_drive_path(r"e:\").unwrap(), r"\\.\E:");
        assert_eq!(normalize_windows_drive_path(r"\\.\e:").unwrap(), r"\\.\E:");
        assert_eq!(
            normalize_windows_drive_path(r"\\.\CdRom0").unwrap(),
            r"\\.\CDROM0"
        );
        assert!(normalize_windows_drive_path("").is_err());
        assert!(normalize_windows_drive_path("XYZ:").is_err());
    }

    #[test]
    fn normalize_linux_variants() {
        assert_eq!(normalize_linux_drive_path("/dev/sr0").unwrap(), "/dev/sr0");
        assert_eq!(normalize_linux_drive_path("sr1").unwrap(), "/dev/sr1");
        assert_eq!(normalize_linux_drive_path("cdrom").unwrap(), "/dev/cdrom");
        assert_eq!(normalize_linux_drive_path("sg2").unwrap(), "/dev/sg2");
        assert_eq!(normalize_linux_drive_path("0").unwrap(), "/dev/sr0");
        assert!(normalize_linux_drive_path("").is_err());
        assert!(normalize_linux_drive_path("foo.iso").is_err());
    }

    #[test]
    fn normalize_macos_variants() {
        assert_eq!(
            normalize_macos_drive_path("/dev/rdisk2").unwrap(),
            "/dev/rdisk2"
        );
        assert_eq!(
            normalize_macos_drive_path("/dev/disk2").unwrap(),
            "/dev/rdisk2"
        );
        assert_eq!(normalize_macos_drive_path("disk3").unwrap(), "/dev/rdisk3");
        assert_eq!(normalize_macos_drive_path("optical0").unwrap(), "optical0");
        assert_eq!(normalize_macos_drive_path("iokit:1").unwrap(), "optical1");
        assert_eq!(normalize_macos_drive_path("0").unwrap(), "optical0");
        assert!(normalize_macos_drive_path("").is_err());
        assert!(normalize_macos_drive_path("foo.iso").is_err());
    }

    #[test]
    fn looks_like_drive_path_all_os() {
        assert!(looks_like_drive_path("E:"));
        assert!(looks_like_drive_path(r"\\.\E:"));
        assert!(looks_like_drive_path("/dev/sr0"));
        assert!(looks_like_drive_path("/dev/cdrom"));
        assert!(looks_like_drive_path("/dev/rdisk2"));
        assert!(looks_like_drive_path("optical0"));
        assert!(looks_like_drive_path("iokit:0"));
        assert!(!looks_like_drive_path("/home/user/disc.iso"));
        assert!(!looks_like_drive_path("vacation.iso"));
    }
}
