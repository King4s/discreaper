use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::Command;

use anyhow::{anyhow, Context, Result};
use sha2::{Digest, Sha256};

use crate::fs_probe::{scan_content, ContentScan, DiscFile, FileCategory, ImageSectorReader};
use crate::mapfile::SectorMap;

#[derive(Debug, Clone)]
pub struct FileHealth {
    pub file: DiscFile,
    #[allow(dead_code)]
    pub total_sectors: u64,
    #[allow(dead_code)]
    pub good_sectors: u64,
    pub missing_sectors: u64,
    pub bad_sectors: u64,
    pub health_pct: f64,
}

impl FileHealth {
    pub fn is_damaged(&self) -> bool {
        self.missing_sectors > 0
    }
}

#[derive(Debug, Clone)]
pub struct DamageReport {
    pub scan: ContentScan,
    pub files: Vec<FileHealth>,
    pub damaged_photos: usize,
    pub damaged_videos: usize,
    pub damaged_encrypted: usize,
    pub damaged_archives: usize,
    pub damaged_audio: usize,
    pub damaged_other: usize,
}

impl DamageReport {
    pub fn damaged_count(&self) -> usize {
        self.damaged_photos
            + self.damaged_videos
            + self.damaged_encrypted
            + self.damaged_archives
            + self.damaged_audio
            + self.damaged_other
    }
}

/// Evaluates every file discovered in `scan` against sector recovery states in `map`.
pub fn evaluate_damage(scan: ContentScan, map: &SectorMap) -> DamageReport {
    let mut files = Vec::with_capacity(scan.files.len());
    let mut damaged_photos = 0usize;
    let mut damaged_videos = 0usize;
    let mut damaged_encrypted = 0usize;
    let mut damaged_archives = 0usize;
    let mut damaged_audio = 0usize;
    let mut damaged_other = 0usize;

    for f in scan.files.clone() {
        let mut total_sectors = 0u64;
        let mut good_sectors = 0u64;
        let mut bad_sectors = 0u64;

        for &(start, count) in &f.extents {
            let st = map.count_states_in_range(start, count);
            total_sectors += count;
            good_sectors += st.finished;
            bad_sectors += st.bad;
        }
        let missing_sectors = total_sectors.saturating_sub(good_sectors);
        let health_pct = if total_sectors == 0 {
            100.0
        } else {
            (good_sectors as f64 / total_sectors as f64) * 100.0
        };

        if missing_sectors > 0 {
            match f.category {
                FileCategory::Photo => damaged_photos += 1,
                FileCategory::Video => damaged_videos += 1,
                FileCategory::Encrypted => damaged_encrypted += 1,
                FileCategory::Archive => damaged_archives += 1,
                FileCategory::Audio => damaged_audio += 1,
                FileCategory::Other => damaged_other += 1,
            }
        }

        files.push(FileHealth {
            file: f,
            total_sectors,
            good_sectors,
            missing_sectors,
            bad_sectors,
            health_pct,
        });
    }

    // Surface damaged photos/videos first, then other damaged, then healthy files.
    files.sort_by(|a, b| {
        b.is_damaged()
            .cmp(&a.is_damaged())
            .then_with(|| category_rank(a.file.category).cmp(&category_rank(b.file.category)))
            .then_with(|| a.file.path.cmp(&b.file.path))
    });

    DamageReport {
        scan,
        files,
        damaged_photos,
        damaged_videos,
        damaged_encrypted,
        damaged_archives,
        damaged_audio,
        damaged_other,
    }
}

fn category_rank(cat: FileCategory) -> u8 {
    match cat {
        FileCategory::Photo => 0,
        FileCategory::Video => 1,
        FileCategory::Encrypted => 2,
        FileCategory::Archive => 3,
        FileCategory::Other => 4,
        FileCategory::Audio => 5,
    }
}

