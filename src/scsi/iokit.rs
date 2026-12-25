#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use crate::scsi::buffer::AlignedBuffer;
use crate::scsi::{DataDirection, ScsiError, ScsiOutcome, ScsiTransport};

#[cfg(target_os = "macos")]
use std::ffi::{c_void, CStr, CString};
#[cfg(target_os = "macos")]
use std::process::Command;
#[cfg(target_os = "macos")]
use std::ptr;

#[cfg(target_os = "macos")]
use discreaper_verified::{
    is_valid_cdb_len, macos_classify_outcome, timeout_secs_to_ms, OUTCOME_CHECK_CONDITION,
    OUTCOME_OK, OUTCOME_TRANSPORT_REOPEN,
};
#[cfg(target_os = "macos")]
use crate::scsi::iokit_ffi::{
    sys as ffi, IUnknownVtbl, IoVirtualRange, MmcDeviceInterface, ScsiTaskDeviceInterface,
    K_IOCF_PLUGIN_INTERFACE_ID, K_IO_MMC_DEVICE_INTERFACE_ID,
    K_IO_MMC_DEVICE_USER_CLIENT_TYPE_ID, K_IO_RETURN_BUSY, K_IO_RETURN_EXCLUSIVE_ACCESS,
    K_IO_RETURN_NOT_PRIVILEGED, K_IO_RETURN_SUCCESS, K_IO_SCSI_DATA_TRANSFER_NONE,
    K_IO_SCSI_DATA_TRANSFER_TO_INITIATOR, K_IO_SCSI_DATA_TRANSFER_TO_TARGET,
    K_IO_SCSI_TASK_DEVICE_INTERFACE_ID, K_IO_SCSI_TASK_DEVICE_USER_CLIENT_TYPE_ID,
};
#[cfg(target_os = "macos")]
use crate::scsi::SenseData;

/// macOS IOKit `SCSITaskDeviceInterface` raw SCSI transport.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub struct IokitTransport {
    device_path: String,
    #[cfg(target_os = "macos")]
    plug_in: *mut *mut IUnknownVtbl,
    #[cfg(target_os = "macos")]
    mmc_iface: *mut *mut MmcDeviceInterface,
    #[cfg(target_os = "macos")]
    task_device: *mut *mut ScsiTaskDeviceInterface,
    #[cfg(target_os = "macos")]
    exclusive_held: bool,
    aligned: AlignedBuffer,
}

unsafe impl Send for IokitTransport {}

#[cfg(target_os = "macos")]
unsafe fn find_bsd_name(service: ffi::IoObjectT) -> Option<String> {
    let plane = CString::new("IOService").ok()?;
    let key_c = CString::new("BSD Name").ok()?;
    let key =
        ffi::CFStringCreateWithCString(ptr::null(), key_c.as_ptr(), ffi::K_CF_STRING_ENCODING_UTF8);
    if key.is_null() {
        return None;
    }
    let mut iter: ffi::IoIteratorT = 0;
    let mut result = None;
    let kr = ffi::IORegistryEntryCreateIterator(
        service,
        plane.as_ptr(),
        ffi::K_IO_REGISTRY_ITERATE_RECURSIVELY,
        &mut iter,
    );
    if kr == K_IO_RETURN_SUCCESS && iter != 0 {
        loop {
            let child = ffi::IOIteratorNext(iter);
            if child == 0 {
                break;
            }
            let prop = ffi::IORegistryEntryCreateCFProperty(child, key, ptr::null(), 0);
            if !prop.is_null() {
                if ffi::CFGetTypeID(prop) == ffi::CFStringGetTypeID() {
                    let mut buf = [0i8; 128];
                    if ffi::CFStringGetCString(
                        prop,
                        buf.as_mut_ptr(),
                        buf.len() as isize,
                        ffi::K_CF_STRING_ENCODING_UTF8,
                    ) != 0
                    {
                        let s = CStr::from_ptr(buf.as_ptr()).to_string_lossy().to_string();
                        if !s.is_empty() {
                            result = Some(s);
                        }
                    }
                }
                ffi::CFRelease(prop);
            }
            ffi::IOObjectRelease(child);
            if result.is_some() {
                break;
            }
        }
        ffi::IOObjectRelease(iter);
    }
    ffi::CFRelease(key);
    result
}

