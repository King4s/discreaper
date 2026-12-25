use std::path::Path;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
use std::process::Command;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
use std::thread;

/// Returns `true` when the current process is running elevated (Administrator / root).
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

#[cfg(unix)]
pub fn is_elevated() -> bool {
    unsafe { libc::geteuid() == 0 }
}

#[cfg(not(any(windows, unix)))]
pub fn is_elevated() -> bool {
    false
}

/// Returns `true` if the current user appears able to open the selected optical drive.
pub fn has_drive_access(drive_path: &str) -> bool {
    if is_elevated() {
        return true;
    }
    #[cfg(target_os = "linux")]
    {
        if drive_path.trim().is_empty() {
            return false;
        }
        let Ok(c_path) = std::ffi::CString::new(drive_path.trim()) else {
            return false;
        };
        return unsafe { libc::access(c_path.as_ptr(), libc::R_OK) == 0 };
    }
    #[cfg(target_os = "macos")]
    {
        let _ = drive_path;
        // IOKit MMC access works without root once any mounted volume is unmounted.
        return true;
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = drive_path;
        false
    }
}

/// Relaunches the current executable with elevated privileges (UAC / pkexec / osascript).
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

#[cfg(target_os = "linux")]
pub fn relaunch_as_admin() -> anyhow::Result<()> {
    let exe = std::env::current_exe()?;
    let mut cmd = Command::new("pkexec");
    cmd.arg("env");
    for var in ["DISPLAY", "WAYLAND_DISPLAY", "XAUTHORITY", "XDG_RUNTIME_DIR"] {
        if let Ok(val) = std::env::var(var) {
            if !val.is_empty() {
                cmd.arg(format!("{var}={val}"));
            }
        }
    }
    cmd.arg(exe);
    cmd.spawn()?;
    Ok(())
}

