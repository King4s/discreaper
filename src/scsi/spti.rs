#![cfg_attr(not(windows), allow(dead_code))]

use std::ffi::c_void;
use std::ptr;

use crate::scsi::buffer::AlignedBuffer;
use crate::scsi::{DataDirection, ScsiError, ScsiOutcome, ScsiTransport};
#[cfg(windows)]
use crate::scsi::SenseData;
use discreaper_verified::{is_valid_cdb_len, clamp_timeout_secs, SENSE_BUF_CAP};

#[cfg(windows)]
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_DEVICE_NOT_CONNECTED,
    ERROR_FILE_NOT_FOUND, ERROR_GEN_FAILURE, ERROR_IO_DEVICE, ERROR_PATH_NOT_FOUND,
    ERROR_SEM_TIMEOUT, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
};
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, GetDriveTypeW, GetLogicalDrives, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
#[cfg(windows)]
use windows_sys::Win32::System::IO::DeviceIoControl;

#[cfg_attr(not(windows), allow(dead_code))]
pub const IOCTL_SCSI_PASS_THROUGH_DIRECT: u32 = 0x0004_D014;
#[cfg_attr(not(windows), allow(dead_code))]
pub const SCSI_IOCTL_DATA_OUT: u8 = 0;
#[cfg_attr(not(windows), allow(dead_code))]
pub const SCSI_IOCTL_DATA_IN: u8 = 1;
pub const SCSI_IOCTL_DATA_UNSPECIFIED: u8 = 2;
pub const SENSE_BUF_LEN: usize = SENSE_BUF_CAP as usize;

/// Exact Rust mirror of Win32 `SCSI_PASS_THROUGH_DIRECT` (`ntddscsi.h`).
#[repr(C)]
pub struct ScsiPassThroughDirect {
    pub length: u16,
    pub scsi_status: u8,
    pub path_id: u8,
    pub target_id: u8,
    pub lun: u8,
    pub cdb_length: u8,
    pub sense_info_length: u8,
    pub data_in: u8,
    pub data_transfer_length: u32,
    pub time_out_value: u32,
    pub data_buffer: *mut c_void,
    pub sense_info_offset: u32,
    pub cdb: [u8; 16],
}

/// Wrapper struct embedding the sense buffer directly after `ScsiPassThroughDirect`.
#[repr(C)]
pub struct ScsiPassThroughDirectWithBuffer {
    pub sptd: ScsiPassThroughDirect,
    pub sense_buf: [u8; SENSE_BUF_LEN],
}

impl Default for ScsiPassThroughDirectWithBuffer {
    fn default() -> Self {
        let sense_offset = std::mem::offset_of!(Self, sense_buf) as u32;
        Self {
            sptd: ScsiPassThroughDirect {
                length: std::mem::size_of::<ScsiPassThroughDirect>() as u16,
                scsi_status: 0,
                path_id: 0,
                target_id: 0,
                lun: 0,
                cdb_length: 0,
                sense_info_length: SENSE_BUF_LEN as u8,
                data_in: SCSI_IOCTL_DATA_UNSPECIFIED,
                data_transfer_length: 0,
                time_out_value: 30,
                data_buffer: ptr::null_mut(),
                sense_info_offset: sense_offset,
                cdb: [0u8; 16],
            },
            sense_buf: [0u8; SENSE_BUF_LEN],
        }
    }
}

/// Windows SPTI pass-through transport over `\\.\X:`.
#[cfg_attr(not(windows), allow(dead_code))]
pub struct SptiTransport {
    device_path: String,
    #[cfg(windows)]
    handle: HANDLE,
    aligned: AlignedBuffer,
}

unsafe impl Send for SptiTransport {}

