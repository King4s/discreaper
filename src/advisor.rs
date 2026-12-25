use std::path::Path;

use crate::mapfile::MapStats;
use crate::report::DamageReport;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionKind {
    ConvertDvdMp4,
    ExtractMedia,
    OpenFilesRescue,
    MountExplorer,
    RunFullHammer,
    OpenCarver,
    OpenMerge,
    OpenHtmlReport,
    EjectNextDisc,
}

#[derive(Debug, Clone)]
pub struct SuggestedAction {
    pub kind: ActionKind,
    pub label: String,
    pub cli_hint: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdviceTone {
    Ok,
    Info,
    Warn,
}

#[derive(Debug, Clone)]
pub struct NextStepAdvice {
    pub tone: AdviceTone,
    pub headline: String,
    pub explanation: String,
    pub actions: Vec<SuggestedAction>,
}

/// Evaluates a finished dump/rescue and produces concrete, prioritized next-step suggestions.
pub fn build_advice(
    stats: MapStats,
    damage: Option<&DamageReport>,
    fast_only: bool,
    css_alerts: u64,
    drive: &str,
    image_path: &Path,
) -> NextStepAdvice {
    let img = image_path.display().to_string();
    let img_q = format!("\"{img}\"");
    let has_files = damage.is_some_and(|d| !d.files.is_empty());
    let damaged_important = damage
        .map(|d| d.damaged_photos + d.damaged_videos + d.damaged_encrypted + d.damaged_archives)
        .unwrap_or(0);
    let remaining = stats.remaining_for_recovery();

    let is_video_disc = damage.is_some_and(|d| d.scan.is_dvd_video || d.scan.is_vcd_svcd);
    let act_dvd_mp4 = SuggestedAction {
        kind: ActionKind::ConvertDvdMp4,
        label: "Convert DVD -> Cloud MP4".into(),
        cli_hint: format!("discreaper to-mp4 {img_q} -o D:\\Movies"),
    };
    let act_extract = SuggestedAction {
        kind: ActionKind::ExtractMedia,
        label: "Extract media & encrypted".into(),
        cli_hint: format!("discreaper extract {img_q} -o D:\\Extracted"),
    };
    let act_rescue = SuggestedAction {
        kind: ActionKind::OpenFilesRescue,
        label: "Pick & rescue damaged files".into(),
        cli_hint: format!("discreaper rescue {drive} {img_q} --retries 15 --stop-after-stale 3"),
    };
    let fm_name = crate::platform::file_manager_name();
    let mount_hint = if cfg!(windows) {
        format!("Mount-DiskImage -ImagePath {img_q}")
    } else if cfg!(target_os = "macos") {
        format!("hdiutil attach -readonly {img_q}")
    } else {
        format!("udisksctl loop-setup -r -f {img_q}")
    };
    let act_mount = SuggestedAction {
        kind: ActionKind::MountExplorer,
        label: format!("Mount & open in {fm_name}"),
        cli_hint: mount_hint,
    };
    let act_hammer = SuggestedAction {
        kind: ActionKind::RunFullHammer,
        label: "Run full Trim/Scrape/Hammer".into(),
        cli_hint: format!("discreaper dump {drive} -o {img_q} --retries 15 --stop-after-stale 3"),
    };
    let act_carve = SuggestedAction {
        kind: ActionKind::OpenCarver,
        label: "Run File Carver".into(),
        cli_hint: format!("discreaper carve {img_q} -o D:\\Carved"),
    };
    let act_merge = SuggestedAction {
        kind: ActionKind::OpenMerge,
        label: "Merge with another drive".into(),
        cli_hint: format!("discreaper merge {img_q} dump_drive2.iso -o master.iso"),
    };
    let act_html = SuggestedAction {
        kind: ActionKind::OpenHtmlReport,
        label: "Open HTML Report".into(),
        cli_hint: format!("discreaper report {img_q} --html --sha256"),
    };
    let act_eject = SuggestedAction {
        kind: ActionKind::EjectNextDisc,
        label: "Eject & next disc".into(),
        cli_hint: "Insert the next disc and run probe/dump".into(),
    };

    let (tone, headline, mut explanation, mut actions) = if remaining == 0 && has_files {
        (
            AdviceTone::Ok,
            "100% recovered! All sectors are intact.".into(),
            format!("The entire disc was read cleanly. Extract photos/videos/encrypted files or browse the ISO in {fm_name}."),
            vec![act_extract, act_mount, act_html, act_eject],
        )
    } else if remaining == 0 && !has_files {
        (
            AdviceTone::Info,
            "100% read, but no standard filesystem found.".into(),
            "All sectors were read, but ISO 9660/UDF could not be parsed (possibly raw/encrypted disc or proprietary format). Try File Carver to locate hidden photo/video signatures.".into(),
            vec![act_carve, act_html, act_eject],
        )
    } else if fast_only && (stats.non_trimmed > 0 || stats.untried > 0) {
        if has_files && damaged_important == 0 {
            (
                AdviceTone::Ok,
                "Fast dump complete - NO important files affected!".into(),
                format!(
                    "{} sectors were skipped, but none overlap any photos, videos, encrypted files, or archives. You can safely extract now and save time!",
                    stats.non_trimmed + stats.untried
                ),
                vec![act_extract, act_mount, act_html, act_eject],
            )
        } else if has_files && damaged_important > 0 {
            (
                AdviceTone::Warn,
                format!(
                    "Fast dump complete - {damaged_important} important files affected by scratches."
                ),
                format!("Damaged areas were skipped. Open [Files & Rescue] (or mount in {fm_name}), select only the files you care about, and run surgical Hammer on those sectors."),
                vec![act_rescue, act_mount, act_hammer, act_extract],
            )
        } else {
            (
                AdviceTone::Warn,
                "Fast dump complete - filesystem header lies in a scratched area.".into(),
                "ISO/UDF could not be parsed yet. Run full Trim/Scrape/Hammer to recover the start of the disc, or run File Carver directly on the data already read.".into(),
                vec![act_hammer, act_carve],
            )
        }
    } else if has_files && damaged_important == 0 {
        (
            AdviceTone::Ok,
            format!(
                "Done! {} bad sectors, but 0 photos/videos/encrypted files affected.",
                stats.bad
            ),
            "All important files are 100% intact (errors are only in empty space or non-media files). Extract and move on to the next disc!".into(),
            vec![act_extract, act_mount, act_html, act_eject],
        )
    } else if has_files && damaged_important > 0 {
        (
            AdviceTone::Warn,
            format!(
                "{} bad sectors remaining - affecting {damaged_important} important files.",
                stats.bad
            ),
            "Tips: (1) Try surgical rescue on selected files only, (2) gently clean the disc / switch to another optical drive and use Merge, or (3) extract partial files now (JPEGs/videos often still open!).".into(),
            vec![act_rescue, act_extract, act_merge, act_carve],
        )
    } else {
        (
            AdviceTone::Warn,
            format!(
                "{} bad sectors remaining - no filesystem found.",
                stats.bad
            ),
            "Run File Carver to recover JPEG/PNG/MP4/AVI directly from raw sectors, or try another drive and combine dumps with Merge.".into(),
            vec![act_carve, act_merge, act_hammer],
        )
    };

    if is_video_disc {
        let insert_at = if matches!(
            actions.first().map(|a| a.kind),
            Some(ActionKind::OpenFilesRescue)
        ) {
            1
        } else {
            0
        };
        actions.insert(insert_at, act_dvd_mp4);
        explanation.push_str(
            " DVD-Video/VCD detected - can be converted directly to Cloud-ready H.264 MP4!",
        );
    }

    if css_alerts > 0 {
        explanation.push_str(&format!(
            " Note: {css_alerts} CSS-protected sectors (commercial DVD) were detected."
        ));
    }

    NextStepAdvice {
        tone,
        headline,
        explanation,
        actions,
    }
}

/// Prints clear next-step suggestions and copy-pasteable commands in the CLI.
pub fn print_cli_advice(advice: &NextStepAdvice) {
    println!("\n=== Suggested Next Steps ===");
    println!("{}", advice.headline);
    println!("{}", advice.explanation);
    if !advice.actions.is_empty() {
        println!("\nRecommended actions:");
        for (i, a) in advice.actions.iter().enumerate() {
            println!("  {}. {}  ->  {}", i + 1, a.label, a.cli_hint);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs_probe::{ContentScan, DiscFile, FileCategory};
    use crate::mapfile::{SectorMap, SectorState};
    use crate::report::evaluate_damage;

    #[test]
    fn perfect_dump_suggests_extract_and_mount() {
        let mut map = SectorMap::new(100, 2048);
        map.set_range(0, 100, SectorState::Finished);
        let scan = ContentScan {
            files: vec![DiscFile {
                path: "IMG_1.JPG".into(),
                size_bytes: 2048,
                extents: vec![(10, 1)],
                category: FileCategory::Photo,
                timestamp: None,
            }],
            photo_count: 1,
            ..Default::default()
        };
        let dmg = evaluate_damage(scan, &map);
        let adv = build_advice(map.stats(), Some(&dmg), false, 0, "E:", Path::new("ok.iso"));
        assert_eq!(adv.tone, AdviceTone::Ok);
        assert_eq!(adv.actions[0].kind, ActionKind::ExtractMedia);
    }

    #[test]
    fn fast_dump_with_damaged_photo_suggests_rescue_picker() {
        let mut map = SectorMap::new(100, 2048);
        map.set_range(0, 100, SectorState::Finished);
        map.set_range(20, 8, SectorState::NonTrimmed);
        let scan = ContentScan {
            files: vec![DiscFile {
                path: "FAM.JPG".into(),
                size_bytes: 4096,
                extents: vec![(20, 2)],
                category: FileCategory::Photo,
                timestamp: None,
            }],
            photo_count: 1,
            ..Default::default()
        };
        let dmg = evaluate_damage(scan, &map);
        let adv = build_advice(map.stats(), Some(&dmg), true, 0, "E:", Path::new("fast.iso"));
        assert_eq!(adv.tone, AdviceTone::Warn);
        assert_eq!(adv.actions[0].kind, ActionKind::OpenFilesRescue);
    }

    #[test]
    fn fast_dump_with_unharmed_photos_says_skip_hammer() {
        let mut map = SectorMap::new(100, 2048);
        map.set_range(0, 100, SectorState::Finished);
        map.set_range(80, 8, SectorState::NonTrimmed);
        let scan = ContentScan {
            files: vec![DiscFile {
                path: "FAM.JPG".into(),
                size_bytes: 4096,
                extents: vec![(10, 2)],
                category: FileCategory::Photo,
                timestamp: None,
            }],
            photo_count: 1,
            ..Default::default()
        };
        let dmg = evaluate_damage(scan, &map);
        let adv = build_advice(map.stats(), Some(&dmg), true, 0, "E:", Path::new("fast.iso"));
        assert_eq!(adv.tone, AdviceTone::Ok);
        assert_eq!(adv.actions[0].kind, ActionKind::ExtractMedia);
    }

    #[test]
    fn unreadable_fs_suggests_carver() {
        let mut map = SectorMap::new(100, 2048);
        map.set_range(0, 100, SectorState::Finished);
        let adv = build_advice(map.stats(), None, false, 0, "E:", Path::new("raw.iso"));
        assert_eq!(adv.tone, AdviceTone::Info);
        assert_eq!(adv.actions[0].kind, ActionKind::OpenCarver);
    }

    #[test]
    fn dvd_video_dump_promotes_convert_mp4() {
        let mut map = SectorMap::new(100, 2048);
        map.set_range(0, 100, SectorState::Finished);
        let scan = ContentScan {
            is_dvd_video: true,
            files: vec![DiscFile {
                path: "VIDEO_TS/VTS_01_1.VOB".into(),
                size_bytes: 4096,
                extents: vec![(10, 2)],
                category: FileCategory::Video,
                timestamp: None,
            }],
            video_count: 1,
            ..Default::default()
        };
        let dmg = evaluate_damage(scan, &map);
        let adv = build_advice(map.stats(), Some(&dmg), false, 0, "E:", Path::new("dvd.iso"));
        assert_eq!(adv.actions[0].kind, ActionKind::ConvertDvdMp4);
    }
}