#[cfg(target_os = "macos")]
pub fn enumerate_macos_optical_drives() -> Vec<String> {
    let mut drives = Vec::new();
    let Ok(cls) = CString::new("IOSCSIMultimediaCommandsDevice") else {
        return drives;
    };
    unsafe {
        let matching = ffi::IOServiceMatching(cls.as_ptr());
        if matching.is_null() {
            return drives;
        }
        let mut iter: ffi::IoIteratorT = 0;
        if ffi::IOServiceGetMatchingServices(0, matching, &mut iter) != K_IO_RETURN_SUCCESS
            || iter == 0
        {
            return drives;
        }
        let mut idx = 0usize;
        loop {
            let service = ffi::IOIteratorNext(iter);
            if service == 0 {
                break;
            }
            if let Some(bsd) = find_bsd_name(service) {
                drives.push(format!("/dev/r{bsd}"));
            } else {
                drives.push(format!("optical{idx}"));
            }
            ffi::IOObjectRelease(service);
            idx += 1;
        }
        ffi::IOObjectRelease(iter);
    }
    drives
}

#[cfg(target_os = "macos")]
unsafe fn resolve_mmc_service(path: &str) -> Result<(ffi::IoServiceT, Option<String>), ScsiError> {
    let cls = CString::new("IOSCSIMultimediaCommandsDevice").unwrap();
    if let Some(idx_str) = path
        .strip_prefix("optical")
        .or_else(|| path.strip_prefix("iokit:"))
    {
        let target_idx: usize = idx_str.parse().map_err(|_| {
            ScsiError::InvalidArgument(format!("Invalid macOS optical device selector: {path}"))
        })?;
        let matching = ffi::IOServiceMatching(cls.as_ptr());
        if matching.is_null() {
            return Err(ScsiError::DriveNotFound {
                path: path.to_string(),
                code: 0,
            });
        }
        let mut iter: ffi::IoIteratorT = 0;
        if ffi::IOServiceGetMatchingServices(0, matching, &mut iter) != K_IO_RETURN_SUCCESS
            || iter == 0
        {
            return Err(ScsiError::DriveNotFound {
                path: path.to_string(),
                code: 0,
            });
        }
        let mut idx = 0usize;
        loop {
            let svc = ffi::IOIteratorNext(iter);
            if svc == 0 {
                break;
            }
            if idx == target_idx {
                let bsd = find_bsd_name(svc);
                ffi::IOObjectRelease(iter);
                return Ok((svc, bsd));
            }
            ffi::IOObjectRelease(svc);
            idx += 1;
        }
        ffi::IOObjectRelease(iter);
        return Err(ScsiError::DriveNotFound {
            path: path.to_string(),
            code: 0,
        });
    }

    let bsd = path
        .strip_prefix("/dev/r")
        .or_else(|| path.strip_prefix("/dev/"))
        .unwrap_or(path);
    let bsd_c = CString::new(bsd)
        .map_err(|_| ScsiError::InvalidArgument(format!("Invalid BSD disk name: {path}")))?;
    let matching = ffi::IOBSDNameMatching(0, 0, bsd_c.as_ptr());
    if matching.is_null() {
        return Err(ScsiError::DriveNotFound {
            path: path.to_string(),
            code: 0,
        });
    }
    let entry = ffi::IOServiceGetMatchingService(0, matching);
    if entry == 0 {
        return Err(ScsiError::DriveNotFound {
            path: path.to_string(),
            code: 0,
        });
    }
    if ffi::IOObjectConformsTo(entry, cls.as_ptr()) != 0 {
        return Ok((entry, Some(bsd.to_string())));
    }
    let plane = CString::new("IOService").unwrap();
    let mut iter: ffi::IoIteratorT = 0;
    let kr = ffi::IORegistryEntryCreateIterator(
        entry,
        plane.as_ptr(),
        ffi::K_IO_REGISTRY_ITERATE_PARENTS | ffi::K_IO_REGISTRY_ITERATE_RECURSIVELY,
        &mut iter,
    );
    ffi::IOObjectRelease(entry);
    if kr != K_IO_RETURN_SUCCESS || iter == 0 {
        return Err(ScsiError::DriveNotFound {
            path: path.to_string(),
            code: kr as u32,
        });
    }
    loop {
        let parent = ffi::IOIteratorNext(iter);
        if parent == 0 {
            break;
        }
        if ffi::IOObjectConformsTo(parent, cls.as_ptr()) != 0 {
            ffi::IOObjectRelease(iter);
            return Ok((parent, Some(bsd.to_string())));
        }
        ffi::IOObjectRelease(parent);
    }
    ffi::IOObjectRelease(iter);
    Err(ScsiError::DriveNotFound {
        path: path.to_string(),
        code: 0,
    })
}

