# DiscReaper v0.5 — RAW SCSI Optical Recovery Lab

Hardcore Windows raw SCSI/SPTI direkte CD/DVD-læser og professionelt redningsværktøj i Rust — med **Retro Hardware-Lab GUI**, live terminal TUI, File Carver, Multi-Drive Merge og CD Mode-1 EDC-verificering.

## GUI (`discreaper.exe` uden argumenter eller `discreaper.exe gui`)

Vælg mellem 4 temaer i toppen: **`DARK`** (standard dark mode), **`CRT GREEN`**, **`AMBER`** og **`WIN98`**:
- **Admin-indikator + ét-klik elevation**, **husket konfiguration** (`%APPDATA%\DiscReaper\config.ini`), **diskplads-tjek**, **dublet-/allerede-dumpet advarsel** (via fingerprint), **lydsignal når færdig** (`🔔`), **non-blocking async probe**, **fil-liste før dump** og **automatisk TXT + HTML-rapport**.
- **1. PROBE & DUMP**: Raw SCSI probe, Media ID/disc-rot diagnose, billeder/video/musik-tjek, fast dump, yderkant-først, per-sektor fart-sweep og kølepause.
- **2. LIVE MONITOR**: Live **cirkulært optisk skivekort** (skiftbar til 2D Matrix) med animeret cyan laserhoved, segmenteret progressbar, kontrol-deck og SCSI Sense-konsol.
- **3. FILER & RESCUE**: Indlæs `.iso/.bin`, filtrér & søg, mount/åbn i Stifinder, markér besk. billeder/video, kør kirurgisk redning, udpak filer direkte eller åbn den interaktive HTML-rapport.
- **4. CARVE & MERGE**: Forensic File Carver (redder foto/video uden filsystem) og Multi-Drive Merge (flet 2 dumps fra forskellige lasere).
- **5. STAK / BATCH**: Start stak-mode med auto-skip af musik, auto-resume via fingerprint og auto-eject.
- **6. DVD → MP4**: Konvertér gamle DVD-Video (`.iso/.bin` eller `VIDEO_TS`/VOB/VCD) direkte til **Cloud-klar H.264 MP4** (Google Photos, iCloud, OneDrive, TV, mobil), **Smooth 50/60fps** (bob deinterlace til videokameraer) eller **tabsfri MKV** via `ffmpeg`.

## Pro-funktioner (CLI + GUI)

- **Rå Windows SPTI pass-through (`IOCTL_SCSI_PASS_THROUGH_DIRECT`)** med 4096-byte page-aligned DMA-buffer og automatisk USB-reset/reopen.
- **Media ID / ATIP / ADIP diagnose** (`probe`): Aflæser CD-R ATIP eller DVD±R MID og viser producent samt *disc-rot*-risiko.
- **Smart rå indholds-scanner + krypto/entropi-detektion** (`probe` / `probe --list-files` / `--only-photo-video`):
  - Audio-CD (TOC), ISO 9660 + Joliet (multisession) og UDF med billeder/video/krypteret/arkiver/musik-optælling, **top filtyper** og SHA-256 fingerprint.
  - Genkender krypterede arkiver og containere (**krypteret ZIP, RAR, 7z, GPG/PGP, AxCrypt, KeePass, LUKS, BitLocker, OpenSSL `Salted__`**) samt **Shannon-entropi (`≥ 7.85 bits/byte`)** på både de 8 største ikke-mediefiler og rå headerløse diske (TrueCrypt/VeraCrypt) — så krypterede billeder **aldrig** springes over!
- **5-faset motor + per-sektor fart-sweep + termisk beskyttelse**:
  - `Copy` → `Trim` → `Scrape` → `Hammer` (+ valgfri `Raw Salvage`).
  - Sweeper **`4x → 2x → 8x → 1x → 16x → MAX`** hen over *samme sektor* via `SET CD SPEED (0xBB)` + `SET STREAMING (0xB6)`.
  - Husker skivens **sweet-spot** hastighed, kører **laser-genkalibrering** (`spin down → spin up`), og holder **termisk kølepause** (`--cooldown-secs`) efter 12 fejl i træk.
  - **`--outer-first`**: Angriber yderkanten først (godt mod *disc-rot*).
- **Software CD Mode-1 EDC (CRC-32)**: Når majority voting på rå CD-læsninger rammer gyldig ECMA-130 EDC, promoveres sektoren direkte til `Finished (+)`.
- **Forensic File Carver (`carve`)**: Redder JPEG (inkl. EXIF-dato), PNG, MP4/MOV, AVI, MPEG/VOB og TIFF/CR2 direkte fra rå sektorer selv ved 100% dødt filsystem.
- **Fejl-tolerant fil-udpakning (`extract`)**: Kopierer direkte til `intakte/` og `delvist_reddede/` uden at stoppe ved dårlige sektorer.
- **Multi-Drive Merge (`merge`)**: Fletter flere `.iso/.bin` + `.map` dumps fra forskellige drev til én master-ISO.
- **Interaktiv HTML-rapport (`report --html` / automatisk ved `dump`)**: Selvstændig dark-retro rapport med cirkulært CD/DVD-spiralkort, hover-tooltip (LBA + filnavn) og filtrerbar filtabel.

## Krav & Byg

- Windows (x64 eller x86) — **kør som Administrator** for rå SCSI/SPTI-adgang.

```powershell
cargo build --release
```

## CLI-eksempler

```powershell
# Start Retro GUI
.\target\release\discreaper.exe

# Diagnose: Media ID + billeder/video/musik + fingerprint
.\target\release\discreaper.exe probe E:

# Hurtig dump + yderkant først + mount ISO bagefter
.\target\release\discreaper.exe dump E: -o ferie.iso --fast --outer-first --mount-after

# Filvælger + kirurgisk Hammer på kun valgte billeder/videoer
.\target\release\discreaper.exe rescue E: ferie.iso --retries 15 --stop-after-stale 3

# Udpak alle billeder/videoer (også delvise) uden om Windows Stifinder
.\target\release\discreaper.exe extract ferie.iso -o D:\Billeder

# Carve foto/video hvis filsystemet er helt dødt
.\target\release\discreaper.exe carve ferie.iso -o D:\Carved

# Flet dumps fra 2 forskellige drev
.\target\release\discreaper.exe merge drev1.iso drev2.iso -o master.iso

# Konvertér DVD-Video (ISO eller VIDEO_TS-mappe) til Cloud-klar MP4 / Smooth 50fps / tabsfri MKV
.\target\release\discreaper.exe to-mp4 ferie_dvd.iso -o D:\Film --preset cloud-mp4 --date 2009-08-10
.\target\release\discreaper.exe to-mp4 ferie_dvd.iso -o D:\Film --preset smooth50
.\target\release\discreaper.exe to-mp4 ferie_dvd.iso -o D:\Film --preset lossless-mkv

# Datomærk eksisterende videoer/billeder (Google Fotos / iCloud creation_time + EXIF + fildato)
.\target\release\discreaper.exe set-date D:\Restore --date 2009-08-10

# HTML-rapport med cirkulært CD/DVD-kort
.\target\release\discreaper.exe report master.iso --html --sha256

# Stak-mode til en hel bunke skiver
.\target\release\discreaper.exe batch E: --out-dir D:\Redning --fast
```

## Test

```powershell
cargo test
```
