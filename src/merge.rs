use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};

use crate::mapfile::{SectorMap, SectorState};

#[derive(Debug, Clone)]
pub struct MergeSummary {
    pub total_sectors: u64,
    pub before_first_good: u64,
    pub merged_good: u64,
    pub gained_sectors: u64,
    pub remaining_bad: u64,
}

/// Merges multiple `.iso`/`.bin` + `.map` dumps of the SAME disc (e.g. from different drives)
/// into a single master image, taking every `Finished ('+')` sector from the first clean source.
pub fn merge_images(
    inputs: &[(PathBuf, PathBuf)],
    out_image: &Path,
    out_map: &Path,
    sector_size: u64,
) -> Result<MergeSummary> {
    if inputs.len() < 2 {
        return Err(anyhow!("Merge requires at least 2 input images."));
    }

    let mut maps = Vec::with_capacity(inputs.len());
    let mut files = Vec::with_capacity(inputs.len());
    let mut max_total = 0u64;

    for (img_path, map_path) in inputs {
        let m = SectorMap::load(map_path, sector_size)
            .with_context(|| format!("Could not read mapfile {}", map_path.display()))?;
        max_total = max_total.max(m.total_sectors());
        let f = File::open(img_path)
            .with_context(|| format!("Could not open image {}", img_path.display()))?;
        maps.push(m);
        files.push(f);
    }

    let before_first_good = maps[0].stats().finished;
    let mut merged = SectorMap::new(max_total, sector_size);
    merged.meta.fingerprint = maps
        .iter()
        .find(|m| !m.meta.fingerprint.is_empty())
        .map(|m| m.meta.fingerprint.clone())
        .unwrap_or_default();
    merged.meta.mode = maps[0].meta.mode.clone();

    if let Some(parent) = out_image.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let mut dst = File::create(out_image)?;
    let mut buf = vec![0u8; sector_size as usize];

    for lba in 0..max_total {
        let mut chosen: Option<(usize, SectorState)> = None;
        for (idx, m) in maps.iter().enumerate() {
            let st = m.count_states_in_range(lba, 1);
            if st.finished > 0 {
                chosen = Some((idx, SectorState::Finished));
                break;
            }
            let cand_state = if st.bad > 0 {
                SectorState::Bad
            } else if st.non_scraped > 0 {
                SectorState::NonScraped
            } else if st.non_trimmed > 0 {
                SectorState::NonTrimmed
            } else {
                SectorState::Untried
            };
            if chosen.is_none_or(|(_, prev)| cand_state.visual_priority() > prev.visual_priority())
            {
                chosen = Some((idx, cand_state));
            }
        }

        let (src_idx, state) = chosen.unwrap_or((0, SectorState::Untried));
        let off = lba * sector_size;
        if files[src_idx].seek(SeekFrom::Start(off)).is_ok()
            && files[src_idx].read_exact(&mut buf).is_ok()
        {
            dst.write_all(&buf)?;
        } else {
            buf.fill(0);
            dst.write_all(&buf)?;
        }
        merged.set_range(lba, 1, state);
    }

    dst.flush()?;
    merged.save_atomic(out_map)?;

    let st = merged.stats();
    Ok(MergeSummary {
        total_sectors: max_total,
        before_first_good,
        merged_good: st.finished,
        gained_sectors: st.finished.saturating_sub(before_first_good),
        remaining_bad: st.bad + st.non_scraped + st.non_trimmed + st.untried,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_two_partial_dumps_into_one_perfect_master() {
        let dir = std::env::temp_dir().join("discreaper_merge_test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let ss = 2048u64;

        let img1 = dir.join("drive1.iso");
        let map1_p = dir.join("drive1.map");
        let img2 = dir.join("drive2.iso");
        let map2_p = dir.join("drive2.map");
        let out_img = dir.join("master.iso");
        let out_map = dir.join("master.map");

        let mut d1 = vec![0u8; 8 * ss as usize];
        let mut d2 = vec![0u8; 8 * ss as usize];
        for lba in 0..8usize {
            let start = lba * ss as usize;
            d1[start..start + ss as usize].fill(if lba < 4 { 0x11 + lba as u8 } else { 0xFF });
            d2[start..start + ss as usize].fill(if lba >= 4 { 0x11 + lba as u8 } else { 0xEE });
        }
        fs::write(&img1, &d1).unwrap();
        fs::write(&img2, &d2).unwrap();

        let mut m1 = SectorMap::new(8, ss);
        m1.set_range(0, 4, SectorState::Finished);
        m1.set_range(4, 4, SectorState::Bad);
        m1.save_atomic(&map1_p).unwrap();

        let mut m2 = SectorMap::new(8, ss);
        m2.set_range(0, 4, SectorState::Bad);
        m2.set_range(4, 4, SectorState::Finished);
        m2.save_atomic(&map2_p).unwrap();

        let sum = merge_images(&[(img1, map1_p), (img2, map2_p)], &out_img, &out_map, ss).unwrap();
        assert_eq!(sum.total_sectors, 8);
        assert_eq!(sum.before_first_good, 4);
        assert_eq!(sum.merged_good, 8);
        assert_eq!(sum.gained_sectors, 4);
        assert_eq!(sum.remaining_bad, 0);

        let master = fs::read(&out_img).unwrap();
        for lba in 0..8usize {
            assert_eq!(master[lba * ss as usize], 0x11 + lba as u8);
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
