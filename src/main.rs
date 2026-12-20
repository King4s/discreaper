mod cli_output;
mod disc;
mod engine;
mod mapfile;
mod scsi;
mod tui;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;

use anyhow::{anyhow, Context, Result};
use clap::{Parser, Subcommand, ValueEnum};

use crate::disc::{generate_cue_sheet, probe_disc, ReadMode, RequestedMode};
use crate::engine::{EngineConfig, EngineSnapshot, RescueEngine};
use crate::mapfile::SectorMap;
use crate::scsi::mmc::MmcDrive;
use crate::scsi::spti::{enumerate_optical_drives, SptiTransport};
use crate::scsi::{normalize_drive_path, ScsiError};

#[derive(Parser)]
#[command(
    name = "discreaper",
    version,
    about = "Hardcore Windows raw SCSI/SPTI direkte CD/DVD-læser og redningsværktøj"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Vis fundne optiske drev på systemet
    List,

    /// Undersøg skiven via rå SCSI-kommandoer (profil, C2, TOC, kapacitet)
    Probe {
        /// Drevbogstav eller enhedssti (fx E: eller \\.\E:)
        drive: String,
        /// Overstyr sektorantal ved ødelagt TOC
        #[arg(long)]
        sectors: Option<u64>,
    },

    /// Dump en CD/DVD med multi-fase redningsmotor, mapfile-resume og live TUI
    Dump {
        /// Drevbogstav eller enhedssti (fx E: eller \\.\E:)
        drive: String,

        /// Output image-fil (fx backup.iso eller backup.bin)
        #[arg(short, long)]
        output: PathBuf,

        /// Sti til GNU ddrescue-kompatibel mapfile (standard: <output>.map)
        #[arg(long)]
        map: Option<PathBuf>,

        /// Læsetilstand
        #[arg(long, value_enum, default_value_t = CliMode::Auto)]
        mode: CliMode,

        /// Sektorer per læsning i hurtig Copy-fase
        #[arg(long, default_value_t = 16)]
        chunk: u32,

        /// Start-hop ved fejl i Copy-fase
        #[arg(long, default_value_t = 64)]
        skip: u64,

        /// Maksimalt adaptivt hop ved gentagne fejl
        #[arg(long, default_value_t = 4096)]
        max_skip: u64,

        /// Antal Hammer-runder for genstridige sektorer
        #[arg(long, default_value_t = 10)]
        retries: u32,

        /// Giv aldrig op i Hammer-fasen (uendelige runder indtil Q)
        #[arg(long)]
        infinite: bool,

        /// Minimal distance i sektorer for laser re-seek anker-læsning
        #[arg(long, default_value_t = 20_000)]
        reseek_distance: u64,

        /// Antal multi-reads til C2 majority voting
        #[arg(long, default_value_t = 5)]
        c2_votes: usize,

        /// Start-hastighed som multiplikator (fx 4 for 4x); udelad for MAX
        #[arg(long)]
        speed: Option<u16>,

        /// Overstyr total sektorantal ved ødelagt TOC
        #[arg(long)]
        sectors: Option<u64>,

        /// Prøv rå READ CD (0xBE) salvage på tilbageværende dårlige Data CD-sektorer
        #[arg(long)]
        salvage_raw: bool,

        /// Slå justering af SCSI Mode Page 0x01 (Error Recovery) fra
        #[arg(long)]
        no_tune: bool,

        /// Brug simpel rullende tekst-udskrift i stedet for live TUI
        #[arg(long)]
        no_tui: bool,

        /// Sti til .cue-fil ved rå CD-dump (standard: <output>.cue)
        #[arg(long)]
        cue: Option<PathBuf>,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliMode {
    Auto,
    Data,
    Raw,
    RawC2,
}

impl From<CliMode> for RequestedMode {
    fn from(m: CliMode) -> Self {
        match m {
            CliMode::Auto => Self::Auto,
            CliMode::Data => Self::Data2048,
            CliMode::Raw => Self::RawCd2352,
            CliMode::RawC2 => Self::RawCd2352C2,
        }
    }
}

fn default_map_path(output: &Path) -> PathBuf {
    let mut s = output.as_os_str().to_os_string();
    s.push(".map");
    PathBuf::from(s)
}

fn default_cue_path(output: &Path) -> PathBuf {
    output.with_extension("cue")
}

fn format_open_error(err: ScsiError) -> anyhow::Error {
    match err {
        ScsiError::AccessDenied { path } => anyhow!(
            "Adgang nægtet til {path}.\n\
             Windows kræver Administrator-rettigheder for rå SCSI/SPTI-adgang.\n\
             Åbn PowerShell eller Terminal som Administrator og kør kommandoen igen.\n\
             (Access denied — please run this terminal as Administrator for raw SPTI access.)"
        ),
        other => anyhow!(other),
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Commands::List => {
            let drives = enumerate_optical_drives();
            cli_output::print_drive_list(&drives);
            Ok(())
        }
        Commands::Probe { drive, sectors } => {
            let dev = normalize_drive_path(&drive)?;
            let transport = SptiTransport::open(&dev).map_err(format_open_error)?;
            let mut mmc = MmcDrive::new(transport);
            let info = probe_disc(&mut mmc, sectors).map_err(format_open_error)?;
            cli_output::print_disc_info(&info);
            Ok(())
        }
        Commands::Dump {
            drive,
            output,
            map,
            mode,
            chunk,
            skip,
            max_skip,
            retries,
            infinite,
            reseek_distance,
            c2_votes,
            speed,
            sectors,
            salvage_raw,
            no_tune,
            no_tui,
            cue,
        } => {
            let dev = normalize_drive_path(&drive)?;
            let transport = SptiTransport::open(&dev).map_err(format_open_error)?;
            let mut mmc = MmcDrive::new(transport);
            let info = probe_disc(&mut mmc, sectors).map_err(format_open_error)?;

            let resolved_mode: ReadMode = info.resolve_read_mode(mode.into(), &output);
            let map_path = map.unwrap_or_else(|| default_map_path(&output));
            let sector_size = resolved_mode.image_sector_size() as u64;

            let sector_map = if map_path.exists() {
                let loaded = SectorMap::load(&map_path, sector_size)
                    .with_context(|| format!("Kunne ikke indlæse mapfile {}", map_path.display()))?;
                println!(
                    "Genoptager fra {} ({:.2}% allerede reddet, {} dårlige)",
                    map_path.display(),
                    loaded.stats().recovered_pct(),
                    loaded.stats().bad
                );
                loaded
            } else {
                SectorMap::new(info.total_sectors, sector_size)
            };

            // Generate .cue sheet for raw CD dumps automatically.
            if resolved_mode.is_raw_cd() {
                let cue_path = cue.unwrap_or_else(|| default_cue_path(&output));
                let bin_name = output
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("disc.bin");
                let cue_text = generate_cue_sheet(bin_name, &info);
                if let Err(e) = fs::write(&cue_path, cue_text) {
                    eprintln!("Advarsel: kunne ikke skrive .cue ({}): {e}", cue_path.display());
                }
            }

            let cfg = EngineConfig {
                drive_path: dev,
                drive_model: info.inquiry.display_name(),
                disc_profile_name: info.profile.name().to_string(),
                disc_family: info.profile.family(),
                mode: resolved_mode,
                image_path: output,
                map_path,
                chunk_sectors: chunk.max(1),
                skip_sectors: skip.max(1),
                max_skip_sectors: max_skip.max(skip.max(1)),
                retries,
                infinite,
                reseek_distance,
                c2_votes: c2_votes.max(1),
                salvage_raw,
                initial_speed_mult: speed,
                capacity_is_estimated: info.capacity_is_estimated,
                tune_error_recovery: !no_tune,
            };

            let snapshot = Arc::new(Mutex::new(EngineSnapshot::new(&cfg, sector_map.stats())));
            let (cmd_tx, cmd_rx) = mpsc::channel();
            let snap_worker = snapshot.clone();

            let mut engine = RescueEngine::new(mmc, cfg, sector_map, snap_worker, cmd_rx)
                .context("Kunne ikke initialisere redningsmotoren")?;

            let worker = thread::spawn(move || {
                engine.run();
            });

            if no_tui {
                cli_output::run_plain_progress(snapshot);
            } else {
                tui::run_tui(snapshot, cmd_tx).context("TUI-fejl")?;
            }

            let _ = worker.join();
            Ok(())
        }
    }
}
