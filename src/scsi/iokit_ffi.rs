#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::ffi::c_void;

/// Exact 16-byte UUID representation matching CoreFoundation `CFUUIDBytes`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CfUuidBytes {
    pub bytes: [u8; 16],
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub const K_IOCF_PLUGIN_INTERFACE_ID: CfUuidBytes = CfUuidBytes {
    bytes: [
        0xC2, 0x44, 0xE8, 0x58, 0x10, 0x9C, 0x11, 0xD4, 0x91, 0xD4, 0x00, 0x50, 0xE4, 0xC6, 0x42,
        0x6F,
    ],
};
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub const K_IO_MMC_DEVICE_USER_CLIENT_TYPE_ID: CfUuidBytes = CfUuidBytes {
    bytes: [
        0x97, 0xAB, 0xCF, 0x2C, 0x23, 0xCC, 0x11, 0xD5, 0xA0, 0xE8, 0x00, 0x30, 0x65, 0x70, 0x48,
        0x66,
    ],
};
pub const K_IO_MMC_DEVICE_INTERFACE_ID: CfUuidBytes = CfUuidBytes {
    bytes: [
        0x1F, 0x65, 0x11, 0x06, 0x23, 0xCC, 0x11, 0xD5, 0xBB, 0xDB, 0x00, 0x30, 0x65, 0x70, 0x48,
        0x66,
    ],
};
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub const K_IO_SCSI_TASK_DEVICE_USER_CLIENT_TYPE_ID: CfUuidBytes = CfUuidBytes {
    bytes: [
        0x7D, 0x66, 0x67, 0x8E, 0x08, 0xA2, 0x11, 0xD5, 0xA1, 0xB8, 0x00, 0x30, 0x65, 0x7D, 0x05,
        0x2A,
    ],
};
pub const K_IO_SCSI_TASK_DEVICE_INTERFACE_ID: CfUuidBytes = CfUuidBytes {
    bytes: [
        0x1B, 0xBC, 0x41, 0x32, 0x08, 0xA5, 0x11, 0xD5, 0x90, 0xED, 0x00, 0x30, 0x65, 0x7D, 0x05,
        0x2A,
    ],
};

#[cfg(target_os = "macos")]
pub const K_IO_SCSI_DATA_TRANSFER_NONE: u8 = 0x00;
#[cfg(target_os = "macos")]
pub const K_IO_SCSI_DATA_TRANSFER_TO_TARGET: u8 = 0x01;
#[cfg(target_os = "macos")]
pub const K_IO_SCSI_DATA_TRANSFER_TO_INITIATOR: u8 = 0x02;

#[cfg(target_os = "macos")]
pub const K_IO_RETURN_SUCCESS: i32 = 0;
#[cfg(target_os = "macos")]
pub const K_IO_RETURN_NOT_PRIVILEGED: i32 = 0xE000_02C1u32 as i32;
#[cfg(target_os = "macos")]
pub const K_IO_RETURN_EXCLUSIVE_ACCESS: i32 = 0xE000_02C5u32 as i32;
#[cfg(target_os = "macos")]
pub const K_IO_RETURN_BUSY: i32 = 0xE000_02D5u32 as i32;

/// Matches `IOVirtualRange` in `<IOKit/IOTypes.h>`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct IoVirtualRange {
    pub address: usize,
    pub length: usize,
}

/// COM `IUNKNOWN_C_GUTS` header shared by IOKit plug-in vtables.
#[repr(C)]
pub struct IUnknownVtbl {
    pub _reserved: *mut c_void,
    pub query_interface:
        Option<unsafe extern "C" fn(*mut c_void, CfUuidBytes, *mut *mut c_void) -> i32>,
    pub add_ref: Option<unsafe extern "C" fn(*mut c_void) -> u32>,
    pub release: Option<unsafe extern "C" fn(*mut c_void) -> u32>,
}