/// Scans an existing dumped `.iso`/`.bin` image and correlates file extents with `map`.
pub fn analyze_damage(
    image_path: &Path,
    map: &SectorMap,
    session_start_lba: u64,
    sector_size: u64,
) -> Result<DamageReport> {
    let mut reader = ImageSectorReader::open(image_path, sector_size)
        .with_context(|| format!("Could not open image {}", image_path.display()))?;
    let scan = scan_content(&mut reader, session_start_lba, &[], 512);
    Ok(evaluate_damage(scan, map))
}

/// Streaming SHA-256 checksum using a 1 MiB buffer.
pub fn compute_sha256(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        hex.push_str(&format!("{b:02x}"));
    }
    Ok(hex)
}

/// Writes a human-readable `.report.txt` summary next to the dumped image.
pub fn write_report_file(
    report_path: &Path,
    image_path: &Path,
    map: &SectorMap,
    disc_summary: &str,
    fingerprint: &str,
    damage: Option<&DamageReport>,
    sha256: Option<&str>,
) -> io::Result<()> {
    let st = map.stats();
    let mut out = String::new();
    out.push_str("=== DiscReaper Report ===\n");
    out.push_str(&format!("Image:       {}\n", image_path.display()));
    out.push_str(&format!("Disc:        {disc_summary}\n"));
    if !fingerprint.is_empty() {
        out.push_str(&format!("Fingerprint: {fingerprint}\n"));
    }
    out.push_str(&format!(
        "Recovered:   {:.3}% ({}/{} sectors)\n",
        st.recovered_pct(),
        st.finished,
        st.total
    ));
    out.push_str(&format!(
        "Status:      +{} good | -{} bad | ?{} untried | *{} trim | /{} scrape\n",
        st.finished, st.bad, st.untried, st.non_trimmed, st.non_scraped
    ));
    if let Some(hash) = sha256 {
        out.push_str(&format!("SHA-256:     {hash}\n"));
    }

    if let Some(dmg) = damage {
        out.push_str(&format!("\nFilesystem:  {}\n", dmg.scan.filesystem));
        out.push_str(&format!("VolumeLabel: {}\n", dmg.scan.volume_label));
        if let Some(d) = &dmg.scan.creation_date {
            out.push_str(&format!("Date:        {d}\n"));
        }
        out.push_str(&format!(
            "Files:       {} photos, {} videos, {} encrypted, {} archives, {} audio, {} other\n",
            dmg.scan.photo_count,
            dmg.scan.video_count,
            dmg.scan.encrypted_count,
            dmg.scan.archive_count,
            dmg.scan.audio_count,
            dmg.scan.other_count
        ));
        out.push_str(&format!(
            "Damaged:     {} photos, {} videos, {} encrypted, {} archives, {} audio, {} other\n",
            dmg.damaged_photos,
            dmg.damaged_videos,
            dmg.damaged_encrypted,
            dmg.damaged_archives,
            dmg.damaged_audio,
            dmg.damaged_other
        ));
        if dmg.damaged_count() > 0 {
            out.push_str("\nAffected files:\n");
            for fh in dmg.files.iter().filter(|f| f.is_damaged()) {
                out.push_str(&format!(
                    "  [{}] {:>6.2}%  missing {:>6} sec ({:>6} bad)  {}\n",
                    fh.file.category.tag(),
                    fh.health_pct,
                    fh.missing_sectors,
                    fh.bad_sectors,
                    fh.file.path
                ));
            }
        } else {
            out.push_str("\nAll discovered files are 100% intact!\n");
        }
    }

    if let Some(parent) = report_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let mut f = File::create(report_path)?;
    f.write_all(out.as_bytes())?;
    Ok(())
}

