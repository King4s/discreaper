#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::ffi::c_void;

#[cfg(target_os = "linux")]
use std::collections::HashSet;
#[cfg(target_os = "linux")]
use std::ffi::CString;
#[cfg(target_os = "linux")]
use std::fs;
#[cfg(target_os = "linux")]
use std::path::Path;

#[cfg(target_os = "linux")]
use discreaper_verified::{
    clamp_sense_len, classify_unix_errno, effective_transferred_bytes, is_valid_cdb_len,
    sg_io_classify_outcome, timeout_secs_to_ms, ERRNO_ACCESS_DENIED, ERRNO_NOT_FOUND,
    ERRNO_REOPEN, OUTCOME_CHECK_CONDITION, OUTCOME_OK, OUTCOME_TRANSPORT_REOPEN, SENSE_BUF_CAP,
};

use crate::scsi::buffer::AlignedBuffer;
use crate::scsi::{DataDirection, ScsiError, ScsiOutcome, ScsiTransport};
#[cfg(target_os = "linux")]
use crate::scsi::SenseData;

pub const SG_IO: u64 = 0x2285;
pub const SG_DXFER_NONE: i32 = -1;
pub const SG_DXFER_TO_DEV: i32 = -2;
pub const SG_DXFER_FROM_DEV: i32 = -3;
pub const SG_DRIVER_SENSE: u16 = 0x08;
pub const SG_DRIVER_STATUS_MASK: u16 = 0x0F;

/// Exact Rust mirror of Linux `<scsi/sg.h>` `struct sg_io_hdr`.
#[repr(C)]
pub struct SgIoHdr {
    pub interface_id: i32,
    pub dxfer_direction: i32,
    pub cmd_len: u8,
    pub mx_sb_len: u8,
    pub iovec_count: u16,
    pub dxfer_len: u32,
    pub dxferp: *mut c_void,
    pub cmdp: *mut u8,
    pub sbp: *mut u8,
    pub timeout: u32,
    pub flags: u32,
    pub pack_id: i32,
    pub usr_ptr: *mut c_void,
    pub status: u8,
    pub masked_status: u8,
    pub msg_status: u8,
    pub sb_len_wr: u8,
    pub host_status: u16,
    pub driver_status: u16,
    pub resid: i32,
    pub duration: u32,
    pub info: u32,
}

impl Default for SgIoHdr {
    fn default() -> Self {
        Self {
            interface_id: b'S' as i32,
            dxfer_direction: SG_DXFER_NONE,
            cmd_len: 0,
            mx_sb_len: 0,
            iovec_count: 0,
            dxfer_len: 0,
            dxferp: std::ptr::null_mut(),
            cmdp: std::ptr::null_mut(),
            sbp: std::ptr::null_mut(),
            timeout: 30_000,
            flags: 0,
            pack_id: 0,
            usr_ptr: std::ptr::null_mut(),
            status: 0,
            masked_status: 0,
            msg_status: 0,
            sb_len_wr: 0,
            host_status: 0,
            driver_status: 0,
            resid: 0,
            duration: 0,
            info: 0,
        }
    }
}

/// Linux `SG_IO` pass-through transport over `/dev/sr*` or `/dev/sg*`.
pub struct SgIoTransport {
    device_path: String,
    #[cfg(target_os = "linux")]
    fd: libc::c_int,
    aligned: AlignedBuffer,
}

unsafe impl Send for SgIoTransport {}

#[cfg(target_os = "linux")]
fn map_linux_errno(errno: i32, path: &str, op: &str) -> ScsiError {
    let class = classify_unix_errno(
        errno == libc::EACCES || errno == libc::EPERM,
        errno == libc::ENOENT || errno == libc::ENXIO || errno == libc::ENODEV,
        errno == libc::EIO
            || errno == libc::ETIMEDOUT
            || errno == libc::EBUSY
            || errno == libc::ESHUTDOWN
            || errno == libc::EPIPE,
    );
    let code = errno.max(0) as u32;
    if class == ERRNO_ACCESS_DENIED {
        ScsiError::AccessDenied {
            path: path.to_string(),
        }
    } else if class == ERRNO_NOT_FOUND {
        ScsiError::DriveNotFound {
            path: path.to_string(),
            code,
        }
    } else {
        ScsiError::Transport {
            code,
            message: format!("{op} failed on {path}: {}", std::io::Error::from_raw_os_error(errno)),
            needs_reopen: class == ERRNO_REOPEN,
        }
    }
}

