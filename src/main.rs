mod advisor;
mod batch;
mod carver;
mod cd_ecc;
mod cli_output;
mod commands;
mod config;
mod disc;
mod dvd_convert;
mod engine;
mod extract;
mod fs_probe;
mod gui;
mod html_report;
mod mapfile;
mod merge;
mod picker;
mod report;
mod scsi;
mod sys_win;
mod timestamp;
mod tui;

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};

use crate::batch::{run_batch, BatchOptions};
use crate::commands::{
    cmd_carve, cmd_dump, cmd_extract, cmd_merge, cmd_probe, cmd_report, cmd_rescue, cmd_set_date,
    cmd_to_mp4, DumpArgs,
};
use crate::disc::RequestedMode;
use crate::dvd_convert::VideoPreset;
use crate::scsi::spti::enumerate_optical_drives;

#[derive(Parser)]
#[command(
    name = "discreaper",
    version,
    about = "Hardcore Windows raw SCSI/SPTI direkte CD/DVD-læser og redningsværktøj"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Start den grafiske Retro Hardware-Lab GUI (også standard uden argumenter)
    Gui,

    /// Vis fundne optiske drev på systemet
    List,

    /// Undersøg skiven via rå SCSI (profil, C2, Media ID/ATIP/ADIP, TOC, billeder/video/musik)
    Probe {
        /// Drevbogstav eller enhedssti (fx E: eller \\.\E:)
        drive: String,
        /// Overstyr sektorantal ved ødelagt TOC
        #[arg(long)]
        sectors: Option<u64>,
        /// Spring hurtig ISO/UDF indholds-scanning over
        #[arg(long)]
        no_scan: bool,
        /// Vis fil-liste (op til 100 filer) direkte uden at mounte
        #[arg(long)]
        list_files: bool,
        /// Tjek om skiven allerede er dumpet i denne mappe (via fingerprint)
        #[arg(long)]
        check_dir: Option<PathBuf>,
    },

    /// Dump en CD/DVD med multi-fase redningsmotor, mapfile-resume og live TUI
    Dump {
        drive: String,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        map: Option<PathBuf>,
        #[arg(long, value_enum, default_value_t = CliMode::Auto)]
        mode: CliMode,
        #[arg(long, default_value_t = 16)]
        chunk: u32,
        #[arg(long, default_value_t = 64)]
        skip: u64,
        #[arg(long, default_value_t = 4096)]
        max_skip: u64,
        #[arg(long, default_value_t = 10)]
        retries: u32,
        #[arg(long)]
        infinite: bool,
        #[arg(long)]
        stop_after_stale: Option<u32>,
        #[arg(long)]
        no_speed_sweep: bool,
        /// Start udefra og arbejd indad (godt mod disc-rot i yderkanten)
        #[arg(long)]
        outer_first: bool,
        /// Termisk kølepause (sek) efter 12 fejl i træk (0 = fra)
        #[arg(long, default_value_t = 15)]
        cooldown_secs: u64,
        /// Hurtig dump: spring defekte steder over og kør kun Copy (+ metadata)
        #[arg(long)]
        fast: bool,
        #[arg(long)]
        only_photo_video: bool,
        #[arg(long)]
        eject_on_skip: bool,
        #[arg(long)]
        eject_when_done: bool,
        #[arg(long)]
        mount_after: bool,
        #[arg(long, default_value_t = 20_000)]
        reseek_distance: u64,
        #[arg(long, default_value_t = 5)]
        c2_votes: usize,
        #[arg(long)]
        speed: Option<u16>,
        #[arg(long)]
        sectors: Option<u64>,
        #[arg(long)]
        salvage_raw: bool,
        #[arg(long)]
        no_tune: bool,
        #[arg(long)]
        no_tui: bool,
        #[arg(long)]
        no_report: bool,
        #[arg(long)]
        no_hash: bool,
        #[arg(long)]
        cue: Option<PathBuf>,
    },

    /// Analyser en eksisterende .iso/.bin + .map og vis hvilke filer der er ramt
    Report {
        image: PathBuf,
        #[arg(long)]
        map: Option<PathBuf>,
        #[arg(long, default_value_t = 2048)]
        sector_size: u64,
        #[arg(long, default_value_t = 0)]
        session_lba: u64,
        #[arg(long)]
        sha256: bool,
        /// Generer interaktiv visuel HTML-rapport med cirkulært CD/DVD-skivekort
        #[arg(long)]
        html: bool,
    },

    /// Åbn filvælger (mount/Stifinder) og kør kirurgisk Hammer på valgte filer
    Rescue {
        drive: String,
        image: PathBuf,
        #[arg(long)]
        map: Option<PathBuf>,
        #[arg(long, default_value_t = 15)]
        retries: u32,
        #[arg(long)]
        stop_after_stale: Option<u32>,
        #[arg(long)]
        infinite: bool,
        #[arg(long)]
        no_speed_sweep: bool,
        #[arg(long, default_value_t = 15)]
        cooldown_secs: u64,
        #[arg(long)]
        mount_after: bool,
        #[arg(long)]
        no_tui: bool,
        #[arg(long)]
        sha256: bool,
    },

    /// Forensic file carver: red foto/video fra rå sektorer selv med 100% dødt filsystem
    Carve {
        image: PathBuf,
        #[arg(short, long)]
        out_dir: PathBuf,
        #[arg(long)]
        map: Option<PathBuf>,
        #[arg(long, default_value_t = 2048)]
        sector_size: u64,
    },

    /// Fejl-tolerant fil-udpakning direkte fra ISO/BIN (intakte/ og delvist_reddede/)
    Extract {
        image: PathBuf,
        #[arg(short, long)]
        out_dir: PathBuf,
        #[arg(long)]
        map: Option<PathBuf>,
        #[arg(long, default_value_t = 2048)]
        sector_size: u64,
        #[arg(long, default_value_t = 0)]
        session_lba: u64,
        /// Udpak alle filtyper (standard: kun billeder & video)
        #[arg(long)]
        all_files: bool,
        /// Spring beskadigede filer over
        #[arg(long)]
        only_intact: bool,
    },

    /// Flet flere .iso/.bin dumps fra forskellige drev til én master-ISO
    Merge {
        /// Mindst 2 image-filer (.map findes automatisk som <image>.map)
        #[arg(required = true)]
        images: Vec<PathBuf>,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long, default_value_t = 2048)]
        sector_size: u64,
    },

    /// Konvertér DVD-Video (.iso/.bin/VIDEO_TS) eller VCD til Cloud-klar H.264 MP4 / tabsfri MKV
    ToMp4 {
        /// DVD-image (.iso/.bin) eller VIDEO_TS-mappe
        input: PathBuf,
        /// Output-mappe til de konverterede filmfiler
        #[arg(short, long)]
        output_dir: PathBuf,
        /// Format/preset
        #[arg(long, value_enum, default_value_t = CliPreset::CloudMp4)]
        preset: CliPreset,
        /// H.264 kvalitet CRF (16=arkiv, 18=standard, 23=kompakt)
        #[arg(long, default_value_t = 18)]
        crf: u8,
        /// Inkludér DVD-menuer (VIDEO_TS.VOB / VTS_XX_0.VOB)
        #[arg(long)]
        include_menus: bool,
        /// Sæt bestemt dato i MP4 creation_time (fx 2009-08-10; blank = brug skivens dato)
        #[arg(long)]
        date: Option<String>,
    },

    /// Datomærk eksisterende videoer (MP4/MOV/MKV creation_time) og billeder (EXIF + fildato)
    SetDate {
        /// Fil eller mappe (fx D:\Restore)
        path: PathBuf,
        /// Dato/tid (fx 2009-08-10 eller "2009-08-10 14:30")
        #[arg(short, long)]
        date: String,
        /// Overskriv også eksisterende EXIF-dato på billeder
        #[arg(long)]
        overwrite_exif: bool,
    },

    /// Stak-mode: smid skiver i én efter én (auto-skip musik, auto-resume, auto-eject)
    Batch {
        drive: String,
        #[arg(long)]
        out_dir: PathBuf,
        #[arg(long)]
        all_discs: bool,
        #[arg(long)]
        skip_unknown: bool,
        #[arg(long)]
        fast: bool,
        #[arg(long, default_value_t = 10)]
        retries: u32,
        #[arg(long, default_value_t = 3)]
        stop_after_stale: u32,
        #[arg(long, default_value_t = 16)]
        chunk: u32,
        #[arg(long, default_value_t = 64)]
        skip: u64,
        #[arg(long, default_value_t = 4096)]
        max_skip: u64,
        #[arg(long, default_value_t = 20_000)]
        reseek_distance: u64,
        #[arg(long, default_value_t = 5)]
        c2_votes: usize,
        #[arg(long)]
        speed: Option<u16>,
        #[arg(long)]
        salvage_raw: bool,
        #[arg(long)]
        no_tune: bool,
        #[arg(long)]
        no_tui: bool,
        #[arg(long)]
        no_hash: bool,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliPreset {
    CloudMp4,
    Smooth50,
    LosslessMkv,
}

impl From<CliPreset> for VideoPreset {
    fn from(p: CliPreset) -> Self {
        match p {
            CliPreset::CloudMp4 => Self::CloudMp4,
            CliPreset::Smooth50 => Self::Smooth50Mp4,
            CliPreset::LosslessMkv => Self::LosslessMkv,
        }
    }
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

fn main() -> Result<()> {
    let cli = Cli::parse();

    let Some(command) = cli.command else {
        return gui::launch_gui();
    };

    match command {
        Commands::Gui => gui::launch_gui(),
        Commands::List => {
            cli_output::print_drive_list(&enumerate_optical_drives());
            Ok(())
        }
        Commands::Probe {
            drive,
            sectors,
            no_scan,
            list_files,
            check_dir,
        } => cmd_probe(drive, sectors, no_scan, list_files, check_dir),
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
            outer_first,
            cooldown_secs,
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
        } => cmd_dump(DumpArgs {
            drive,
            output,
            map,
            mode: mode.into(),
            chunk,
            skip,
            max_skip,
            retries,
            infinite,
            stop_after_stale,
            no_speed_sweep,
            outer_first,
            cooldown_secs,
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
        }),
        Commands::Report {
            image,
            map,
            sector_size,
            session_lba,
            sha256,
            html,
        } => cmd_report(image, map, sector_size, session_lba, sha256, html),
        Commands::Rescue {
            drive,
            image,
            map,
            retries,
            stop_after_stale,
            infinite,
            no_speed_sweep,
            cooldown_secs,
            mount_after,
            no_tui,
            sha256,
        } => cmd_rescue(
            drive,
            image,
            map,
            retries,
            stop_after_stale,
            infinite,
            no_speed_sweep,
            cooldown_secs,
            mount_after,
            no_tui,
            sha256,
        ),
        Commands::Carve {
            image,
            out_dir,
            map,
            sector_size,
        } => cmd_carve(image, out_dir, map, sector_size),
        Commands::Extract {
            image,
            out_dir,
            map,
            sector_size,
            session_lba,
            all_files,
            only_intact,
        } => cmd_extract(
            image,
            out_dir,
            map,
            sector_size,
            session_lba,
            all_files,
            only_intact,
        ),
        Commands::Merge {
            images,
            output,
            sector_size,
        } => cmd_merge(images, output, sector_size),
        Commands::ToMp4 {
            input,
            output_dir,
            preset,
            crf,
            include_menus,
            date,
        } => cmd_to_mp4(input, output_dir, preset.into(), crf, include_menus, date),
        Commands::SetDate {
            path,
            date,
            overwrite_exif,
        } => cmd_set_date(path, date, overwrite_exif),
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