pub fn print_damage_summary(damage: &DamageReport) {
    println!(
        "\n=== File Damage Report ({} / {}) ===",
        damage.scan.filesystem, damage.scan.volume_label
    );
    println!(
        "Total files:   {} photos | {} videos | {} encrypted | {} archives | {} audio | {} other",
        damage.scan.photo_count,
        damage.scan.video_count,
        damage.scan.encrypted_count,
        damage.scan.archive_count,
        damage.scan.audio_count,
        damage.scan.other_count
    );
    println!(
        "Damaged:       {} photos | {} videos | {} encrypted | {} archives | {} audio | {} other",
        damage.damaged_photos,
        damage.damaged_videos,
        damage.damaged_encrypted,
        damage.damaged_archives,
        damage.damaged_audio,
        damage.damaged_other
    );
    let damaged: Vec<&FileHealth> = damage.files.iter().filter(|f| f.is_damaged()).collect();
    if damaged.is_empty() {
        println!("Result:        All discovered files are 100% intact");
    } else {
        println!("\nAffected files (showing up to 30):");
        for fh in damaged.iter().take(30) {
            println!(
                "  [{}] {:>6.2}%  missing {:>6} sec  {}",
                fh.file.category.tag(),
                fh.health_pct,
                fh.missing_sectors,
                fh.file.path
            );
        }
        if damaged.len() > 30 {
            println!("  ... and {} more in .report.txt", damaged.len() - 30);
        }
    }
}

