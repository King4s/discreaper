# DiscReaper

Hardcore Windows raw SCSI/SPTI direkte CD/DVD-læser og redningsværktøj bygget i Rust — designet til ridset/beskadiget optisk medie, hvor almindelig Windows-kopiering giver op.

## Funktioner

- **Rå Windows SPTI pass-through (`IOCTL_SCSI_PASS_THROUGH_DIRECT`)**: Taler direkte med det optiske drev uden om Windows' filsystem-cache og retry-begrænsninger. Bruger 4096-byte page-aligned DMA-buffer til stabil drift på USB-drev.
- **Universal CD & DVD support**:
  - `data` (`2048 B`): Data-CD, DVD, Blu-ray (`READ(12)` med automatisk `FUA`- og `READ(10)`-fallback).
  - `raw` (`2352 B`): Rå `READ CD (0xBE)` med automatisk `.cue`-generering.
  - `raw-c2` (`2352 B + 294 B C2`): Rå CD-læsning med C2-fejlpegerdetektion og multi-read majority voting.
  - `auto`: Vælger automatisk den bedste tilstand ud fra diskprofil, spor og filendelse.
- **5-faset "giv aldrig op"-motor**:
  1. **Copy**: Hurtig gennemgang i chunks (`--chunk`) med adaptivt spring hen over ridser (`--skip` → `--max-skip`).
  2. **Trim**: Enkeltsektor-afgrænsning forfra og bagfra af hvert beskadiget område (`*` → `/`).
  3. **Scrape**: Sænker hastigheden til 4x og læser hver tilbageværende sektor enkeltvis (`/` → `-`).
  4. **Hammer**: Kører `--retries` (eller `--infinite`) runder på alle `-` sektorer med skiftende retning, hastighedscyklus (`4x → 2x → 8x → 1x → MAX`), laser re-seek via kendt-god sektor (med FUA) og C2 majority voting.
  5. **Raw Salvage (`--salvage-raw`)**: Valgfrit forsøg på at udtrække 2048 B brugerdata fra rå 2352 B CD-sektorer for tilbageværende `-` sektorer (beholdes som `-` i `.map`).
- **GNU `ddrescue`-kompatibel `.map`-fil & multi-drev resume**:
  - Gemmes atomisk hvert 5. sekund, ved faseskift, ved pause og ved afslutning.
  - Flyt den samme skive over i et andet optisk drev, kør samme kommando, og DiscReaper fortsætter kun på de sektorer der stadig mangler!
- **Automatisk USB-reset-gendannelse**: Genåbner drev-handlet og venter på `TEST UNIT READY`, hvis en ridse får USB-broen til at timeout/reset.
- **Live terminal TUI** med farvet 2D-sektorkort, hastighed, ETA, C2/CSS/USB-tællere og rullende SCSI Sense-log.

## Krav

- Windows (x64 eller x86)
- **Kør terminalen som Administrator** — Windows kræver administratorrettigheder for rå SCSI/SPTI-adgang (`\\.\E:`).

## Byg

```powershell
cargo build --release
```

Binærfil: `target\release\discreaper.exe`

## Brug

### 1. Find optiske drev
```powershell
.\target\release\discreaper.exe list
```

### 2. Undersøg en skive (profil, C2-støtte, spor, kapacitet)
```powershell
.\target\release\discreaper.exe probe E:
```

### 3. Red en DVD / Data-CD til ISO
```powershell
.\target\release\discreaper.exe dump E: -o redning.iso
```

### 4. Red en Audio / Mixed-mode CD (rå 2352 B + C2 + `.cue`)
```powershell
.\target\release\discreaper.exe dump E: -o album.bin --mode raw-c2
```

### 5. Total hardcore mode (giv aldrig op!)
```powershell
.\target\release\discreaper.exe dump E: -o redning.iso --infinite --salvage-raw --c2-votes 7 --chunk 8 --skip 32
```

### 6. Genoptag på et andet drev
Bare kør `dump` med samme `-o` (eller `--map`):
```powershell
.\target\release\discreaper.exe dump F: -o redning.iso --retries 20
```

### 7. Scriptvenlig tilstand uden TUI
```powershell
.\target\release\discreaper.exe dump E: -o redning.iso --no-tui
```

## Genvejstaster i TUI

| Tast | Funktion |
| --- | --- |
| `P` | Pause / genoptag (gemmer `.map` med det samme) |
| `S` | Skift hastighed (`4x → 2x → 8x → 1x → MAX`) |
| `R` | Vend læseretning (forlæns / baglæns) |
| `N` | Spring til næste fase |
| `K` | Tving manuel laser re-seek |
| `E` | Skub skuffen ud |
| `Q` | Gem `.map` og afslut sikkert |

## Test

```powershell
cargo test
```

Enhedstests dækker SPTI-struct-layout (`size_of` / `offset_of!`), SCSI Sense-dekodning, FUA/`READ(10)`-fallback, TOC/`.cue`-generering, Mode 1/2-udtræk, mapfile-coalescing/roundtrip og en fuld mock-drev integrationstest af Copy → Trim → Scrape → Hammer, resume, USB-reset-gendannelse og C2 majority voting.