#[cfg(windows)]
fn to_wide_null(s: &str) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(windows)]
fn open_device_handle(path: &str) -> Result<HANDLE, ScsiError> {
    let wide = to_wide_null(path);
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            ptr::null(),
            OPEN_EXISTING,
            0,
            ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        let code = unsafe { GetLastError() };
        return Err(match code {
            ERROR_ACCESS_DENIED => ScsiError::AccessDenied {
                path: path.to_string(),
            },
            ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => ScsiError::DriveNotFound {
                path: path.to_string(),
                code,
            },
            _ => ScsiError::Transport {
                code,
                message: format!("CreateFileW({path}) failed"),
                needs_reopen: false,
            },
        });
    }
    Ok(handle)
}

#[cfg(windows)]
fn is_reopen_error(code: u32) -> bool {
    matches!(
        code,
        ERROR_IO_DEVICE | ERROR_SEM_TIMEOUT | ERROR_GEN_FAILURE | ERROR_DEVICE_NOT_CONNECTED
    )
}

impl SptiTransport {
    #[cfg(windows)]
    pub fn open(device_path: &str) -> Result<Self, ScsiError> {
        let handle = open_device_handle(device_path)?;
        Ok(Self {
            device_path: device_path.to_string(),
            handle,
            aligned: AlignedBuffer::new(64 * 1024),
        })
    }

    #[cfg(not(windows))]
    #[allow(dead_code)]
    pub fn open(device_path: &str) -> Result<Self, ScsiError> {
        Err(ScsiError::Transport {
            code: 0,
            message: format!("SPTI requires Windows (device {device_path})"),
            needs_reopen: false,
        })
    }
}

#[cfg(windows)]
impl Drop for SptiTransport {
    fn drop(&mut self) {
        if self.handle != INVALID_HANDLE_VALUE && !self.handle.is_null() {
            unsafe {
                CloseHandle(self.handle);
            }
            self.handle = INVALID_HANDLE_VALUE;
        }
    }
}

impl ScsiTransport for SptiTransport {
    fn device_path(&self) -> &str {
        &self.device_path
    }

    #[cfg(windows)]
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

        let mut req = ScsiPassThroughDirectWithBuffer::default();
        req.sptd.cdb_length = cdb.len() as u8;
        req.sptd.cdb[..cdb.len()].copy_from_slice(cdb);
        req.sptd.time_out_value = clamp_timeout_secs(timeout_secs);

        let transfer_len = data.len();
        req.sptd.data_transfer_length = transfer_len as u32;
        req.sptd.data_in = match direction {
            DataDirection::None => SCSI_IOCTL_DATA_UNSPECIFIED,
            DataDirection::In => SCSI_IOCTL_DATA_IN,
            DataDirection::Out => SCSI_IOCTL_DATA_OUT,
        };

        if transfer_len > 0 {
            self.aligned.ensure_len(transfer_len);
            if direction == DataDirection::Out {
                self.aligned[..transfer_len].copy_from_slice(data);
            }
            req.sptd.data_buffer = self.aligned.as_mut_ptr();
        } else {
            req.sptd.data_buffer = ptr::null_mut();
        }

        let mut bytes_returned: u32 = 0;
        let struct_size = std::mem::size_of::<ScsiPassThroughDirectWithBuffer>() as u32;
        let ok = unsafe {
            DeviceIoControl(
                self.handle,
                IOCTL_SCSI_PASS_THROUGH_DIRECT,
                &mut req as *mut _ as *mut c_void,
                struct_size,
                &mut req as *mut _ as *mut c_void,
                struct_size,
                &mut bytes_returned,
                ptr::null_mut(),
            )
        };

        if ok == 0 {
            let code = unsafe { GetLastError() };
            return Err(ScsiError::Transport {
                code,
                message: format!("DeviceIoControl(SPTI) failed on {}", self.device_path),
                needs_reopen: is_reopen_error(code),
            });
        }

        let actual_len = (req.sptd.data_transfer_length as usize).min(transfer_len);
        if direction == DataDirection::In && actual_len > 0 {
            data[..actual_len].copy_from_slice(&self.aligned[..actual_len]);
        }

