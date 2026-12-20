# DiscReaper

Hardcore Windows raw SCSI/SPTI direkte CD/DVD-læser og redningsværktøj bygget i Rust — designet til gamle/ridsede skiver, hvor almindelig Windows-kopiering giver op.

## Funktioner

- **Rå Windows SPTI pass-through (`IOCTL_SCSI_PASS_THROUGH_DIRECT`)**: Taler direkte med det optiske drev uden om Windows' filsystem-cache og retry-begrænsninger. 4096-byte page-aligned DMA-buffer til stabil USB-drift.
- **Smart rå indholds-scanner før dump (`probe` / `--only-photo-video`)**:
  - Genkender **Audio CD (CD-DA)** øjeblikkeligt via TOC.
  - Læser **ISO 9660 + Joliet** (inkl. multisession) og **UDF** direkte over rå SCSI uden at mounte i Windows.
  - Viser disknavn, dato, antal **billeder / video / musik / andet**, unikt **SHA-256 fingerprint** og klar anbefaling (`DUMP` eller `SPRING OVER`).
- **5-faset "giv aldrig op"-motor + per-sektor hastighedssweep**:
  1. `Copy`: Hurtig chunk-læsning + adaptivt skip hen over ridser (`--skip` → `--max-skip`).
  2. `Trim`: Enkeltsektor-afgrænsning forfra/bagfra (`*` → `/`).
  3. `Scrape`: 4x hastighed, enkeltsektor (`/` → `-`).
  4. `Hammer`: Kører `--retries` (eller `--infinite` / `--stop-after-stale N`), skifter retning, udfører **laser re-seek** med FUA, **sweeper hastigheder (`4x → 2x → 8x → 1x → 16x → MAX`) direkte over samme sektor** via både `SET CD SPEED (0xBB)` og `SET STREAMING (0xB6)`, husker skivens **sweet-spot hastighed**, kører **laser-genkalibrering** (spin down/up) efter en tom runde, og laver **C2 majority voting** på rå CD'er.
  5. `Raw Salvage` (`--salvage-raw`): Valgfrit forsøg på rå 2352 B → 2048 B redning for Data CD.
- **Hurtig dump → Mount & kig i Stifinder → Kirurgisk fil-redning (`dump --fast` + `rescue`)**:
  - Tag en hurtig første dump, hvor defekte steder springes over og filsystem-headere prioriteres.
  - Kør `discreaper rescue E: dump.iso`: tryk `O` for at mounte ISO'en i Windows og kigge i Stifinder, markér præcis de beskadigede billeder/videoer du vil redde (`Space` / `M`), og tryk `Enter` — DiscReaper afmonterer automatisk ISO'en og hamrer **kun de manglende sektorer i de valgte filer**!
- **GNU `ddrescue`-kompatibel `.map`-fil & multi-drev auto-resume**:
  - Gemmes atomisk hvert 5. sekund, ved pause, faseskift og afslutning.
  - Flyt skiven over i et andet drev med en bedre/kraftigere laser — DiscReaper springer automatisk alle `+` sektorer over.
- **Stak-mode (`batch`)**: Smid skiver i én efter én. Musik-CD'er og MP3-skiver springes over og skubbes ud automatisk; billeder/video dumpes med auto-navngivning, `.report.txt` + SHA-256 og auto-resume via fingerprint.
- **Filskade-rapport (`report`)**: Sammenholder `.map`-filens huller med filerne i ISO'en så du straks kan se præcis hvilke billeder/videoer der blev ramt.

## Krav

- Windows (x64 eller x86)
- **Kør terminalen som Administrator** for rå SCSI/SPTI-adgang (`\\.\E:`).

## Byg

```powershell
cargo build --release
```

## Kommandoer

### 1. Find drev & undersøg indhold (billeder/video vs. musik)
```powershell
.\target\release\discreaper.exe list
.\target\release\discreaper.exe probe E:
```

### 2. Hurtigt workflow: hurtig dump → kig → red kun udvalgte billeder/videoer
```powershell
# Trin 1: Hurtig Copy (springer defekte steder over og mounter ISO'en)
.\target\release\discreaper.exe dump E: -o ferie.iso --fast --mount-after

# Trin 2: Åbn interaktiv filvælger (O=mount+Stifinder, M=vælg besk. foto/video, Enter=red)
.\target\release\discreaper.exe rescue E: ferie.iso --retries 15 --stop-after-stale 3
```

### 3. Fuld hardcore dump (eller rå CD + C2 + `.cue`)
```powershell
# Standard DVD/Data-CD med smart stop efter 3 tomme runder
.\target\release\discreaper.exe dump E: -o redning.iso --stop-after-stale 3

# Audio / Mixed-mode / ridset CD (rå 2352 B + C2 + .cue)
.\target\release\discreaper.exe dump E: -o album.bin --mode raw-c2

# Giv aldrig op (uendelige Hammer-runder + per-sektor hastighedssweep)
.\target\release\discreaper.exe dump E: -o redning.iso --infinite --salvage-raw --c2-votes 7
```

### 4. Stak-mode (en hel bunke skiver!)
```powershell
.\target\release\discreaper.exe batch E: --out-dir D:\Redning --fast
```
*(Tilføj `--all-discs` hvis musik også skal dumpes.)*

### 5. Filskade-rapport på en eksisterende dump
```powershell
.\target\release\discreaper.exe report ferie.iso --sha256
```

## Genvejstaster

**Under `dump` / `rescue`:**

| Tast | Funktion |
| --- | --- |
| `P` | Pause / genoptag (gemmer `.map` med det samme) |
| `S` | Skift hastighed (`4x → 2x → 8x → 1x → 16x → MAX`) |
| `R` | Vend læseretning (forlæns / baglæns) |
| `N` | Spring til næste fase |
| `K` | Tving manuel laser re-seek |
| `C` | Genkalibrer laser (spin down → spin up) |
| `E` | Skub skuffen ud |
| `Q` | Gem `.map` og afslut sikkert |

**I `rescue` filvælger:** `↑/↓` naviger · `Space` vælg fil · `M` markér besk. foto/video · `A` markér alle besk. · `F` skift filter · `O` mount & åbn i Stifinder · `U` afmontér · `Enter` start kirurgisk redning · `Q` afslut.

## Test

```powershell
cargo test
```