/// Mirror of Apple `SCSITaskInterface` (`SCSITaskLib.h`).
#[repr(C)]
pub struct ScsiTaskInterface {
    pub iunknown: IUnknownVtbl,
    pub version: u16,
    pub revision: u16,
    pub is_task_active: *const c_void,
    pub set_task_attribute: *const c_void,
    pub get_task_attribute: *const c_void,
    pub set_command_descriptor_block:
        Option<unsafe extern "C" fn(*mut c_void, *const u8, u8) -> i32>,
    pub get_command_descriptor_block_size: *const c_void,
    pub get_command_descriptor_block: *const c_void,
    pub set_scatter_gather_entries:
        Option<unsafe extern "C" fn(*mut c_void, *const IoVirtualRange, u8, u64, u8) -> i32>,
    pub set_timeout_duration: Option<unsafe extern "C" fn(*mut c_void, u32) -> i32>,
    pub get_timeout_duration: *const c_void,
    pub set_task_completion_callback: *const c_void,
    pub execute_task_async: *const c_void,
    pub execute_task_sync:
        Option<unsafe extern "C" fn(*mut c_void, *mut u8, *mut i32, *mut u64) -> i32>,
    pub abort_task: *const c_void,
    pub get_scsi_service_response: Option<unsafe extern "C" fn(*mut c_void, *mut i32) -> i32>,
    pub get_task_state: *const c_void,
    pub get_task_status: *const c_void,
    pub get_realized_data_transfer_count: *const c_void,
    pub get_auto_sense_data: *const c_void,
    pub set_auto_sense_data_buffer: *const c_void,
}

/// Mirror of Apple `SCSITaskDeviceInterface` (`SCSITaskLib.h`).
#[repr(C)]
pub struct ScsiTaskDeviceInterface {
    pub iunknown: IUnknownVtbl,
    pub version: u16,
    pub revision: u16,
    pub is_exclusive_access_available: Option<unsafe extern "C" fn(*mut c_void) -> u8>,
    pub add_callback_dispatcher_to_run_loop: *const c_void,
    pub remove_callback_dispatcher_from_run_loop: *const c_void,
    pub obtain_exclusive_access: Option<unsafe extern "C" fn(*mut c_void) -> i32>,
    pub release_exclusive_access: Option<unsafe extern "C" fn(*mut c_void) -> i32>,
    pub create_scsi_task:
        Option<unsafe extern "C" fn(*mut c_void) -> *mut *mut ScsiTaskInterface>,
}

/// Mirror of Apple `MMCDeviceInterface` (`SCSITaskLib.h`).
#[repr(C)]
pub struct MmcDeviceInterface {
    pub iunknown: IUnknownVtbl,
    pub version: u16,
    pub revision: u16,
    pub inquiry: *const c_void,
    pub test_unit_ready: *const c_void,
    pub get_performance: *const c_void,
    pub get_configuration: *const c_void,
    pub mode_sense_10: *const c_void,
    pub set_write_parameters_mode_page: *const c_void,
    pub get_tray_state: *const c_void,
    pub set_tray_state: *const c_void,
    pub read_table_of_contents: *const c_void,
    pub read_disc_information: *const c_void,
    pub read_track_information: *const c_void,
    pub read_dvd_structure: *const c_void,
    pub get_scsi_task_device_interface:
        Option<unsafe extern "C" fn(*mut c_void) -> *mut *mut ScsiTaskDeviceInterface>,
}

#[cfg(target_os = "macos")]
pub mod sys {
    use super::*;
    use std::ptr;

    pub type IoObjectT = u32;
    pub type IoIteratorT = u32;
    pub type IoServiceT = u32;
    pub type IoRegistryEntryT = u32;
    pub type CfTypeRef = *const c_void;
    pub type CfAllocatorRef = *const c_void;
    pub type CfStringRef = *const c_void;
    pub type CfUuidRef = *const c_void;
    pub type CfMutableDictionaryRef = *mut c_void;