        let sense = if req.sptd.scsi_status != 0 {
            SenseData::parse(&req.sense_buf)
        } else {
            None
        };

        Ok(ScsiOutcome {
            scsi_status: req.sptd.scsi_status,
            bytes_transferred: actual_len,
            sense,
        })
    }

    #[cfg(not(windows))]
    fn execute(
        &mut self,
        _cdb: &[u8],
        _direction: DataDirection,
        _data: &mut [u8],
        _timeout_secs: u32,
    ) -> Result<ScsiOutcome, ScsiError> {
        let _ = (is_valid_cdb_len(0), clamp_timeout_secs(0));
        Err(ScsiError::Transport {
            code: 0,
            message: "SPTI requires Windows".into(),
            needs_reopen: false,
        })
    }

    #[cfg(windows)]
    fn reopen(&mut self) -> Result<(), ScsiError> {
        if self.handle != INVALID_HANDLE_VALUE && !self.handle.is_null() {
            unsafe {
                CloseHandle(self.handle);
            }
            self.handle = INVALID_HANDLE_VALUE;
        }
        self.handle = open_device_handle(&self.device_path)?;
        Ok(())
    }

    #[cfg(not(windows))]
    fn reopen(&mut self) -> Result<(), ScsiError> {
        Err(ScsiError::Transport {
            code: 0,
            message: "SPTI requires Windows".into(),
            needs_reopen: false,
        })
    }
}

/// Enumerates optical drive roots (e.g. `E:`) via `GetLogicalDrives` + `GetDriveTypeW`.
#[cfg(windows)]
pub fn enumerate_windows_optical_drives() -> Vec<String> {
    const DRIVE_CDROM: u32 = 5;
    let mask = unsafe { GetLogicalDrives() };
    let mut drives = Vec::new();
    for i in 0..26u32 {
        if (mask & (1 << i)) != 0 {
            let letter = (b'A' + i as u8) as char;
            let root = format!("{letter}:\\");
            let wide = to_wide_null(&root);
            if unsafe { GetDriveTypeW(wide.as_ptr()) } == DRIVE_CDROM {
                drives.push(format!("{letter}:"));
            }
        }
    }
    drives
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_spti_struct_layout() {
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(std::mem::size_of::<ScsiPassThroughDirect>(), 56);
            assert_eq!(
                std::mem::offset_of!(ScsiPassThroughDirect, data_transfer_length),
                12
            );
            assert_eq!(
                std::mem::offset_of!(ScsiPassThroughDirect, time_out_value),
                16
            );
            assert_eq!(std::mem::offset_of!(ScsiPassThroughDirect, data_buffer), 24);
            assert_eq!(
                std::mem::offset_of!(ScsiPassThroughDirect, sense_info_offset),
                32
            );
            assert_eq!(std::mem::offset_of!(ScsiPassThroughDirect, cdb), 36);
        }
        #[cfg(target_pointer_width = "32")]
        {
            assert_eq!(std::mem::size_of::<ScsiPassThroughDirect>(), 44);
            assert_eq!(
                std::mem::offset_of!(ScsiPassThroughDirect, data_transfer_length),
                12
            );
            assert_eq!(
                std::mem::offset_of!(ScsiPassThroughDirect, time_out_value),
                16
            );
            assert_eq!(std::mem::offset_of!(ScsiPassThroughDirect, data_buffer), 20);
            assert_eq!(
                std::mem::offset_of!(ScsiPassThroughDirect, sense_info_offset),
                24
            );
            assert_eq!(std::mem::offset_of!(ScsiPassThroughDirect, cdb), 28);
        }

        let wrapped = ScsiPassThroughDirectWithBuffer::default();
        assert_eq!(
            wrapped.sptd.sense_info_offset as usize,
            std::mem::offset_of!(ScsiPassThroughDirectWithBuffer, sense_buf)
        );
    }
}
