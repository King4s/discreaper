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
        label: "🎬 Konvertér DVD → Cloud MP4".into(),
        cli_hint: format!("discreaper to-mp4 {img_q} -o D:\\Film"),
    };
    let act_extract = SuggestedAction {
        kind: ActionKind::ExtractMedia,
        label: "📂 Udpak foto/video/kryp".into(),
        cli_hint: format!("discreaper extract {img_q} -o D:\\Reddede"),
    };
    let act_rescue = SuggestedAction {
        kind: ActionKind::OpenFilesRescue,
        label: "⚡ Vælg & red ramte filer".into(),
        cli_hint: format!("discreaper rescue {drive} {img_q} --retries 15 --stop-after-stale 3"),
    };
    let act_mount = SuggestedAction {
        kind: ActionKind::MountExplorer,
        label: "🔍 Mount & åbn i Stifinder".into(),
        cli_hint: format!("Mount-DiskImage -ImagePath {img_q}"),
    };
    let act_hammer = SuggestedAction {
        kind: ActionKind::RunFullHammer,
        label: "🔨 Kør fuld Trim/Scrape/Hammer".into(),
        cli_hint: format!("discreaper dump {drive} -o {img_q} --retries 15 --stop-after-stale 3"),
    };
    let act_carve = SuggestedAction {
        kind: ActionKind::OpenCarver,
        label: "🕵 Kør File Carver".into(),
        cli_hint: format!("discreaper carve {img_q} -o D:\\Carved"),
    };
    let act_merge = SuggestedAction {
        kind: ActionKind::OpenMerge,
        label: "🔀 Flet med andet drev".into(),
        cli_hint: format!("discreaper merge {img_q} dump_drev2.iso -o master.iso"),
    };
    let act_html = SuggestedAction {
        kind: ActionKind::OpenHtmlReport,
        label: "🌐 Åbn HTML-rapport".into(),
        cli_hint: format!("discreaper report {img_q} --html --sha256"),
    };
    let act_eject = SuggestedAction {
        kind: ActionKind::EjectNextDisc,
        label: "⏏ Eject & næste skive".into(),
        cli_hint: "Indsæt næste skive og kør probe/dump".into(),
    };

    let (tone, headline, mut explanation, mut actions) = if remaining == 0 && has_files {
        (
            AdviceTone::Ok,
            "✓ 100% reddet! Alle sektorer er intakte.".into(),
            "Hele skiven blev læst fejlfrit. Udpak billeder/videoer/krypterede filer eller gennemse ISO'en i Stifinder.".into(),
            vec![act_extract, act_mount, act_html, act_eject],
        )
    } else if remaining == 0 && !has_files {
        (
            AdviceTone::Info,
            "✓ 100% aflæst, men intet normalt filsystem fundet.".into(),
            "Alle sektorer er læst, men ISO 9660/UDF kunne ikke aflæses (evt. rå/krypteret disk eller specielt format). Prøv File Carver for at finde skjulte foto/video-signaturer.".into(),
            vec![act_carve, act_html, act_eject],
        )
    } else if fast_only && (stats.non_trimmed > 0 || stats.untried > 0) {
        if has_files && damaged_important == 0 {
            (
                AdviceTone::Ok,
                "✓ Hurtig dump færdig — INGEN vigtige filer ramt!".into(),
                format!(
                    "{} sektorer blev sprunget over, men de rammer ikke nogen billeder, videoer, krypterede filer eller arkiver. Du kan trygt udpakke nu og spare tiden!",
                    stats.non_trimmed + stats.untried
                ),
                vec![act_extract, act_mount, act_html, act_eject],
            )
        } else if has_files && damaged_important > 0 {
            (
                AdviceTone::Warn,
                format!(
                    "⚡ Hurtig dump færdig — {damaged_important} vigtige filer ramt af ridser."
                ),
                "Defekte områder blev sprunget over. Start med at kigge i [Filer & Rescue] (eller mount i Stifinder), markér præcis de filer der betyder noget, og kør kirurgisk Hammer kun på dem.".into(),
                vec![act_rescue, act_mount, act_hammer, act_extract],
            )
        } else {
            (
                AdviceTone::Warn,
                "⚠ Hurtig dump færdig — filsystem-header ligger i et ridset område.".into(),
                "ISO/UDF kunne ikke læses endnu. Kør fuld Trim/Scrape/Hammer for at redde starten af skiven — eller kør File Carver direkte på det, der allerede er læst.".into(),
                vec![act_hammer, act_carve],
            )
        }
    } else if has_files && damaged_important == 0 {
        (
            AdviceTone::Ok,
            format!(
                "✓ Færdig! {} dårlige sektorer, men 0 billeder/video/krypto ramt.",
                stats.bad
            ),
            "Alle vigtige filer er 100% intakte (fejlene ligger kun i tom plads eller uvigtige filer). Udpak og gå videre til næste skive!".into(),
            vec![act_extract, act_mount, act_html, act_eject],
        )
    } else if has_files && damaged_important > 0 {
        (
            AdviceTone::Warn,
            format!(
                "⚠ {} dårlige sektorer tilbage — rammer {damaged_important} vigtige filer.",
                stats.bad
            ),
            "Tip: (1) Prøv kirurgisk redning på kun de valgte filer, (2) puds skiven forsigtigt / skift til et andet optisk drev og flet med Merge, eller (3) udpak delvist reddede filer nu (JPG/video kan ofte stadig åbnes!).".into(),
            vec![act_rescue, act_extract, act_merge, act_carve],
        )
    } else {
        (
            AdviceTone::Warn,
            format!(
                "⚠ {} dårlige sektorer tilbage — intet filsystem fundet.",
                stats.bad
            ),
            "Kør File Carver for at hente JPEG/PNG/MP4/AVI direkte fra rå sektorer, eller prøv et andet drev og flet med Merge.".into(),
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
            " DVD-Video/VCD opdaget — kan konverteres direkte til Cloud-klar H.264 MP4!",
        );
    }

    if css_alerts > 0 {
        explanation.push_str(&format!(
            " Bemærk: {css_alerts} CSS-beskyttede sektorer (kommerciel købe-DVD) blev registreret."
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
    println!("\n=== Forslag til næste skridt ===");
    println!("{}", advice.headline);
    println!("{}", advice.explanation);
    if !advice.actions.is_empty() {
        println!("\nAnbefalede handlinger:");
        for (i, a) in advice.actions.iter().enumerate() {
            println!("  {}. {}  →  {}", i + 1, a.label, a.cli_hint);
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