#[cfg(windows)]
fn clean_windows_path(path: &Path) -> String {
    let abs = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let s = abs.to_string_lossy();
    s.strip_prefix(r"\\?\").unwrap_or(&s).replace('\'', "''")
}

#[cfg(target_os = "linux")]
fn linux_mount_dir(path: &Path) -> std::path::PathBuf {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(path.to_string_lossy().as_bytes());
    let d = h.finalize();
    let tag = format!("{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}", d[0], d[1], d[2], d[3], d[4], d[5]);
    std::path::PathBuf::from(format!("/tmp/discreaper-mnt-{tag}"))
}

#[cfg(target_os = "linux")]
fn parse_loop_dev(text: &str) -> Option<String> {
    for tok in text.split(|c: char| c.is_whitespace() || c == ',' || c == '.' || c == ':') {
        if tok.starts_with("/dev/loop") && tok.len() > "/dev/loop".len() {
            return Some(tok.to_string());
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn parse_udisks_mount_point(text: &str) -> Option<String> {
    let after = text.split_once(" at ")?.1;
    let mnt = after.trim().trim_end_matches('.').trim();
    if mnt.starts_with('/') {
        Some(mnt.to_string())
    } else {
        None
    }
}

/// Mounts an ISO image using the native OS mechanism.
/// Returns the mounted drive letter (Windows) or mount directory path (Linux/macOS).
#[cfg(windows)]
pub fn mount_iso(image_path: &Path) -> Result<Option<String>> {
    let p = clean_windows_path(image_path);
    let script = format!(
        "$img = Mount-DiskImage -ImagePath '{p}' -PassThru -ErrorAction Stop; \
         $vol = $img | Get-Volume; \
         if ($vol -and $vol.DriveLetter) {{ Write-Output ($vol.DriveLetter + ':') }}"
    );
    let out = Command::new("powershell")
        .args(["-NoProfile", "-Command", &script])
        .output()
        .context("Could not start PowerShell for Mount-DiskImage")?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(anyhow!("Mount-DiskImage failed: {}", stderr.trim()));
    }
    let letter = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if letter.is_empty() {
        Ok(None)
    } else {
        Ok(Some(letter))
    }
}

#[cfg(target_os = "macos")]
pub fn mount_iso(image_path: &Path) -> Result<Option<String>> {
    let abs = fs::canonicalize(image_path).unwrap_or_else(|_| image_path.to_path_buf());
    let out = Command::new("hdiutil")
        .args(["attach", "-readonly"])
        .arg(&abs)
        .output()
        .context("Could not run hdiutil attach")?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(anyhow!("hdiutil attach failed: {}", stderr.trim()));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut mount_pt = None;
    for line in stdout.lines() {
        if let Some(idx) = line.find("/Volumes/") {
            mount_pt = Some(line[idx..].trim().to_string());
        }
    }
    Ok(mount_pt)
}

#[cfg(target_os = "linux")]
pub fn mount_iso(image_path: &Path) -> Result<Option<String>> {
    let abs = fs::canonicalize(image_path).unwrap_or_else(|_| image_path.to_path_buf());

    // 1. Prefer unprivileged udisksctl loop-setup + mount.
    if let Ok(setup) = Command::new("udisksctl")
        .args(["loop-setup", "-r", "-f"])
        .arg(&abs)
        .output()
    {
        if setup.status.success() {
            let setup_out = format!(
                "{} {}",
                String::from_utf8_lossy(&setup.stdout),
                String::from_utf8_lossy(&setup.stderr)
            );
            if let Some(loop_dev) = parse_loop_dev(&setup_out) {
                let mnt = Command::new("udisksctl")
                    .args(["mount", "-b", &loop_dev])
                    .output()
                    .context("Could not run udisksctl mount")?;
                if mnt.status.success() {
                    let mnt_out = String::from_utf8_lossy(&mnt.stdout);
                    return Ok(parse_udisks_mount_point(&mnt_out).or(Some(loop_dev)));
                }
                let _ = Command::new("udisksctl")
                    .args(["loop-delete", "-b", &loop_dev])
                    .output();
            }
        }
    }

    let mnt_dir = linux_mount_dir(&abs);
    fs::create_dir_all(&mnt_dir)?;

    // 2. If running as root, use mount -o loop,ro directly.
    if crate::platform::is_elevated() {
        let out = Command::new("mount")
            .args(["-o", "loop,ro"])
            .arg(&abs)
            .arg(&mnt_dir)
            .output()
            .context("Could not execute mount -o loop,ro")?;
        if out.status.success() {
            return Ok(Some(mnt_dir.to_string_lossy().to_string()));
        }
    }

    // 3. Fallback: fuseiso (unprivileged FUSE mount).
    if let Ok(out) = Command::new("fuseiso").arg(&abs).arg(&mnt_dir).output() {
        if out.status.success() {
            return Ok(Some(mnt_dir.to_string_lossy().to_string()));
        }
    }

    let _ = fs::remove_dir(&mnt_dir);
    Err(anyhow!(
        "Could not mount ISO. Ensure `udisks2` (udisksctl) or `fuseiso` is installed, or run with sudo."
    ))
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub fn mount_iso(_image_path: &Path) -> Result<Option<String>> {
    Err(anyhow!("ISO mounting is not supported on this OS"))
}

/// Unmounts an ISO file (safe no-op if not currently mounted).
#[cfg(windows)]
pub fn unmount_iso(image_path: &Path) -> Result<()> {
    let p = clean_windows_path(image_path);
    let script = format!(
        "Dismount-DiskImage -ImagePath '{p}' -ErrorAction SilentlyContinue | Out-Null"
    );
    let out = Command::new("powershell")
        .args(["-NoProfile", "-Command", &script])
        .output()
        .context("Could not start PowerShell for Dismount-DiskImage")?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(anyhow!("Dismount-DiskImage failed: {}", stderr.trim()));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub fn unmount_iso(image_path: &Path) -> Result<()> {
    let abs = fs::canonicalize(image_path).unwrap_or_else(|_| image_path.to_path_buf());
    let abs_str = abs.to_string_lossy();
    let Ok(info) = Command::new("hdiutil").arg("info").output() else {
        return Ok(());
    };
    let text = String::from_utf8_lossy(&info.stdout);
    let mut matched_image = false;
    let mut devs = Vec::new();
    for line in text.lines() {
        if let Some(p) = line.strip_prefix("image-path") {
            let img_p = p.split_once(':').map(|(_, v)| v.trim()).unwrap_or("");
            matched_image = img_p == abs_str.as_ref();
        } else if matched_image && line.starts_with("/dev/disk") {
            if let Some(dev) = line.split_whitespace().next() {
                devs.push(dev.to_string());
                matched_image = false;
            }
        }
    }
    for dev in devs {
        let _ = Command::new("hdiutil").args(["detach", &dev]).output();
    }
    Ok(())
}

#[cfg(target_os = "linux")]
pub fn unmount_iso(image_path: &Path) -> Result<()> {
    let abs = fs::canonicalize(image_path).unwrap_or_else(|_| image_path.to_path_buf());
    if let Ok(out) = Command::new("losetup").arg("-j").arg(&abs).output() {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            for line in text.lines() {
                if let Some((loop_dev, _)) = line.split_once(':') {
                    let loop_dev = loop_dev.trim();
                    if loop_dev.starts_with("/dev/loop") {
                        let u_ok = Command::new("udisksctl")
                            .args(["unmount", "-b", loop_dev])
                            .output()
                            .is_ok_and(|o| o.status.success());
                        if u_ok {
                            let _ = Command::new("udisksctl")
                                .args(["loop-delete", "-b", loop_dev])
                                .output();
                        } else if crate::platform::is_elevated() {
                            let _ = Command::new("umount").arg(loop_dev).output();
                            let _ = Command::new("losetup").args(["-d", loop_dev]).output();
                        }
                    }
                }
            }
        }
    }
    let mnt_dir = linux_mount_dir(&abs);
    if mnt_dir.exists() {
        if crate::platform::is_elevated() {
            let _ = Command::new("umount").arg(&mnt_dir).output();
        } else {
            let _ = Command::new("fusermount").args(["-u"]).arg(&mnt_dir).output();
        }
        let _ = fs::remove_dir(&mnt_dir);
    }
    Ok(())
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub fn unmount_iso(_image_path: &Path) -> Result<()> {
    Ok(())
}

/// Opens a mounted drive letter, mount path, or folder in the native file manager.
pub fn open_in_explorer(target: &str) {
    #[cfg(windows)]
    let _ = Command::new("explorer.exe").arg(target).spawn();
    #[cfg(target_os = "macos")]
    let _ = Command::new("open").arg(target).spawn();
    #[cfg(target_os = "linux")]
    let _ = Command::new("xdg-open").arg(target).spawn();
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    let _ = target;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mapfile::SectorState;

    #[test]
    fn damage_report_flags_only_overlapping_files() {
        let scan = ContentScan {
            filesystem: "ISO 9660".into(),
            volume_label: "TEST".into(),
            files: vec![
                DiscFile {
                    path: "DCIM/GOOD.JPG".into(),
                    size_bytes: 4096,
                    extents: vec![(10, 2)],
                    category: FileCategory::Photo,
                    timestamp: None,
                },
                DiscFile {
                    path: "DCIM/HURT.JPG".into(),
                    size_bytes: 8192,
                    extents: vec![(20, 4)],
                    category: FileCategory::Photo,
                    timestamp: None,
                },
                DiscFile {
                    path: "AUTORUN.EXE".into(),
                    size_bytes: 2048,
                    extents: vec![(30, 1)],
                    category: FileCategory::Other,
                    timestamp: None,
                },
            ],
            photo_count: 2,
            other_count: 1,
            ..Default::default()
        };

        let mut map = SectorMap::new(50, 2048);
        map.set_range(0, 50, SectorState::Finished);
        map.set_range(22, 1, SectorState::Bad);
        map.set_range(30, 1, SectorState::NonTrimmed);

        let report = evaluate_damage(scan, &map);
        assert_eq!(report.damaged_photos, 1);
        assert_eq!(report.damaged_videos, 0);
        assert_eq!(report.damaged_other, 1);
        assert_eq!(report.damaged_count(), 2);

        let hurt = report
            .files
            .iter()
            .find(|f| f.file.path == "DCIM/HURT.JPG")
            .unwrap();
        assert_eq!(hurt.missing_sectors, 1);
        assert_eq!(hurt.bad_sectors, 1);
        assert!((hurt.health_pct - 75.0).abs() < 0.01);

        let good = report
            .files
            .iter()
            .find(|f| f.file.path == "DCIM/GOOD.JPG")
            .unwrap();
        assert!(!good.is_damaged());
    }
}