#[cfg(target_os = "macos")]
fn try_unmount_bsd_disk(bsd_name: &str) {
    let dev = format!("/dev/{bsd_name}");
    let _ = Command::new("diskutil")
        .args(["unmountDisk", "force", &dev])
        .output();
}

#[cfg(target_os = "macos")]
unsafe fn open_iokit_handles(
    path: &str,
) -> Result<
    (
        *mut *mut IUnknownVtbl,
        *mut *mut MmcDeviceInterface,
        *mut *mut ScsiTaskDeviceInterface,
    ),
    ScsiError,
> {
    let (service, bsd_name) = resolve_mmc_service(path)?;
    let cf_plugin_uuid = ffi::make_uuid(K_IOCF_PLUGIN_INTERFACE_ID);
    let mmc_type_uuid = ffi::make_uuid(K_IO_MMC_DEVICE_USER_CLIENT_TYPE_ID);
    let scsi_type_uuid = ffi::make_uuid(K_IO_SCSI_TASK_DEVICE_USER_CLIENT_TYPE_ID);

    let mut plug_in: *mut *mut IUnknownVtbl = ptr::null_mut();
    let mut score: i32 = 0;
    let mut mmc_iface: *mut *mut MmcDeviceInterface = ptr::null_mut();
    let mut task_device: *mut *mut ScsiTaskDeviceInterface = ptr::null_mut();

    let kr_mmc = ffi::IOCreatePlugInInterfaceForService(
        service,
        mmc_type_uuid,
        cf_plugin_uuid,
        &mut plug_in,
        &mut score,
    );
    if kr_mmc == K_IO_RETURN_SUCCESS && !plug_in.is_null() {
        let mut out: *mut c_void = ptr::null_mut();
        if let Some(query_fn) = (**plug_in).query_interface {
            let mmc_id = ffi::CFUUIDGetUUIDBytes(ffi::make_uuid(K_IO_MMC_DEVICE_INTERFACE_ID));
            if query_fn(plug_in as *mut c_void, mmc_id, &mut out) == K_IO_RETURN_SUCCESS
                && !out.is_null()
            {
                mmc_iface = out as *mut *mut MmcDeviceInterface;
                if let Some(get_task_dev) = (**mmc_iface).get_scsi_task_device_interface {
                    task_device = get_task_dev(mmc_iface as *mut c_void);
                }
            }
        }
    }

    if task_device.is_null() {
        if !mmc_iface.is_null() {
            if let Some(rel) = (**mmc_iface).iunknown.release {
                rel(mmc_iface as *mut c_void);
            }
            mmc_iface = ptr::null_mut();
        }
        if !plug_in.is_null() {
            ffi::IODestroyPlugInInterface(plug_in);
            plug_in = ptr::null_mut();
        }
        let kr_scsi = ffi::IOCreatePlugInInterfaceForService(
            service,
            scsi_type_uuid,
            cf_plugin_uuid,
            &mut plug_in,
            &mut score,
        );
        if kr_scsi != K_IO_RETURN_SUCCESS || plug_in.is_null() {
            ffi::IOObjectRelease(service);
            return Err(if kr_scsi == K_IO_RETURN_NOT_PRIVILEGED {
                ScsiError::AccessDenied {
                    path: path.to_string(),
                }
            } else {
                ScsiError::Transport {
                    code: kr_scsi as u32,
                    message: format!(
                        "IOCreatePlugInInterfaceForService failed (0x{:08X})",
                        kr_scsi as u32
                    ),
                    needs_reopen: false,
                }
            });
        }
        let mut out: *mut c_void = ptr::null_mut();
        if let Some(query_fn) = (**plug_in).query_interface {
            let task_id =
                ffi::CFUUIDGetUUIDBytes(ffi::make_uuid(K_IO_SCSI_TASK_DEVICE_INTERFACE_ID));
            if query_fn(plug_in as *mut c_void, task_id, &mut out) == K_IO_RETURN_SUCCESS {
                task_device = out as *mut *mut ScsiTaskDeviceInterface;
            }
        }
    }

    ffi::IOObjectRelease(service);

    if task_device.is_null() {
        if !mmc_iface.is_null() {
            if let Some(rel) = (**mmc_iface).iunknown.release {
                rel(mmc_iface as *mut c_void);
            }
        }
        if !plug_in.is_null() {
            ffi::IODestroyPlugInInterface(plug_in);
        }
        return Err(ScsiError::Transport {
            code: 0,
            message: format!("Could not acquire SCSITaskDeviceInterface for {path}"),
            needs_reopen: false,
        });
    }

    let obtain_fn = (**task_device)
        .obtain_exclusive_access
        .ok_or_else(|| ScsiError::Transport {
            code: 0,
            message: "Missing ObtainExclusiveAccess in SCSITaskDeviceInterface".into(),
            needs_reopen: false,
        })?;
    let mut excl_kr = obtain_fn(task_device as *mut c_void);
    if (excl_kr == K_IO_RETURN_BUSY || excl_kr == K_IO_RETURN_EXCLUSIVE_ACCESS)
        && bsd_name.is_some()
    {
        if let Some(ref bsd) = bsd_name {
            try_unmount_bsd_disk(bsd);
        }
        excl_kr = obtain_fn(task_device as *mut c_void);
    }
    if excl_kr != K_IO_RETURN_SUCCESS {
        if let Some(rel) = (**task_device).iunknown.release {
            rel(task_device as *mut c_void);
        }
        if !mmc_iface.is_null() {
            if let Some(rel) = (**mmc_iface).iunknown.release {
                rel(mmc_iface as *mut c_void);
            }
        }
        ffi::IODestroyPlugInInterface(plug_in);
        return Err(if excl_kr == K_IO_RETURN_NOT_PRIVILEGED {
            ScsiError::AccessDenied {
                path: path.to_string(),
            }
        } else {
            ScsiError::Transport {
                code: excl_kr as u32,
                message: format!(
                    "ObtainExclusiveAccess failed on {path} (0x{:08X}); try unmounting the disc or running with sudo",
                    excl_kr as u32
                ),
                needs_reopen: false,
            }
        });
    }

    Ok((plug_in, mmc_iface, task_device))
}