#[cfg(target_os = "linux")]
fn open_sgio_fd(path: &str) -> Result<libc::c_int, ScsiError> {
    let c_path = CString::new(path)
        .map_err(|_| ScsiError::InvalidArgument(format!("Invalid device path: {path}")))?;
    let base_flags = libc::O_NONBLOCK | libc::O_CLOEXEC;
    let mut fd = unsafe { libc::open(c_path.as_ptr(), libc::O_RDWR | base_flags) };
    if fd < 0 {
        let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
        if errno == libc::EACCES || errno == libc::EROFS {
            fd = unsafe { libc::open(c_path.as_ptr(), libc::O_RDONLY | base_flags) };
        }
        if fd < 0 {
            let final_err = std::io::Error::last_os_error().raw_os_error().unwrap_or(errno);
            return Err(map_linux_errno(final_err, path, "open"));
        }
    }
    Ok(fd)
}

impl SgIoTransport {
    #[cfg(target_os = "linux")]
    pub fn open(device_path: &str) -> Result<Self, ScsiError> {
        let fd = open_sgio_fd(device_path)?;
        Ok(Self {
            device_path: device_path.to_string(),
            fd,
            aligned: AlignedBuffer::new(64 * 1024),
        })
    }

    #[cfg(not(target_os = "linux"))]
    pub fn open(device_path: &str) -> Result<Self, ScsiError> {
        Err(ScsiError::Transport {
            code: 0,
            message: format!("SG_IO requires Linux (device {device_path})"),
            needs_reopen: false,
        })
    }
}

#[cfg(target_os = "linux")]
impl Drop for SgIoTransport {
    fn drop(&mut self) {
        if self.fd >= 0 {
            unsafe {
                libc::close(self.fd);
            }
            self.fd = -1;
        }
    }
}

impl ScsiTransport for SgIoTransport {
    fn device_path(&self) -> &str {
        &self.device_path
    }

    #[cfg(target_os = "linux")]
    fn execute(
        &mut self,
        cdb: &[u8],
        direction: DataDirection,
        data: &mut [u8],
        timeout_secs: u32,
    ) -> Result<ScsiOutcome, ScsiError> {
        if !is_valid_cdb_len(cdb.len() as u32) {
            return Err(ScsiError::InvalidArgument(format!(
                "Invalid CDB length {}",
                cdb.len()
            )));
        }

        let mut cdb_buf = [0u8; 16];
        cdb_buf[..cdb.len()].copy_from_slice(cdb);
        let mut sense_buf = [0u8; SENSE_BUF_CAP as usize];

        let transfer_len = data.len();
        let dxferp = if transfer_len > 0 {
            self.aligned.ensure_len(transfer_len);
            if direction == DataDirection::Out {
                self.aligned[..transfer_len].copy_from_slice(data);
            }
            self.aligned.as_mut_ptr()
        } else {
            std::ptr::null_mut()
        };

        let mut hdr = SgIoHdr {
            interface_id: b'S' as i32,
            dxfer_direction: match direction {
                DataDirection::None => SG_DXFER_NONE,
                DataDirection::In => SG_DXFER_FROM_DEV,
                DataDirection::Out => SG_DXFER_TO_DEV,
            },
            cmd_len: cdb.len() as u8,
            mx_sb_len: sense_buf.len() as u8,
            dxfer_len: transfer_len as u32,
            dxferp,
            cmdp: cdb_buf.as_mut_ptr(),
            sbp: sense_buf.as_mut_ptr(),
            timeout: timeout_secs_to_ms(timeout_secs),
            ..SgIoHdr::default()
        };

        let mut rc = unsafe { libc::ioctl(self.fd, SG_IO as libc::Ioctl, &mut hdr) };
        if rc < 0 {
            let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            if err == libc::EINTR {
                rc = unsafe { libc::ioctl(self.fd, SG_IO as libc::Ioctl, &mut hdr) };
            }
        }
        if rc < 0 {
            let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            return Err(map_linux_errno(errno, &self.device_path, "ioctl(SG_IO)"));
        }

        let sense_len = clamp_sense_len(hdr.sb_len_wr as u32, SENSE_BUF_CAP) as usize;
        let driver_code = hdr.driver_status & SG_DRIVER_STATUS_MASK;
        let driver_has_sense = driver_code == SG_DRIVER_SENSE;
        let driver_err_non_sense = driver_code != 0 && !driver_has_sense;
        let parsed_sense = if sense_len > 0 {
            SenseData::parse(&sense_buf[..sense_len])
        } else {
            None
        };
        let has_nonzero_sense_key = parsed_sense.is_some_and(|s| s.key != 0);

        let outcome_class = sg_io_classify_outcome(
            hdr.status as u32,
            hdr.host_status as u32,
            driver_has_sense,
            driver_err_non_sense,
            sense_len as u32,
            has_nonzero_sense_key,
        );

        let resid_nonneg = hdr.resid.max(0) as u32;
        let actual_len =
            effective_transferred_bytes(transfer_len as u32, resid_nonneg) as usize;
        if direction == DataDirection::In && actual_len > 0 {
            data[..actual_len].copy_from_slice(&self.aligned[..actual_len]);
        }

        if outcome_class == OUTCOME_TRANSPORT_REOPEN {
            return Err(ScsiError::Transport {
                code: hdr.host_status as u32,
                message: format!(
                    "SG_IO host_status=0x{:04X} on {}",
                    hdr.host_status, self.device_path
                ),
                needs_reopen: true,
            });
        }
        if outcome_class == 4 {
            return Err(ScsiError::Transport {
                code: ((hdr.host_status as u32) << 16) | (hdr.driver_status as u32),
                message: format!(
                    "SG_IO error (host_status=0x{:04X}, driver_status=0x{:04X}) on {}",
                    hdr.host_status, hdr.driver_status, self.device_path
                ),
                needs_reopen: false,
            });
        }

        let scsi_status = if outcome_class == OUTCOME_CHECK_CONDITION {
            0x02
        } else if outcome_class == OUTCOME_OK {
            0x00
        } else {
            hdr.status
        };

        Ok(ScsiOutcome {
            scsi_status,
            bytes_transferred: actual_len,
            sense: if scsi_status != 0 {
                parsed_sense
            } else {
                None
            },
        })
    }

