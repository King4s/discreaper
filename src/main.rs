mod advisor;
mod batch;
mod carver;
mod cd_ecc;
mod cli_output;
mod commands;
mod config;
mod date_detect;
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
mod platform;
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
use crate::scsi::enumerate_optical_drives;

#[derive(Parser)]
#[command(
    name = "discreaper",
    version,
    about = "Cross-platform raw SCSI direct-read CD/DVD recovery lab (Windows SPTI, Linux SG_IO, macOS IOKit)"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Launch the graphical Dark/Retro Hardware-Lab GUI (default when run with no args)
    Gui,

    /// List detected optical drives on the system
    List,

    /// Inspect a disc via raw SCSI (profile, C2, Media ID/ATIP/ADIP, TOC, media/crypto scan)
    Probe {
        /// Optical drive path (e.g. E:, /dev/sr0, /dev/rdisk2, or optical0)
        drive: String,
        /// Override sector count when TOC is damaged
        #[arg(long)]
        sectors: Option<u64>,
        /// Skip quick ISO/UDF content scan
        #[arg(long)]
        no_scan: bool,
        /// Print discovered file list (up to 100 entries) without mounting
        #[arg(long)]
        list_files: bool,
        /// Check if this disc fingerprint already exists in the given folder
        #[arg(long)]
        check_dir: Option<PathBuf>,
    },

    /// Dump a CD/DVD with the multi-phase rescue engine, mapfile resume, and live TUI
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
        /// Start from outer edge inward (useful for disc-rot)
        #[arg(long)]
        outer_first: bool,
        /// Thermal cooldown pause (seconds) after 12 consecutive errors (0 = disabled)
        #[arg(long, default_value_t = 15)]
        cooldown_secs: u64,
        /// Fast dump: skip bad areas and run Copy phase only (+ priority metadata)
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

    /// Analyze an existing .iso/.bin + .map and list affected files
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
        /// Generate interactive HTML report with circular disc platter map
        #[arg(long)]
        html: bool,
    },

    /// Open interactive file picker (mount/Explorer) and surgically Hammer selected files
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

    /// Forensic file carver: recover photos/videos from raw sectors even with a dead filesystem
    Carve {
        image: PathBuf,
        #[arg(short, long)]
        out_dir: PathBuf,
        #[arg(long)]
        map: Option<PathBuf>,
        #[arg(long, default_value_t = 2048)]
        sector_size: u64,
    },

    /// Fault-tolerant file extraction directly from ISO/BIN (into intact/ and partial/)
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
        /// Extract all file types (default: photos, videos, encrypted, and archives)
        #[arg(long)]
        all_files: bool,
        /// Skip damaged files
        #[arg(long)]
        only_intact: bool,
    },

    /// Merge multiple .iso/.bin dumps from different drives into a single master ISO
    Merge {
        /// At least 2 image files (.map is loaded automatically as <image>.map)
        #[arg(required = true)]
        images: Vec<PathBuf>,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long, default_value_t = 2048)]
        sector_size: u64,
    },

    /// Convert DVD-Video (.iso/.bin/VIDEO_TS) or VCD to cloud-ready H.264 MP4 or lossless MKV
    ToMp4 {
        /// DVD image (.iso/.bin) or VIDEO_TS folder
        input: PathBuf,
        /// Output directory for converted videos
        #[arg(short, long)]
        output_dir: PathBuf,
        /// Encoding preset
        #[arg(long, value_enum, default_value_t = CliPreset::CloudMp4)]
        preset: CliPreset,
        /// H.264 quality CRF (16=archival, 18=default, 23=compact)
        #[arg(long, default_value_t = 18)]
        crf: u8,
        /// Include DVD menus (VIDEO_TS.VOB / VTS_XX_0.VOB)
        #[arg(long)]
        include_menus: bool,
        /// Set explicit creation_time date (e.g. 2009-08-10; blank = use disc date)
        #[arg(long)]
        date: Option<String>,
    },

    /// Auto-detect and stamp historical dates on videos (creation_time) and images (EXIF + file date)
    SetDate {
        /// File or directory (e.g. D:\Restore)
        path: PathBuf,
        /// Manual date override (e.g. 2009-08-10). Omit to AUTO-DETECT dates automatically!
        #[arg(short, long)]
        date: Option<String>,
        /// Optional optical drive (e.g. E:) or .iso/.bin file to read the original disc date from
        #[arg(long)]
        from_disc: Option<String>,
        /// Overwrite existing EXIF dates on JPEGs
        #[arg(long)]
        overwrite_exif: bool,
    },

    /// Stack/batch mode: feed discs one by one (auto-skip music, auto-resume, auto-eject)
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
            from_disc,
            overwrite_exif,
        } => cmd_set_date(path, date, from_disc, overwrite_exif),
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