#[cfg(target_os = "macos")]
impl IokitTransport {
    fn release_handles(&mut self) {
        unsafe {
            if !self.task_device.is_null() {
                if self.exclusive_held {
                    if let Some(rel_excl) = (**self.task_device).release_exclusive_access {
                        rel_excl(self.task_device as *mut c_void);
                    }
                    self.exclusive_held = false;
                }
                if let Some(rel) = (**self.task_device).iunknown.release {
                    rel(self.task_device as *mut c_void);
                }
                self.task_device = ptr::null_mut();
            }
            if !self.mmc_iface.is_null() {
                if let Some(rel) = (**self.mmc_iface).iunknown.release {
                    rel(self.mmc_iface as *mut c_void);
                }
                self.mmc_iface = ptr::null_mut();
            }
            if !self.plug_in.is_null() {
                ffi::IODestroyPlugInInterface(self.plug_in);
                self.plug_in = ptr::null_mut();
            }
        }
    }
}

impl IokitTransport {
    #[cfg(target_os = "macos")]
    pub fn open(device_path: &str) -> Result<Self, ScsiError> {
        let (plug_in, mmc_iface, task_device) = unsafe { open_iokit_handles(device_path)? };
        Ok(Self {
            device_path: device_path.to_string(),
            plug_in,
            mmc_iface,
            task_device,
            exclusive_held: true,
            aligned: AlignedBuffer::new(64 * 1024),
        })
    }

