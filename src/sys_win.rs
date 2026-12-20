use std::path::Path;
use std::process::Command;
use std::thread;

/// Returns `true` when the current process is running elevated (Administrator on Windows).
#[cfg(windows)]
pub fn is_elevated() -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut elev = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut ret_len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            &mut elev as *mut _ as *mut core::ffi::c_void,
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        );
        CloseHandle(token);
        ok != 0 && elev.TokenIsElevated != 0
    }
}

#[cfg(not(windows))]
pub fn is_elevated() -> bool {
    false
}

/// Relaunches the current executable with UAC elevation (`RunAs`).
#[cfg(windows)]
pub fn relaunch_as_admin() -> anyhow::Result<()> {
    let exe = std::env::current_exe()?;
    let escaped = exe.to_string_lossy().replace('\'', "''");
    let script = format!("Start-Process -FilePath '{escaped}' -Verb RunAs");
    Command::new("powershell")
        .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &script])
        .spawn()?;
    Ok(())
}

#[cfg(not(windows))]
pub fn relaunch_as_admin() -> anyhow::Result<()> {
    Err(anyhow::anyhow!("Kun understøttet på Windows"))
}

/// Returns free disk space (bytes available to caller) for the volume containing `path`.
#[cfg(windows)]
pub fn free_disk_bytes(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let mut check = if path.as_os_str().is_empty() {
        std::env::current_dir().ok()?
    } else {
        path.to_path_buf()
    };
    if check.is_relative() {
        if let Ok(cwd) = std::env::current_dir() {
            check = cwd.join(check);
        }
    }
    while !check.exists() {
        if !check.pop() {
            check = std::env::current_dir().ok()?;
            break;
        }
    }
    if check.is_file() {
        check.pop();
    }

    let wide: Vec<u16> = check
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut free_avail: u64 = 0;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free_avail,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(free_avail)
}

#[cfg(not(windows))]
pub fn free_disk_bytes(_path: &Path) -> Option<u64> {
    None
}

/// Plays a short non-blocking retro speaker chime when a dump finishes or needs attention.
#[cfg(windows)]
pub fn play_retro_beep(success: bool) {
    #[link(name = "kernel32")]
    extern "system" {
        fn Beep(dw_freq: u32, dw_duration: u32) -> i32;
    }
    thread::spawn(move || unsafe {
        if success {
            let _ = Beep(880, 85);
            let _ = Beep(1175, 140);
        } else {
            let _ = Beep(440, 180);
        }
    });
}

#[cfg(not(windows))]
pub fn play_retro_beep(_success: bool) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_disk_bytes_returns_positive_for_temp_dir() {
        let dir = std::env::temp_dir();
        if cfg!(windows) {
            assert!(free_disk_bytes(&dir).unwrap_or(0) > 0);
        }
    }
}
