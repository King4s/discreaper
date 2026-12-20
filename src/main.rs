mod batch;
mod cli_output;
mod disc;
mod engine;
mod fs_probe;
mod mapfile;
mod picker;
mod report;
mod scsi;
mod tui;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;

use anyhow::{anyhow, Context, Result};
use clap::{Parser, Subcommand, ValueEnum};

use crate::batch::{run_batch, BatchOptions};
use crate::disc::{generate_cue_sheet, probe_disc, ReadMode, RequestedMode};
use crate::engine::{EngineConfig, EngineSnapshot, RescueEngine};
use crate::fs_probe::{compute_disc_fingerprint, scan_content, ContentVerdict, DriveSectorReader};
use crate::mapfile::SectorMap;
use crate::picker::{run_file_picker, PickerAction};
use crate::report::{
    analyze_damage, compute_sha256, mount_iso, open_in_explorer, print_damage_summary,
    unmount_iso, write_report_file,
};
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

    /// Undersøg skiven via rå SCSI (profil, C2, TOC, kapacitet, billeder/video/musik-tjek)
    Probe {
        /// Drevbogstav eller enhedssti (fx E: eller \\.\E:)
        drive: String,
        /// Overstyr sektorantal ved ødelagt TOC
        #[arg(long)]
        sectors: Option<u64>,
        /// Spring hurtig ISO/UDF indholds-scanning over
        #[arg(long)]
        no_scan: bool,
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

        /// Stop Hammer automatisk efter N runder i træk uden nye reddede sektorer
        #[arg(long)]
        stop_after_stale: Option<u32>,

        /// Slå per-sektor hastighedssweep (4x→2x→8x→1x→16x→MAX) fra i Hammer
        #[arg(long)]
        no_speed_sweep: bool,

        /// Hurtig dump: spring defekte steder over og kør kun Copy (+ prioriteret metadata)
        #[arg(long)]
        fast: bool,

        /// Dump kun skiver med billeder eller video (spring musik/andet over)
        #[arg(long)]
        only_photo_video: bool,

        /// Skub skuffen ud hvis skiven springes over
        #[arg(long)]
        eject_on_skip: bool,

        /// Skub skuffen ud når dump er færdig
        #[arg(long)]
        eject_when_done: bool,

        /// Mount ISO'en og åbn i Stifinder når dump er færdig
        #[arg(long)]
        mount_after: bool,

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

        /// Gem ikke .report.txt efter dump
        #[arg(long)]
        no_report: bool,

        /// Beregn ikke SHA-256 checksum i rapporten
        #[arg(long)]
        no_hash: bool,

        /// Sti til .cue-fil ved rå CD-dump (standard: <output>.cue)
        #[arg(long)]
        cue: Option<PathBuf>,
    },

    /// Analyser en eksisterende .iso/.bin + .map og vis præcis hvilke filer der er ramt
    Report {
        /// Sti til dumpede .iso eller .bin fil
        image: PathBuf,
        /// Sti til .map fil (standard: <image>.map)
        #[arg(long)]
        map: Option<PathBuf>,
        /// Sektorstørrelse for imaget (2048 eller 2352)
        #[arg(long, default_value_t = 2048)]
        sector_size: u64,
        /// Session start-LBA (for multisession CD'er)
        #[arg(long, default_value_t = 0)]
        session_lba: u64,
        /// Beregn SHA-256 checksum på image-filen
        #[arg(long)]
        sha256: bool,
    },

    /// Åbn filvælger for en hurtig-dumpet ISO (mount/kig i Stifinder) og kør kirurgisk Hammer på valgte filer
    Rescue {
        /// Drevbogstav eller enhedssti (fx E: eller \\.\E:)
        drive: String,
        /// Eksisterende .iso eller .bin fil fra en hurtig dump
        image: PathBuf,
        /// Sti til .map fil (standard: <image>.map)
        #[arg(long)]
        map: Option<PathBuf>,
        /// Antal Hammer-runder
        #[arg(long, default_value_t = 15)]
        retries: u32,
        /// Stop Hammer efter N runder i træk uden nye reddede sektorer
        #[arg(long)]
        stop_after_stale: Option<u32>,
        /// Giv aldrig op (uendelige runder indtil Q)
        #[arg(long)]
        infinite: bool,
        /// Slå per-sektor hastighedssweep fra
        #[arg(long)]
        no_speed_sweep: bool,
        /// Mount ISO'en og åbn i Stifinder bagefter
        #[arg(long)]
        mount_after: bool,
        /// Brug simpel tekst-udskrift i stedet for live TUI under redning
        #[arg(long)]
        no_tui: bool,
        /// Beregn SHA-256 efter redning
        #[arg(long)]
        sha256: bool,
    },

    /// Stak-mode: smid skiver i én efter én (auto-skip musik, auto-resume via fingerprint, auto-eject)
    Batch {
        /// Drevbogstav eller enhedssti (fx E: eller \\.\E:)
        drive: String,
        /// Output-mappe til alle redninger, .map og .report.txt
        #[arg(long)]
        out_dir: PathBuf,
        /// Dump også skiver uden billeder/video (slå musik-filter fra)
        #[arg(long)]
        all_discs: bool,
        /// Spring skiver med ulæseligt filsystem over (standard: dump dem for en sikkerheds skyld)
        #[arg(long)]
        skip_unknown: bool,
        /// Hurtig dump i batch (Copy kun — så kan du køre rescue på udvalgte bagefter)
        #[arg(long)]
        fast: bool,
        /// Antal Hammer-runder
        #[arg(long, default_value_t = 10)]
        retries: u32,
        /// Smart stop efter N runder uden nye reddede sektorer
        #[arg(long, default_value_t = 3)]
        stop_after_stale: u32,
        /// Sektorer per læsning i Copy-fase
        #[arg(long, default_value_t = 16)]
        chunk: u32,
        /// Start-hop ved fejl
        #[arg(long, default_value_t = 64)]
        skip: u64,
        /// Max adaptivt hop
        #[arg(long, default_value_t = 4096)]
        max_skip: u64,
        /// Minimal re-seek distance
        #[arg(long, default_value_t = 20_000)]
        reseek_distance: u64,
        /// C2 majority vote samples
        #[arg(long, default_value_t = 5)]
        c2_votes: usize,
        /// Fast start-hastighed
        #[arg(long)]
        speed: Option<u16>,
        /// Prøv raw salvage på dårlige Data CD-sektorer
        #[arg(long)]
        salvage_raw: bool,
        /// Slå Mode Page 0x01 tuning fra
        #[arg(long)]
        no_tune: bool,
        /// Brug simpel tekst-udskrift i stedet for TUI
        #[arg(long)]
        no_tui: bool,
        /// Beregn ikke SHA-256 checksums
        #[arg(long)]
        no_hash: bool,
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

fn default_report_path(output: &Path) -> PathBuf {
    let mut s = output.as_os_str().to_os_string();
    s.push(".report.txt");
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

fn run_engine_ui(
    mmc: MmcDrive<SptiTransport>,
    cfg: EngineConfig,
    sector_map: SectorMap,
    no_tui: bool,
) -> Result<()> {
    let snapshot = Arc::new(Mutex::new(EngineSnapshot::new(&cfg, sector_map.stats())));
    let (cmd_tx, cmd_rx) = mpsc::channel();
    let snap_worker = snapshot.clone();
    let mut engine = RescueEngine::new(mmc, cfg, sector_map, snap_worker, cmd_rx)
        .context("Kunne ikke initialisere redningsmotoren")?;
    let worker = thread::spawn(move || engine.run());
    if no_tui {
        cli_output::run_plain_progress(snapshot);
    } else {
        tui::run_tui(snapshot, cmd_tx).context("TUI-fejl")?;
    }
    let _ = worker.join();
    Ok(())
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Commands::List => {
            cli_output::print_drive_list(&enumerate_optical_drives());
            Ok(())
        }
        Commands::Probe {
            drive,
            sectors,
            no_scan,
        } => {
            let dev = normalize_drive_path(&drive)?;
            let transport = SptiTransport::open(&dev).map_err(format_open_error)?;
            let mut mmc = MmcDrive::new(transport);
            let info = probe_disc(&mut mmc, sectors).map_err(format_open_error)?;
            cli_output::print_disc_info(&info);
            if !no_scan {
                let ses = mmc.read_last_session_start().unwrap_or(0) as u64;
                let mut reader = DriveSectorReader { drive: &mut mmc };
                let scan = scan_content(&mut reader, ses, &info.tracks, 256);
                let fp = compute_disc_fingerprint(&info, &mut reader, ses);
                cli_output::print_content_scan(&scan, &fp);
            }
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
            stop_after_stale,
            no_speed_sweep,
            fast,
            only_photo_video,
            eject_on_skip,
            eject_when_done,
            mount_after,
            reseek_distance,
            c2_votes,
            speed,
            sectors,
            salvage_raw,
            no_tune,
            no_tui,
            no_report,
            no_hash,
            cue,
        } => {
            let dev = normalize_drive_path(&drive)?;
            let transport = SptiTransport::open(&dev).map_err(format_open_error)?;
            let mut mmc = MmcDrive::new(transport);
            let info = probe_disc(&mut mmc, sectors).map_err(format_open_error)?;
            let ses = mmc.read_last_session_start().unwrap_or(0) as u64;

            let (scan, fingerprint) = {
                let mut reader = DriveSectorReader { drive: &mut mmc };
                let s = scan_content(&mut reader, ses, &info.tracks, 256);
                let fp = compute_disc_fingerprint(&info, &mut reader, ses);
                (s, fp)
            };

            if only_photo_video
                && matches!(scan.verdict, ContentVerdict::SkipMusic | ContentVerdict::OtherData)
            {
                cli_output::print_content_scan(&scan, &fingerprint);
                println!("Springer dump over pga. --only-photo-video.");
                if eject_on_skip {
                    let _ = mmc.start_stop_unit(true);
                }
                return Ok(());
            }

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

            if resolved_mode.is_raw_cd() {
                let cue_path = cue.unwrap_or_else(|| default_cue_path(&output));
                let bin_name = output
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("disc.bin");
                if let Err(e) = fs::write(&cue_path, generate_cue_sheet(bin_name, &info)) {
                    eprintln!("Advarsel: kunne ikke skrive .cue ({}): {e}", cue_path.display());
                }
            }

            let cfg = EngineConfig {
                drive_path: dev.clone(),
                drive_model: info.inquiry.display_name(),
                disc_profile_name: info.profile.name().to_string(),
                disc_family: info.profile.family(),
                mode: resolved_mode,
                image_path: output.clone(),
                map_path: map_path.clone(),
                fingerprint: fingerprint.clone(),
                session_start_lba: ses,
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
                fast_only: fast,
                stop_after_stale,
                per_sector_speed_sweep: !no_speed_sweep,
                target_ranges: None,
            };

            run_engine_ui(mmc, cfg, sector_map, no_tui)?;

            if !no_report {
                if let Ok(final_map) = SectorMap::load(&map_path, sector_size) {
                    let dmg = analyze_damage(&output, &final_map, ses, sector_size).ok();
                    if let Some(ref d) = dmg {
                        print_damage_summary(d);
                    }
                    let sha = if no_hash {
                        None
                    } else {
                        println!("Beregner SHA-256...");
                        compute_sha256(&output).ok()
                    };
                    let rp = default_report_path(&output);
                    let _ = write_report_file(
                        &rp,
                        &output,
                        &final_map,
                        &format!("{} ({})", info.inquiry.display_name(), info.profile),
                        &fingerprint,
                        dmg.as_ref(),
                        sha.as_deref(),
                    );
                    println!("Rapport gemt: {}", rp.display());
                }
            }

            if mount_after && resolved_mode == ReadMode::Data2048 {
                match mount_iso(&output) {
                    Ok(Some(d)) => {
                        println!("ISO mountet som {d} — åbner Stifinder.");
                        open_in_explorer(&format!("{d}\\"));
                    }
                    Ok(None) => println!("ISO mountet (intet drevbogstav returneret)."),
                    Err(e) => eprintln!("Kunne ikke mounte ISO: {e}"),
                }
            }
            if eject_when_done {
                if let Ok(t) = SptiTransport::open(&dev) {
                    let mut m = MmcDrive::new(t);
                    let _ = m.start_stop_unit(true);
                }
            }
            Ok(())
        }
        Commands::Report {
            image,
            map,
            sector_size,
            session_lba,
            sha256,
        } => {
            let map_path = map.unwrap_or_else(|| default_map_path(&image));
            let smap = SectorMap::load(&map_path, sector_size)
                .with_context(|| format!("Kunne ikke læse mapfile {}", map_path.display()))?;
            let dmg = analyze_damage(&image, &smap, session_lba, sector_size)?;
            print_damage_summary(&dmg);
            let hash = if sha256 {
                println!("Beregner SHA-256...");
                Some(compute_sha256(&image)?)
            } else {
                None
            };
            let rp = default_report_path(&image);
            write_report_file(
                &rp,
                &image,
                &smap,
                &smap.meta.drive_model,
                &smap.meta.fingerprint,
                Some(&dmg),
                hash.as_deref(),
            )?;
            println!("Rapport gemt: {}", rp.display());
            Ok(())
        }
        Commands::Rescue {
            drive,
            image,
            map,
            retries,
            stop_after_stale,
            infinite,
            no_speed_sweep,
            mount_after,
            no_tui,
            sha256,
        } => {
            let map_path = map.unwrap_or_else(|| default_map_path(&image));
            let sector_size = if image
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("bin"))
            {
                2352u64
            } else {
                2048u64
            };
            let smap = SectorMap::load(&map_path, sector_size)
                .with_context(|| format!("Kunne ikke læse mapfile {}", map_path.display()))?;
            let dmg = analyze_damage(&image, &smap, 0, sector_size)?;
            let action = run_file_picker(&image, &dmg)?;
            let PickerAction::Rescue(target_ranges, names) = action else {
                println!("Annulleret — ingen sektorer rørt.");
                return Ok(());
            };

            println!("Kirurgisk redning af {} valgte filer...", names.len());
            let _ = unmount_iso(&image);

            let dev = normalize_drive_path(&drive)?;
            let transport = SptiTransport::open(&dev).map_err(format_open_error)?;
            let mut mmc = MmcDrive::new(transport);
            let info = probe_disc(&mut mmc, None).map_err(format_open_error)?;
            let ses = mmc.read_last_session_start().unwrap_or(0) as u64;
            let resolved_mode = if sector_size == 2352 {
                if info.capabilities.c2_pointers_supported {
                    ReadMode::RawCd2352C2
                } else {
                    ReadMode::RawCd2352
                }
            } else {
                ReadMode::Data2048
            };

            let cfg = EngineConfig {
                drive_path: dev,
                drive_model: info.inquiry.display_name(),
                disc_profile_name: info.profile.name().to_string(),
                disc_family: info.profile.family(),
                mode: resolved_mode,
                image_path: image.clone(),
                map_path: map_path.clone(),
                fingerprint: smap.meta.fingerprint.clone(),
                session_start_lba: ses,
                chunk_sectors: 4,
                skip_sectors: 16,
                max_skip_sectors: 256,
                retries,
                infinite,
                reseek_distance: 20_000,
                c2_votes: 5,
                salvage_raw: false,
                initial_speed_mult: Some(4),
                capacity_is_estimated: info.capacity_is_estimated,
                tune_error_recovery: true,
                fast_only: false,
                stop_after_stale,
                per_sector_speed_sweep: !no_speed_sweep,
                target_ranges: Some(target_ranges),
            };
            run_engine_ui(mmc, cfg, smap, no_tui)?;

            if let Ok(final_map) = SectorMap::load(&map_path, sector_size) {
                let updated = analyze_damage(&image, &final_map, ses, sector_size).ok();
                if let Some(ref d) = updated {
                    print_damage_summary(d);
                }
                let hash = if sha256 {
                    compute_sha256(&image).ok()
                } else {
                    None
                };
                let rp = default_report_path(&image);
                let _ = write_report_file(
                    &rp,
                    &image,
                    &final_map,
                    &format!("{} ({})", info.inquiry.display_name(), info.profile),
                    &final_map.meta.fingerprint,
                    updated.as_ref(),
                    hash.as_deref(),
                );
            }
            if mount_after && sector_size == 2048 {
                if let Ok(Some(d)) = mount_iso(&image) {
                    println!("ISO gen-mountet som {d}.");
                    open_in_explorer(&format!("{d}\\"));
                }
            }
            Ok(())
        }
        Commands::Batch {
            drive,
            out_dir,
            all_discs,
            skip_unknown,
            fast,
            retries,
            stop_after_stale,
            chunk,
            skip,
            max_skip,
            reseek_distance,
            c2_votes,
            speed,
            salvage_raw,
            no_tune,
            no_tui,
            no_hash,
        } => run_batch(BatchOptions {
            drive,
            out_dir,
            only_photo_video: !all_discs,
            include_unknown: !skip_unknown,
            fast_only: fast,
            retries,
            stop_after_stale: Some(stop_after_stale),
            chunk,
            skip,
            max_skip,
            reseek_distance,
            c2_votes,
            speed,
            salvage_raw,
            no_tune,
            no_tui,
            no_hash,
        }),
    }
}
