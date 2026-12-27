# DiscReaper v0.7 — Cross-Platform RAW SCSI Optical Recovery Lab

Hardcore cross-platform raw SCSI direct-read CD/DVD recovery tool written in Rust — built to rescue old, scratched, or degrading optical media where standard OS copying gives up. Supports **Windows** (SPTI), **Linux** (`SG_IO`), and **macOS** (IOKit `SCSITaskDeviceInterface`). Includes a **Dark / Retro Hardware-Lab GUI**, live terminal TUI, Forensic File Carver, Multi-Drive Merge, DVD-Video → Cloud MP4 converter, and automatic Google Photos / iCloud date preservation.

## Download

Grab the latest ready-to-run builds from **[GitHub Releases](https://github.com/King4s/discreaper/releases/latest)**:

- **Windows x64 (portable):** `discreaper-v0.7.0-windows-x86_64.zip` (`discreaper.exe`, `README.md`, `LICENSE`)
- **Windows x64 (standalone):** `discreaper-v0.7.0-windows-x86_64.exe`
- **Linux x64:** `discreaper-v0.7.0-linux-x86_64.tar.gz` (`discreaper`, `README.md`, `LICENSE`)
- **macOS Apple Silicon:** `discreaper-v0.7.0-macos-arm64.tar.gz` (`discreaper`, `README.md`, `LICENSE`)
- **Checksums:** `SHA256SUMS.txt`

On Windows, extract and right-click **`discreaper.exe` → Run as Administrator** (required for raw SCSI/SPTI drive access). On Linux/macOS, extract and run with sufficient device permissions (`sudo` or `cdrom`/`disk` group on Linux). Optional: install `ffmpeg` (`winget install Gyan.FFmpeg` / `apt install ffmpeg` / `brew install ffmpeg`) for DVD → MP4 conversion and video `creation_time` date stamping.

## Features

### Raw Hardware Recovery Engine
- **Cross-platform raw SCSI pass-through**:
  - **Windows:** Direct SPTI pass-through (`IOCTL_SCSI_PASS_THROUGH_DIRECT`).
  - **Linux:** Native `SG_IO` ioctl pass-through over `/dev/sr*` / `/dev/sg*` (non-blocking open, automatic `RO` fallback).
  - **macOS:** Native IOKit `SCSITaskDeviceInterface` / `MMCDeviceInterface` over `IOSCSIMultimediaCommandsDevice` (with automatic `diskutil unmountDisk force` when a volume is busy).
  - Uses a 4096-byte page-aligned DMA buffer for reliable USB-to-SATA bridge operation.
  - Pure CDB length, timeout clamping, residual byte math, Unix errno classification, and `SG_IO`/IOKit outcome classification kernels are **formally verified in Fang** (`fang/scsi_transport_core.fg` → `crates/discreaper-verified`).
- **Universal CD & DVD support**:
  - `data` (`2048 B`): Data CD, DVD, Blu-ray (`READ(12)` with automatic `FUA` and `READ(10)` fallback).
  - `raw` (`2352 B`): Raw `READ CD (0xBE)` with automatic `.cue` sheet generation.
  - `raw-c2` (`2352 B + 294 B C2`): Raw CD reading with C2 error pointers and multi-read majority voting.
  - `auto`: Automatically selects the best mode from disc profile, track table, and file extension.
- **5-Phase Rescue Engine + Per-Sector Speed Sweep**:
  1. `Copy`: Fast chunk sweep with adaptive skipping over bad regions (`--skip` → `--max-skip`).
  2. `Trim`: Single-sector boundary trimming forward and backward (`*` → `/`).
  3. `Scrape`: Drops to 4x speed and reads remaining sectors one-by-one (`/` → `-`).
  4. `Hammer`: Retries bad sectors (`--retries`, `--infinite`, or `--stop-after-stale N`), flips direction each pass, performs **laser re-seek** against a known-good sector with FUA, **sweeps speeds (`4x → 2x → 8x → 1x → 16x → MAX`) over the same sector** via both `SET CD SPEED (0xBB)` and `SET STREAMING (0xB6)`, remembers the disc's **sweet-spot speed**, performs **laser recalibration** (spin down/up), and runs **thermal cooldown pauses** (`--cooldown-secs`) after 12 consecutive errors.
  5. `Raw Salvage` (`--salvage-raw`): Optional raw 2352 B → 2048 B extraction attempt on remaining bad Data CD sectors.
- **Software CD Mode-1 EDC (CRC-32)**: Promotes majority-voted raw Mode-1 sectors to `Finished (+)` as soon as ECMA-130 EDC passes.
- **`--outer-first`**: Attacks the outer edge first (ideal for discs affected by outer-edge disc-rot).
- **GNU `ddrescue`-compatible `.map` files & Multi-Drive Resume**: Saved atomically every 5 seconds. Move the same disc to another optical drive with a different laser and resume only the missing sectors.
- **Automatic USB Reset Recovery**: Reopens the device handle and waits for `TEST UNIT READY` on transport timeouts.

### Diagnostics, Forensics & Cloud Tools
- **Media ID / ATIP / ADIP Diagnosis (`probe`)**: Reads CD-R ATIP or DVD±R/RW MID to identify manufacturer, dye, and disc-rot risk (e.g., Verbatim MCC/AZO, Taiyo Yuden, CMC, Princo).
- **Content Scanner + Encrypted Data & Entropy Detection (`probe` / `--list-files` / `--only-photo-video`)**:
  - Parses Audio CD TOC, ISO 9660 + Joliet (multisession), and UDF directly over raw SCSI without mounting.
  - Detects encrypted archives & containers (**encrypted ZIP, RAR, 7z, OpenPGP/GPG, AxCrypt, KeePass, LUKS, BitLocker, OpenSSL `Salted__`**) and runs **Shannon entropy (`>= 7.85 bits/byte`)** checks on the 8 largest non-media files and unreadable raw discs (TrueCrypt/VeraCrypt) so encrypted photos are never skipped.
- **Next-Step Advisor**: Evaluates each finished dump/rescue and presents prioritized 1-click actions (GUI) and copy-pasteable commands (CLI).
- **Interactive Fast-Dump → Mount → Surgical Rescue (`dump --fast` + `rescue`)**: Skip bad sectors first, mount the ISO to browse in Explorer, select only the damaged files that matter, and run targeted Hammer on those exact sectors.
- **Forensic File Carver (`carve`)**: Recovers JPEG (with EXIF date), PNG, MP4/MOV, AVI, MPEG/VOB, and TIFF/CR2 directly from raw sectors even when the filesystem is completely dead.
- **Fault-Tolerant Extractor (`extract`)**: Extracts files directly into `intact/` and `partial/` without aborting on unreadable sectors, **preserving original ISO/UDF timestamps** and injecting EXIF `DateTimeOriginal` into JPEGs that lack EXIF.
- **Multi-Drive Merge (`merge`)**: Combines multiple `.iso/.bin` + `.map` dumps of the same disc into a single master image.
- **DVD-Video / VOB / VCD → Cloud MP4 / MKV (`to-mp4`)**: Streams VTS title sets directly into `ffmpeg` with fault-tolerant flags (`bwdif` deinterlacing, `libx264`, AAC 192k, `+faststart`), automatic disc-date `creation_time`, or `--preset smooth50` (50/60fps bob deinterlace) / `--preset lossless-mkv`.
- **Google Photos / iCloud Date Stamper (`set-date`)**: Losslessly writes `creation_time` into MP4/MOV/M4V/MKV (`ffmpeg -c copy`), injects EXIF `DateTimeOriginal` into JPEGs missing EXIF, and updates Windows `CreationTime` / `LastWriteTime`.
- **Interactive HTML Report (`report --html`)**: Self-contained report with an area-proportional circular CD/DVD spiral map, LBA/file hover tooltip, filterable table, and SHA-256 checksum.

## Graphical User Interface (GUI)

Run `discreaper.exe` with no arguments (or `discreaper.exe gui`). Includes 4 themes: **`DARK`** (default), **`CRT GREEN`**, **`AMBER`**, and **`WIN98`**:
- **Admin elevation badge** with 1-click **Restart as Admin**
- **Saved settings** (`%APPDATA%\DiscReaper\config.ini`), **disk space guard**, **duplicate fingerprint warning**, **non-blocking async probe**, **inline file list preview**, and **completion chime**
- **6 Tabs**:
  1. `PROBE & DUMP` — Drive inspection, Media ID, media/crypto verdict, and dump configuration
  2. `LIVE MONITOR` — Circular optical disc platter map (or 2D matrix), Control Deck, SCSI Sense Console, and Next-Step Advisor
  3. `FILES & RESCUE` — Load `.iso/.bin`, mount in Explorer, select damaged files, surgical rescue, extraction, and HTML report
  4. `CARVE & MERGE` — Background Forensic File Carver and Multi-Drive Merge
  5. `STACK / BATCH` — Batch processing with auto-skip of music discs, auto-resume by fingerprint, and auto-eject
  6. `DVD → MP4` — DVD-Video/VOB/VCD converter + Existing Folder/File Date Stamper

## Requirements & Build

- **Windows (x64 or x86):** Run as **Administrator** for raw SCSI/SPTI access. Optional: `winget install Gyan.FFmpeg`.
- **Linux (x64 / arm64):** Add your user to the `optical` or `cdrom` group (e.g. `sudo usermod -aG optical $USER` and re-login) or run with `sudo` for raw `SG_IO` access. For ISO mounting install `udisks2` (`udisksctl`) or `fuseiso`. Optional: `ffmpeg` (`sudo pacman -S ffmpeg` / `sudo apt install ffmpeg`).
- **macOS (Apple Silicon / Intel):** Raw IOKit MMC access works natively via `SCSITaskDeviceInterface`; DiscReaper automatically unmounts mounted volumes via `diskutil unmountDisk force` when requesting exclusive access. Optional: `brew install ffmpeg`.

```bash
cargo test --workspace
cargo build --release --workspace
```

### Linux / macOS CLI Examples

```bash
# List optical drives
./target/release/discreaper list

# Linux (typical drive path: /dev/sr0)
./target/release/discreaper probe /dev/sr0 --list-files
./target/release/discreaper dump /dev/sr0 -o vacation.iso --fast --outer-first --mount-after

# macOS (typical selector: optical0 or /dev/rdisk2)
./target/release/discreaper probe optical0 --list-files
./target/release/discreaper dump /dev/rdisk2 -o vacation.iso --fast --mount-after
```

## CLI Examples

```powershell
# Launch GUI (Dark Mode default)
.\target\release\discreaper.exe

# List optical drives
.\target\release\discreaper.exe list

# Inspect disc (Media ID, media/crypto counts, extensions, fingerprint, file list)
.\target\release\discreaper.exe probe E: --list-files --check-dir D:\Archive

# Fast dump starting from outer edge, then mount ISO
.\target\release\discreaper.exe dump E: -o vacation.iso --fast --outer-first --mount-after

# Interactive file picker + surgical Hammer on selected damaged files
.\target\release\discreaper.exe rescue E: vacation.iso --retries 15 --stop-after-stale 3

# Raw 2352 B CD dump with C2 pointers + .cue sheet
.\target\release\discreaper.exe dump E: -o disc.bin --mode raw-c2

# Fault-tolerant extraction with automatic historical dates & JPEG EXIF
.\target\release\discreaper.exe extract vacation.iso -o D:\Photos

# Carve photos/videos from a disc with a destroyed filesystem
.\target\release\discreaper.exe carve vacation.iso -o D:\Carved

# Merge dumps from two different optical drives
.\target\release\discreaper.exe merge drive1.iso drive2.iso -o master.iso

# Convert DVD-Video (.iso or VIDEO_TS folder) to Cloud-ready MP4 / 50fps / lossless MKV
.\target\release\discreaper.exe to-mp4 family_dvd.iso -o D:\Movies --preset cloud-mp4 --date 2009-08-10
.\target\release\discreaper.exe to-mp4 family_dvd.iso -o D:\Movies --preset smooth50
.\target\release\discreaper.exe to-mp4 family_dvd.iso -o D:\Movies --preset lossless-mkv

# Auto-detect & stamp existing videos & photos for Google Photos / iCloud
# (searches EXIF, PNG tIME, AVI IDIT, MP4/MOV mvhd, camcorder MDPM, IFO, filenames, ffprobe, and sibling ISOs)
.\target\release\discreaper.exe set-date D:\Restore
# Or pull the original burn date straight from an inserted disc or ISO:
.\target\release\discreaper.exe set-date D:\Restore --from-disc E:
# Manual override if a recording has no surviving date anywhere:
.\target\release\discreaper.exe set-date D:\Restore --date 2009-08-10

# Generate interactive HTML report + SHA-256
.\target\release\discreaper.exe report master.iso --html --sha256

# Batch mode for a stack of discs (auto-skip music, auto-resume, auto-eject)
.\target\release\discreaper.exe batch E: --out-dir D:\Archive --fast
```

## Testing & Verification

All 5 core kernels in `fang/` are formally proved, strictly audited (`--no-alloc --no-recursion`), SHA-256 certified, and exported to zero-`unsafe` (`#![forbid(unsafe_code)]`) Rust in `crates/discreaper-verified/` via **Fang `2026.12.27+1800`** (427/427 VCs proved):

- `fang/scsi_transport_core.fg` (12/12 VCs) — SCSI CDB/timeout/DMA bounds, Linux `SG_IO` & macOS `IOKit` status classification
- `fang/cd_ecc.fg` (98/98 VCs) — ECMA-130 Mode-1 EDC CRC-32, sync/mode offsets, MSF math
- `fang/scsi_sense.fg` (59/59 VCs) — Fixed (`0x70`/`0x71`) & Descriptor (`0x72`/`0x73`) SCSI sense parser & classifier
- `fang/calendar.fg` (109/109 VCs) — Civil/Unix calendar, Windows `FILETIME`, BCD, historical age
- `fang/crypto_magic.fg` (149/149 VCs) — Encrypted container & known-plain sector magic classifier

```bash
for m in scsi_transport_core cd_ecc scsi_sense calendar crypto_magic; do
  fang check "fang/$m.fg" --cache
  fang audit "fang/$m.fg" --strict --no-alloc --no-recursion
  fang cert --verify --reprove "fang/$m.cert.json"
  fang test "fang/$m.fg"
done
cargo test --workspace
```

## License

MIT