    pub const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    pub const K_IO_REGISTRY_ITERATE_RECURSIVELY: u32 = 0x0000_0001;
    pub const K_IO_REGISTRY_ITERATE_PARENTS: u32 = 0x0000_0002;

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        pub fn CFUUIDGetConstantUUIDWithBytes(
            alloc: CfAllocatorRef,
            b0: u8,
            b1: u8,
            b2: u8,
            b3: u8,
            b4: u8,
            b5: u8,
            b6: u8,
            b7: u8,
            b8: u8,
            b9: u8,
            b10: u8,
            b11: u8,
            b12: u8,
            b13: u8,
            b14: u8,
            b15: u8,
        ) -> CfUuidRef;
        pub fn CFUUIDGetUUIDBytes(uuid: CfUuidRef) -> CfUuidBytes;
        pub fn CFStringCreateWithCString(
            alloc: CfAllocatorRef,
            c_str: *const libc::c_char,
            encoding: u32,
        ) -> CfStringRef;
        pub fn CFStringGetCString(
            the_string: CfStringRef,
            buffer: *mut libc::c_char,
            buffer_size: isize,
            encoding: u32,
        ) -> u8;
        pub fn CFGetTypeID(cf: CfTypeRef) -> usize;
        pub fn CFStringGetTypeID() -> usize;
        pub fn CFRelease(cf: CfTypeRef);
    }

    #[link(name = "IOKit", kind = "framework")]
    extern "C" {
        pub fn IOServiceMatching(name: *const libc::c_char) -> CfMutableDictionaryRef;
        pub fn IOBSDNameMatching(
            main_port: u32,
            options: u32,
            bsd_name: *const libc::c_char,
        ) -> CfMutableDictionaryRef;
        pub fn IOServiceGetMatchingServices(
            main_port: u32,
            matching: CfMutableDictionaryRef,
            existing: *mut IoIteratorT,
        ) -> i32;
        pub fn IOServiceGetMatchingService(
            main_port: u32,
            matching: CfMutableDictionaryRef,
        ) -> IoServiceT;
        pub fn IOIteratorNext(iterator: IoIteratorT) -> IoObjectT;
        pub fn IOObjectRelease(object: IoObjectT) -> i32;
        pub fn IOObjectConformsTo(object: IoObjectT, class_name: *const libc::c_char) -> u8;
        pub fn IORegistryEntryCreateIterator(
            entry: IoRegistryEntryT,
            plane: *const libc::c_char,
            options: u32,
            iterator: *mut IoIteratorT,
        ) -> i32;
        pub fn IORegistryEntryCreateCFProperty(
            entry: IoRegistryEntryT,
            key: CfStringRef,
            allocator: CfAllocatorRef,
            options: u32,
        ) -> CfTypeRef;
        pub fn IOCreatePlugInInterfaceForService(
            service: IoServiceT,
            plugin_type: CfUuidRef,
            interface_type: CfUuidRef,
            the_interface: *mut *mut *mut IUnknownVtbl,
            the_score: *mut i32,
        ) -> i32;
        pub fn IODestroyPlugInInterface(interface: *mut *mut IUnknownVtbl) -> i32;
    }

    pub unsafe fn make_uuid(u: CfUuidBytes) -> CfUuidRef {
        let b = u.bytes;
        CFUUIDGetConstantUUIDWithBytes(
            ptr::null(),
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
            b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_iokit_vtable_offsets() {
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(std::mem::size_of::<IUnknownVtbl>(), 32);
            assert_eq!(
                std::mem::offset_of!(ScsiTaskDeviceInterface, obtain_exclusive_access),
                64
            );
            assert_eq!(
                std::mem::offset_of!(ScsiTaskDeviceInterface, release_exclusive_access),
                72
            );
            assert_eq!(
                std::mem::offset_of!(ScsiTaskDeviceInterface, create_scsi_task),
                80
            );
            assert_eq!(
                std::mem::offset_of!(MmcDeviceInterface, get_scsi_task_device_interface),
                136
            );
            assert_eq!(
                std::mem::offset_of!(ScsiTaskInterface, set_command_descriptor_block),
                64
            );
            assert_eq!(
                std::mem::offset_of!(ScsiTaskInterface, set_scatter_gather_entries),
                88
            );
            assert_eq!(
                std::mem::offset_of!(ScsiTaskInterface, set_timeout_duration),
                96
            );
            assert_eq!(
                std::mem::offset_of!(ScsiTaskInterface, execute_task_sync),
                128
            );
            assert_eq!(
                std::mem::offset_of!(ScsiTaskInterface, get_scsi_service_response),
                144
            );
        }
        assert_eq!(K_IO_MMC_DEVICE_INTERFACE_ID.bytes[0], 0x1F);
        assert_eq!(K_IO_SCSI_TASK_DEVICE_INTERFACE_ID.bytes[0], 0x1B);
    }
}