    #[cfg(not(target_os = "linux"))]
    fn execute(
        &mut self,
        _cdb: &[u8],
        _direction: DataDirection,
        _data: &mut [u8],
        _timeout_secs: u32,
    ) -> Result<ScsiOutcome, ScsiError> {
        Err(ScsiError::Transport {
            code: 0,
            message: "SG_IO requires Linux".into(),
            needs_reopen: false,
        })
    }

    #[cfg(target_os = "linux")]
    fn reopen(&mut self) -> Result<(), ScsiError> {
        if self.fd >= 0 {
            unsafe {
                libc::close(self.fd);
            }
            self.fd = -1;
        }
        self.fd = open_sgio_fd(&self.device_path)?;
        Ok(())
    }

    #[cfg(not(target_os = "linux"))]
    fn reopen(&mut self) -> Result<(), ScsiError> {
        Err(ScsiError::Transport {
            code: 0,
            message: "SG_IO requires Linux".into(),
            needs_reopen: false,
        })
    }
}

/// Enumerates optical drives on Linux (`/dev/sr0`, `/dev/sr1`, ...).
#[cfg(target_os = "linux")]
pub fn enumerate_linux_optical_drives() -> Vec<String> {
    let mut found: Vec<(u32, String)> = Vec::new();
    let mut seen_canon = HashSet::new();

    if let Ok(entries) = fs::read_dir("/sys/class/block") {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if let Some(num_str) = name.strip_prefix("sr") {
                if !num_str.is_empty() && num_str.bytes().all(|b| b.is_ascii_digit()) {
                    if let Ok(idx) = num_str.parse::<u32>() {
                        let dev = format!("/dev/{name}");
                        if Path::new(&dev).exists() {
                            let canon = fs::canonicalize(&dev).unwrap_or_else(|_| dev.clone().into());
                            if seen_canon.insert(canon) {
                                found.push((idx, dev));
                            }
                        }
                    }
                }
            }
        }
    }

    if found.is_empty() {
        for idx in 0..16u32 {
            let dev = format!("/dev/sr{idx}");
            if Path::new(&dev).exists() {
                let canon = fs::canonicalize(&dev).unwrap_or_else(|_| dev.clone().into());
                if seen_canon.insert(canon) {
                    found.push((idx, dev));
                }
            }
        }
        let cdrom = "/dev/cdrom";
        if Path::new(cdrom).exists() {
            let canon = fs::canonicalize(cdrom).unwrap_or_else(|_| cdrom.into());
            if seen_canon.insert(canon) {
                found.push((u32::MAX, cdrom.to_string()));
            }
        }
    }

    found.sort_by_key(|(idx, _)| *idx);
    found.into_iter().map(|(_, dev)| dev).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_sg_io_hdr_layout() {
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(std::mem::size_of::<SgIoHdr>(), 88);
            assert_eq!(std::mem::offset_of!(SgIoHdr, dxfer_len), 12);
            assert_eq!(std::mem::offset_of!(SgIoHdr, dxferp), 16);
            assert_eq!(std::mem::offset_of!(SgIoHdr, cmdp), 24);
            assert_eq!(std::mem::offset_of!(SgIoHdr, sbp), 32);
            assert_eq!(std::mem::offset_of!(SgIoHdr, timeout), 40);
            assert_eq!(std::mem::offset_of!(SgIoHdr, status), 64);
            assert_eq!(std::mem::offset_of!(SgIoHdr, host_status), 68);
            assert_eq!(std::mem::offset_of!(SgIoHdr, driver_status), 70);
            assert_eq!(std::mem::offset_of!(SgIoHdr, resid), 72);
        }
        #[cfg(target_pointer_width = "32")]
        {
            assert_eq!(std::mem::size_of::<SgIoHdr>(), 64);
        }
    }
}