    #[cfg(not(target_os = "macos"))]
    #[allow(dead_code)]
    pub fn open(device_path: &str) -> Result<Self, ScsiError> {
        Err(ScsiError::Transport {
            code: 0,
            message: format!("IOKit requires macOS (device {device_path})"),
            needs_reopen: false,
        })
    }
}

#[cfg(target_os = "macos")]
impl Drop for IokitTransport {
    fn drop(&mut self) {
        self.release_handles();
    }
}

impl ScsiTransport for IokitTransport {
    fn device_path(&self) -> &str {
        &self.device_path
    }

    #[cfg(target_os = "macos")]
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

        let create_fn = unsafe { (**self.task_device).create_scsi_task }.ok_or_else(|| {
            ScsiError::Transport {
                code: 0,
                message: "Missing CreateSCSITask".into(),
                needs_reopen: false,
            }
        })?;
        let task = unsafe { create_fn(self.task_device as *mut c_void) };
        if task.is_null() {
            return Err(ScsiError::Transport {
                code: 0,
                message: "CreateSCSITask returned NULL".into(),
                needs_reopen: true,
            });
        }

        let result = (|| -> Result<ScsiOutcome, ScsiError> {
            unsafe {
                let set_cdb = (**task).set_command_descriptor_block.unwrap();
                let kr = set_cdb(task as *mut c_void, cdb.as_ptr(), cdb.len() as u8);
                if kr != K_IO_RETURN_SUCCESS {
                    return Err(ScsiError::Transport {
                        code: kr as u32,
                        message: format!("SetCommandDescriptorBlock failed (0x{:08X})", kr as u32),
                        needs_reopen: false,
                    });
                }

                let set_to = (**task).set_timeout_duration.unwrap();
                let _ = set_to(task as *mut c_void, timeout_secs_to_ms(timeout_secs));

                let transfer_len = data.len();
                if transfer_len > 0 {
                    self.aligned.ensure_len(transfer_len);
                    if direction == DataDirection::Out {
                        self.aligned[..transfer_len].copy_from_slice(data);
                    }
                    let range = IoVirtualRange {
                        address: self.aligned.as_mut_ptr() as usize,
                        length: transfer_len,
                    };
                    let dir = match direction {
                        DataDirection::None => K_IO_SCSI_DATA_TRANSFER_NONE,
                        DataDirection::Out => K_IO_SCSI_DATA_TRANSFER_TO_TARGET,
                        DataDirection::In => K_IO_SCSI_DATA_TRANSFER_TO_INITIATOR,
                    };
                    let set_sg = (**task).set_scatter_gather_entries.unwrap();
                    let kr_sg = set_sg(
                        task as *mut c_void,
                        &range,
                        1,
                        transfer_len as u64,
                        dir,
                    );
                    if kr_sg != K_IO_RETURN_SUCCESS {
                        return Err(ScsiError::Transport {
                            code: kr_sg as u32,
                            message: format!(
                                "SetScatterGatherEntries failed (0x{:08X})",
                                kr_sg as u32
                            ),
                            needs_reopen: false,
                        });
                    }
                }

                let mut sense_buf = [0u8; 18];
                let mut task_status: i32 = 0;
                let mut realized_count: u64 = 0;
                let exec_fn = (**task).execute_task_sync.unwrap();
                let kr_exec = exec_fn(
                    task as *mut c_void,
                    sense_buf.as_mut_ptr(),
                    &mut task_status,
                    &mut realized_count,
                );
                if kr_exec != K_IO_RETURN_SUCCESS {
                    return Err(ScsiError::Transport {
                        code: kr_exec as u32,
                        message: format!(
                            "ExecuteTaskSync failed on {} (0x{:08X})",
                            self.device_path, kr_exec as u32
                        ),
                        needs_reopen: true,
                    });
                }

                let mut service_response: i32 = 0;
                if let Some(get_sr) = (**task).get_scsi_service_response {
                    let _ = get_sr(task as *mut c_void, &mut service_response);
                }

                let parsed_sense = SenseData::parse(&sense_buf);
                let has_nonzero_sense = parsed_sense.is_some_and(|s| s.key != 0);
                let outcome_class = macos_classify_outcome(
                    service_response.max(0) as u32,
                    task_status.max(0) as u32,
                    has_nonzero_sense,
                );

                let actual_len = (realized_count as usize).min(transfer_len);
                if direction == DataDirection::In && actual_len > 0 {
                    data[..actual_len].copy_from_slice(&self.aligned[..actual_len]);
                }

                if outcome_class == OUTCOME_TRANSPORT_REOPEN {
                    return Err(ScsiError::Transport {
                        code: task_status as u32,
                        message: format!(
                            "IOKit SCSI delivery failure (sr={service_response}, status={task_status})"
                        ),
                        needs_reopen: true,
                    });
                }
                if outcome_class == 4 {
                    return Err(ScsiError::Transport {
                        code: task_status as u32,
                        message: format!(
                            "IOKit SCSI error (sr={service_response}, status={task_status})"
                        ),
                        needs_reopen: false,
                    });
                }

                let scsi_status = if outcome_class == OUTCOME_CHECK_CONDITION {
                    0x02
                } else if outcome_class == OUTCOME_OK {
                    0x00
                } else {
                    task_status as u8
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
        })();

        unsafe {
            if let Some(rel) = (**task).iunknown.release {
                rel(task as *mut c_void);
            }
        }
        result
    }

    #[cfg(not(target_os = "macos"))]
    fn execute(
        &mut self,
        _cdb: &[u8],
        _direction: DataDirection,
        _data: &mut [u8],
        _timeout_secs: u32,
    ) -> Result<ScsiOutcome, ScsiError> {
        Err(ScsiError::Transport {
            code: 0,
            message: "IOKit requires macOS".into(),
            needs_reopen: false,
        })
    }

    #[cfg(target_os = "macos")]
    fn reopen(&mut self) -> Result<(), ScsiError> {
        self.release_handles();
        let (plug_in, mmc_iface, task_device) = unsafe { open_iokit_handles(&self.device_path)? };
        self.plug_in = plug_in;
        self.mmc_iface = mmc_iface;
        self.task_device = task_device;
        self.exclusive_held = true;
        Ok(())
    }

    #[cfg(not(target_os = "macos"))]
    fn reopen(&mut self) -> Result<(), ScsiError> {
        Err(ScsiError::Transport {
            code: 0,
            message: "IOKit requires macOS".into(),
            needs_reopen: false,
        })
    }
}