#[cfg(target_os = "macos")]
pub fn relaunch_as_admin() -> anyhow::Result<()> {
    let exe = std::env::current_exe()?;
    let shell_cmd = format!("'{}' >/dev/null 2>&1 &", posix_escape(&exe.to_string_lossy()));
    let apple_escaped = shell_cmd.replace('\\', "\\\\").replace('"', "\\\"");
    let script = format!("do shell script \"{apple_escaped}\" with administrator privileges");
    Command::new("osascript").args(["-e", &script]).spawn()?;
    Ok(())
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub fn relaunch_as_admin() -> anyhow::Result<()> {
    Err(anyhow::anyhow!("Elevation relaunch is not supported on this OS"))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn posix_escape(s: &str) -> String {
    s.replace('\'', "'\\''")
}

fn existing_parent_dir(path: &Path) -> Option<std::path::PathBuf> {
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
    Some(check)
}

/// Returns free disk space (bytes available to caller) for the volume containing `path`.
#[cfg(windows)]
pub fn free_disk_bytes(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let check = existing_parent_dir(path)?;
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

#[cfg(unix)]
pub fn free_disk_bytes(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;

    let check = existing_parent_dir(path)?;
    let c_path = std::ffi::CString::new(check.as_os_str().as_bytes()).ok()?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
    if rc != 0 {
        return None;
    }
    let block_size = if stat.f_frsize > 0 {
        stat.f_frsize as u64
    } else {
        stat.f_bsize as u64
    };
    Some((stat.f_bavail as u64).saturating_mul(block_size))
}

#[cfg(not(any(windows, unix)))]
pub fn free_disk_bytes(_path: &Path) -> Option<u64> {
    None
}

/// Plays a short non-blocking chime when a dump finishes or needs attention.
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

#[cfg(target_os = "macos")]
pub fn play_retro_beep(success: bool) {
    let sound = if success {
        "/System/Library/Sounds/Glass.aiff"
    } else {
        "/System/Library/Sounds/Basso.aiff"
    };
    thread::spawn(move || {
        let _ = Command::new("afplay").arg(sound).output();
    });
}

#[cfg(target_os = "linux")]
pub fn play_retro_beep(success: bool) {
    thread::spawn(move || {
        let oga = if success {
            "/usr/share/sounds/freedesktop/stereo/complete.oga"
        } else {
            "/usr/share/sounds/freedesktop/stereo/dialog-warning.oga"
        };
        if Path::new(oga).exists() {
            if Command::new("paplay").arg(oga).status().is_ok_and(|s| s.success()) {
                return;
            }
        }
        let event_id = if success { "complete" } else { "dialog-warning" };
        let _ = Command::new("canberra-gtk-play")
            .args(["-i", event_id])
            .status();
    });
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub fn play_retro_beep(_success: bool) {}

/// Launches `discreaper batch ...` inside a new OS terminal window.
pub fn launch_batch_in_terminal(
    drive: &str,
    out_dir: &str,
    only_media: bool,
    fast: bool,
) -> anyhow::Result<()> {
    let exe = std::env::current_exe()?;
    let mut batch_args = vec![
        "batch".to_string(),
        drive.to_string(),
        "--out-dir".to_string(),
        out_dir.to_string(),
    ];
    if !only_media {
        batch_args.push("--all-discs".to_string());
    }
    if fast {
        batch_args.push("--fast".to_string());
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut cmd = Command::new("cmd");
        let mut raw = format!(
            "/C start \"DiscReaper Batch\" \"{}\"",
            exe.display()
        );
        for a in &batch_args {
            raw.push_str(&format!(" \"{a}\""));
        }
        cmd.raw_arg(raw);
        cmd.spawn()?;
        return Ok(());
    }

    #[cfg(target_os = "macos")]
    {
        let mut shell_cmd = format!("'{}'", posix_escape(&exe.to_string_lossy()));
        for a in &batch_args {
            shell_cmd.push_str(&format!(" '{}'", posix_escape(a)));
        }
        let apple_escaped = shell_cmd.replace('\\', "\\\\").replace('"', "\\\"");
        let script = format!("tell application \"Terminal\" to do script \"{apple_escaped}\"");
        Command::new("osascript").args(["-e", &script]).spawn()?;
        return Ok(());
    }

    #[cfg(target_os = "linux")]
    {
        let env_term = std::env::var("TERMINAL").ok().filter(|s| !s.trim().is_empty());
        let candidates = [
            "x-terminal-emulator",
            "kitty",
            "alacritty",
            "konsole",
            "gnome-terminal",
            "xfce4-terminal",
            "wezterm",
            "foot",
            "xterm",
        ];
        let mut all_terms: Vec<String> = Vec::new();
        if let Some(t) = env_term {
            all_terms.push(t);
        }
        for c in candidates {
            all_terms.push(c.to_string());
        }
        for term in all_terms {
            let mut cmd = Command::new(&term);
            match term.as_str() {
                "gnome-terminal" => {
                    cmd.arg("--");
                }
                "xfce4-terminal" => {
                    let mut line = format!("'{}'", posix_escape(&exe.to_string_lossy()));
                    for a in &batch_args {
                        line.push_str(&format!(" '{}'", posix_escape(a)));
                    }
                    cmd.args(["-e", &line]);
                    if cmd.spawn().is_ok() {
                        return Ok(());
                    }
                    continue;
                }
                "wezterm" => {
                    cmd.args(["start", "--"]);
                }
                _ => {
                    cmd.arg("-e");
                }
            }
            cmd.arg(&exe);
            cmd.args(&batch_args);
            if cmd.spawn().is_ok() {
                return Ok(());
            }
        }
        Err(anyhow::anyhow!(
            "No terminal emulator found. Run: {} {}",
            exe.display(),
            batch_args.join(" ")
        ))
    }

    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = (exe, batch_args);
        Err(anyhow::anyhow!("Launching batch terminal is not supported on this OS"))
    }
}

pub fn default_drive_placeholder() -> &'static str {
    if cfg!(windows) {
        "E:"
    } else if cfg!(target_os = "macos") {
        "optical0"
    } else {
        "/dev/sr0"
    }
}

pub fn ffmpeg_install_hint() -> &'static str {
    if cfg!(windows) {
        "winget install Gyan.FFmpeg"
    } else if cfg!(target_os = "macos") {
        "brew install ffmpeg"
    } else {
        "sudo pacman -S ffmpeg  (or: sudo apt install ffmpeg)"
    }
}

pub fn file_manager_name() -> &'static str {
    if cfg!(windows) {
        "Explorer"
    } else if cfg!(target_os = "macos") {
        "Finder"
    } else {
        "File Manager"
    }
}

/// Formats a mount point for opening in the OS file manager.
/// Appends `\` only for Windows drive roots like `F:`.
pub fn format_mount_open_target(mount_point: &str) -> String {
    let t = mount_point.trim();
    if cfg!(windows) && t.len() == 2 && t.ends_with(':') {
        format!("{t}\\")
    } else {
        t.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_disk_bytes_returns_positive_for_temp_dir() {
        let dir = std::env::temp_dir();
        assert!(free_disk_bytes(&dir).unwrap_or(0) > 0);
    }

    #[test]
    fn format_mount_target_preserves_posix_paths() {
        assert_eq!(
            format_mount_open_target("/Volumes/MY_DISC"),
            "/Volumes/MY_DISC"
        );
        assert_eq!(
            format_mount_open_target("/run/media/user/MY_DISC"),
            "/run/media/user/MY_DISC"
        );
    }
}
