use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;

use crate::scsi::spti::atomic_replace_file;

/// Sector recovery state using GNU `ddrescue` status characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SectorState {
    Untried,    // '?'
    NonTrimmed, // '*'
    NonScraped, // '/'
    Bad,        // '-'
    Finished,   // '+'
}

impl SectorState {
    pub fn as_char(self) -> char {
        match self {
            Self::Untried => '?',
            Self::NonTrimmed => '*',
            Self::NonScraped => '/',
            Self::Bad => '-',
            Self::Finished => '+',
        }
    }

    pub fn from_char(c: char) -> Option<Self> {
        match c {
            '?' => Some(Self::Untried),
            '*' => Some(Self::NonTrimmed),
            '/' => Some(Self::NonScraped),
            '-' => Some(Self::Bad),
            '+' => Some(Self::Finished),
            _ => None,
        }
    }

    /// Priority used when summarizing multiple sectors into a single heatmap cell.
    /// Higher value surfaces errors clearly so scratches stay visible.
    pub fn visual_priority(self) -> u8 {
        match self {
            Self::Finished => 1,
            Self::Untried => 2,
            Self::NonTrimmed => 3,
            Self::NonScraped => 4,
            Self::Bad => 5,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Extent {
    pub start: u64,
    pub len: u64,
    pub state: SectorState,
}

impl Extent {
    pub fn end(&self) -> u64 {
        self.start + self.len
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct MapStats {
    pub total: u64,
    pub finished: u64,
    pub untried: u64,
    pub non_trimmed: u64,
    pub non_scraped: u64,
    pub bad: u64,
}

impl MapStats {
    pub fn recovered_pct(&self) -> f64 {
        if self.total == 0 {
            100.0
        } else {
            (self.finished as f64 / self.total as f64) * 100.0
        }
    }

    pub fn remaining_for_recovery(&self) -> u64 {
        self.untried + self.non_trimmed + self.non_scraped + self.bad
    }
}

#[derive(Debug, Clone, Copy)]
pub struct HeatmapBucket {
    pub dominant: SectorState,
    pub ratio_good: f32,
}

/// Optional metadata stored as `#` comments in the GNU `ddrescue`-compatible mapfile.
#[derive(Debug, Clone, Default)]
pub struct MapMetadata {
    pub mode: String,
    pub drive_model: String,
    pub fingerprint: String,
    pub pass_count: u32,
    pub current_pos_lba: u64,
    pub current_phase: char,
}

/// Extent-based sector map with automatic coalescing and atomic GNU `ddrescue` serialization.
#[derive(Debug, Clone)]
pub struct SectorMap {
    total_sectors: u64,
    sector_size: u64,
    extents: Vec<Extent>,
    pub meta: MapMetadata,
}

impl SectorMap {
    pub fn new(total_sectors: u64, sector_size: u64) -> Self {
        let extents = if total_sectors > 0 {
            vec![Extent {
                start: 0,
                len: total_sectors,
                state: SectorState::Untried,
            }]
        } else {
            Vec::new()
        };
        Self {
            total_sectors,
            sector_size: sector_size.max(1),
            extents,
            meta: MapMetadata {
                current_phase: '?',
                ..Default::default()
            },
        }
    }

    pub fn total_sectors(&self) -> u64 {
        self.total_sectors
    }

    #[allow(dead_code)]
    pub fn sector_size(&self) -> u64 {
        self.sector_size
    }

    pub fn extents(&self) -> &[Extent] {
        &self.extents
    }

    /// Truncates the map when an estimated disc capacity overshot actual media length.
    pub fn truncate_to(&mut self, new_total: u64) {
        if new_total >= self.total_sectors {
            return;
        }
        self.total_sectors = new_total;
        let mut out = Vec::with_capacity(self.extents.len());
        for mut ext in self.extents.iter().copied() {
            if ext.start >= new_total {
                break;
            }
            if ext.end() > new_total {
                ext.len = new_total - ext.start;
            }
            if ext.len > 0 {
                out.push(ext);
            }
        }
        self.extents = out;
    }

    /// Sets `[start, start + len)` to `state` and coalesces adjacent identical extents.
    pub fn set_range(&mut self, start: u64, len: u64, state: SectorState) {
        if len == 0 || start >= self.total_sectors {
            return;
        }
        let end = start.saturating_add(len).min(self.total_sectors);
        if end <= start {
            return;
        }

        let mut next = Vec::with_capacity(self.extents.len() + 2);
        let mut inserted = false;

        for ext in self.extents.iter().copied() {
            if ext.end() <= start {
                push_coalesced(&mut next, ext);
                continue;
            }
            if ext.start >= end {
                if !inserted {
                    push_coalesced(
                        &mut next,
                        Extent {
                            start,
                            len: end - start,
                            state,
                        },
                    );
                    inserted = true;
                }
                push_coalesced(&mut next, ext);
                continue;
            }
            // Left remainder
            if ext.start < start {
                push_coalesced(
                    &mut next,
                    Extent {
                        start: ext.start,
                        len: start - ext.start,
                        state: ext.state,
                    },
                );
            }
            // Insert new range once
            if !inserted {
                push_coalesced(
                    &mut next,
                    Extent {
                        start,
                        len: end - start,
                        state,
                    },
                );
                inserted = true;
            }
            // Right remainder
            if ext.end() > end {
                push_coalesced(
                    &mut next,
                    Extent {
                        start: end,
                        len: ext.end() - end,
                        state: ext.state,
                    },
                );
            }
        }

        if !inserted {
            push_coalesced(
                &mut next,
                Extent {
                    start,
                    len: end - start,
                    state,
                },
            );
        }
        self.extents = next;
    }

    /// Finds the next contiguous extent matching any state in `states` starting at `from_lba`.
    pub fn find_next_range(
        &self,
        states: &[SectorState],
        from_lba: u64,
        reverse: bool,
    ) -> Option<Extent> {
        if self.extents.is_empty() {
            return None;
        }
        if !reverse {
            let clamped = from_lba.min(self.total_sectors);
            for ext in &self.extents {
                if ext.end() <= clamped || !states.contains(&ext.state) {
                    continue;
                }
                let start = ext.start.max(clamped);
                return Some(Extent {
                    start,
                    len: ext.end() - start,
                    state: ext.state,
                });
            }
            None
        } else {
            let clamped = from_lba.min(self.total_sectors);
            for ext in self.extents.iter().rev() {
                if ext.start >= clamped || !states.contains(&ext.state) {
                    continue;
                }
                let end = ext.end().min(clamped);
                return Some(Extent {
                    start: ext.start,
                    len: end - ext.start,
                    state: ext.state,
                });
            }
            None
        }
    }

    /// Finds a known-good (`Finished`) sector at least `min_distance` away from `target_lba`.
    pub fn find_anchor_good(&self, target_lba: u64, min_distance: u64) -> Option<u64> {
        let mut best: Option<(u64, u64)> = None;
        for ext in &self.extents {
            if ext.state != SectorState::Finished || ext.len == 0 {
                continue;
            }
            let candidates = [ext.start, ext.end().saturating_sub(1)];
            for c in candidates {
                let dist = c.abs_diff(target_lba);
                if dist >= min_distance {
                    if best.is_none_or(|(_, bd)| dist < bd) {
                        best = Some((c, dist));
                    }
                }
            }
        }
        if let Some((lba, _)) = best {
            return Some(lba);
        }
        // Fallback: farthest known-good sector even if closer than min_distance
        self.extents
            .iter()
            .filter(|e| e.state == SectorState::Finished && e.len > 0)
            .flat_map(|e| [e.start, e.end().saturating_sub(1)])
            .max_by_key(|&c| c.abs_diff(target_lba))
    }

    pub fn stats(&self) -> MapStats {
        let mut s = MapStats {
            total: self.total_sectors,
            ..Default::default()
        };
        for ext in &self.extents {
            match ext.state {
                SectorState::Finished => s.finished += ext.len,
                SectorState::Untried => s.untried += ext.len,
                SectorState::NonTrimmed => s.non_trimmed += ext.len,
                SectorState::NonScraped => s.non_scraped += ext.len,
                SectorState::Bad => s.bad += ext.len,
            }
        }
        s
    }

    /// Counts sector states overlapping `[start, start + len)`.
    pub fn count_states_in_range(&self, start: u64, len: u64) -> MapStats {
        let end = start.saturating_add(len).min(self.total_sectors);
        let mut s = MapStats {
            total: end.saturating_sub(start),
            ..Default::default()
        };
        if s.total == 0 {
            return s;
        }
        for ext in &self.extents {
            if ext.end() <= start {
                continue;
            }
            if ext.start >= end {
                break;
            }
            let ov = ext.end().min(end) - ext.start.max(start);
            match ext.state {
                SectorState::Finished => s.finished += ov,
                SectorState::Untried => s.untried += ov,
                SectorState::NonTrimmed => s.non_trimmed += ov,
                SectorState::NonScraped => s.non_scraped += ov,
                SectorState::Bad => s.bad += ov,
            }
        }
        s
    }

    /// Downsamples the entire sector map into `buckets` cells for the TUI heatmap.
    pub fn heatmap(&self, buckets: usize) -> Vec<HeatmapBucket> {
        if buckets == 0 || self.total_sectors == 0 {
            return Vec::new();
        }
        let mut out = vec![
            HeatmapBucket {
                dominant: SectorState::Untried,
                ratio_good: 0.0,
            };
            buckets
        ];
        let mut good_counts = vec![0u64; buckets];
        let mut bucket_totals = vec![0u64; buckets];
        let mut seen = vec![false; buckets];

        let total = self.total_sectors as u128;
        let bcount = buckets as u128;

        for ext in &self.extents {
            if ext.len == 0 {
                continue;
            }
            let b_start = ((ext.start as u128 * bcount) / total) as usize;
            let b_end_raw = (((ext.end() as u128 * bcount) + total - 1) / total) as usize;
            let b_end = b_end_raw.min(buckets);
            for b in b_start..b_end {
                let lo = ((b as u128 * total) / bcount) as u64;
                let hi = (((b + 1) as u128 * total) / bcount) as u64;
                let ov_start = ext.start.max(lo);
                let ov_end = ext.end().min(hi);
                if ov_end <= ov_start {
                    continue;
                }
                let count = ov_end - ov_start;
                bucket_totals[b] += count;
                if ext.state == SectorState::Finished {
                    good_counts[b] += count;
                }
                if !seen[b] || ext.state.visual_priority() > out[b].dominant.visual_priority() {
                    out[b].dominant = ext.state;
                    seen[b] = true;
                }
            }
        }

        for b in 0..buckets {
            if bucket_totals[b] > 0 {
                out[b].ratio_good = good_counts[b] as f32 / bucket_totals[b] as f32;
            }
        }
        out
    }

    /// Saves atomically in GNU `ddrescue` mapfile format with DiscReaper metadata headers.
    pub fn save_atomic(&self, path: &Path) -> io::Result<()> {
        let mut content = String::with_capacity(self.extents.len() * 32 + 256);
        content.push_str("# DiscReaper Mapfile (GNU ddrescue compatible)\n");
        content.push_str(&format!("# sector_size: {}\n", self.sector_size));
        content.push_str(&format!("# total_sectors: {}\n", self.total_sectors));
        if !self.meta.mode.is_empty() {
            content.push_str(&format!("# mode: {}\n", self.meta.mode));
        }
        if !self.meta.drive_model.is_empty() {
            content.push_str(&format!("# drive_model: {}\n", self.meta.drive_model));
        }
        if !self.meta.fingerprint.is_empty() {
            content.push_str(&format!("# fingerprint: {}\n", self.meta.fingerprint));
        }
        content.push_str(&format!("# pass_count: {}\n", self.meta.pass_count));
        content.push_str("# current_pos  current_status  current_pass\n");
        let cur_bytes = self.meta.current_pos_lba * self.sector_size;
        let phase_char = if self.meta.current_phase == '\0' {
            '?'
        } else {
            self.meta.current_phase
        };
        content.push_str(&format!(
            "0x{cur_bytes:08X}     {phase_char}               {}\n",
            self.meta.pass_count.max(1)
        ));
        content.push_str("#      pos        size  status\n");
        for ext in &self.extents {
            let pos = ext.start * self.sector_size;
            let size = ext.len * self.sector_size;
            content.push_str(&format!(
                "0x{pos:08X}  0x{size:08X}  {}\n",
                ext.state.as_char()
            ));
        }

        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let tmp = path.with_extension("map.tmp");
        {
            let mut file = File::create(&tmp)?;
            file.write_all(content.as_bytes())?;
            file.sync_all()?;
        }
        atomic_replace_file(&tmp, path)
    }

    /// Loads a GNU `ddrescue` / DiscReaper mapfile, verifying compatibility with `expected_sector_size`.
    pub fn load(path: &Path, expected_sector_size: u64) -> io::Result<Self> {
        let text = fs::read_to_string(path)?;
        let mut meta = MapMetadata {
            current_phase: '?',
            ..Default::default()
        };
        let mut file_sector_size = expected_sector_size;
        let mut file_total_sectors: Option<u64> = None;
        let mut parsed_status_line = false;
        let mut raw_extents: Vec<(u64, u64, SectorState)> = Vec::new();

        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(comment) = trimmed.strip_prefix('#') {
                let c = comment.trim();
                if let Some(v) = c.strip_prefix("sector_size:") {
                    if let Ok(n) = v.trim().parse::<u64>() {
                        file_sector_size = n;
                    }
                } else if let Some(v) = c.strip_prefix("total_sectors:") {
                    if let Ok(n) = v.trim().parse::<u64>() {
                        file_total_sectors = Some(n);
                    }
                } else if let Some(v) = c.strip_prefix("mode:") {
                    meta.mode = v.trim().to_string();
                } else if let Some(v) = c.strip_prefix("drive_model:") {
                    meta.drive_model = v.trim().to_string();
                } else if let Some(v) = c.strip_prefix("fingerprint:") {
                    meta.fingerprint = v.trim().to_string();
                } else if let Some(v) = c.strip_prefix("pass_count:") {
                    if let Ok(n) = v.trim().parse::<u32>() {
                        meta.pass_count = n;
                    }
                }
                continue;
            }

            let parts: Vec<&str> = trimmed.split_whitespace().collect();
            if !parsed_status_line && parts.len() >= 2 {
                if let (Some(pos), Some(ch)) = (
                    parse_hex_or_dec(parts[0]),
                    parts[1].chars().next().filter(|_| parts[1].len() == 1),
                ) {
                    meta.current_pos_lba = pos / expected_sector_size.max(1);
                    meta.current_phase = ch;
                    if let Some(p) = parts.get(2).and_then(|s| s.parse::<u32>().ok()) {
                        if meta.pass_count == 0 {
                            meta.pass_count = p;
                        }
                    }
                    parsed_status_line = true;
                    continue;
                }
            }

            if parts.len() >= 3 {
                let Some(pos_b) = parse_hex_or_dec(parts[0]) else {
                    continue;
                };
                let Some(size_b) = parse_hex_or_dec(parts[1]) else {
                    continue;
                };
                let Some(state) = parts[2].chars().next().and_then(SectorState::from_char) else {
                    continue;
                };
                if size_b > 0 {
                    raw_extents.push((pos_b, size_b, state));
                }
            }
        }

        if file_sector_size != expected_sector_size {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "Mapfile sector_size ({file_sector_size}) matcher ikke nuværende læsetilstand ({expected_sector_size})"
                ),
            ));
        }

        let mut extents = Vec::with_capacity(raw_extents.len());
        let mut max_end = 0u64;
        for (pos_b, size_b, state) in raw_extents {
            if pos_b % expected_sector_size != 0 || size_b % expected_sector_size != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "Mapfile extent (pos=0x{pos_b:X}, size=0x{size_b:X}) er ikke justeret til sector_size={expected_sector_size}"
                    ),
                ));
            }
            let ext = Extent {
                start: pos_b / expected_sector_size,
                len: size_b / expected_sector_size,
                state,
            };
            max_end = max_end.max(ext.end());
            push_coalesced(&mut extents, ext);
        }

        let total_sectors = file_total_sectors.unwrap_or(max_end).max(max_end);
        Ok(Self {
            total_sectors,
            sector_size: expected_sector_size,
            extents,
            meta,
        })
    }
}

/// Sorts and merges overlapping or adjacent `[start, end)` sector ranges.
pub fn normalize_ranges(mut ranges: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    ranges.retain(|&(s, e)| e > s);
    ranges.sort_unstable_by_key(|&(s, e)| (s, e));
    let mut out: Vec<(u64, u64)> = Vec::with_capacity(ranges.len());
    for (s, e) in ranges {
        if let Some(last) = out.last_mut() {
            if s <= last.1 {
                last.1 = last.1.max(e);
                continue;
            }
        }
        out.push((s, e));
    }
    out
}

fn push_coalesced(vec: &mut Vec<Extent>, ext: Extent) {
    if ext.len == 0 {
        return;
    }
    if let Some(last) = vec.last_mut() {
        if last.state == ext.state && last.end() == ext.start {
            last.len += ext.len;
            return;
        }
    }
    vec.push(ext);
}

fn parse_hex_or_dec(s: &str) -> Option<u64> {
    if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(h, 16).ok()
    } else {
        s.parse::<u64>().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalesces_adjacent_extents() {
        let mut m = SectorMap::new(100, 2048);
        m.set_range(0, 10, SectorState::Finished);
        m.set_range(10, 15, SectorState::Finished);
        m.set_range(25, 5, SectorState::Bad);
        m.set_range(50, 10, SectorState::NonTrimmed);
        m.set_range(52, 6, SectorState::Finished);

        // [0..25 +, 25..30 -, 30..50 ?, 50..52 *, 52..58 +, 58..60 *, 60..100 ?]
        assert_eq!(m.extents().len(), 7);
        assert_eq!(m.extents()[0].start, 0);
        assert_eq!(m.extents()[0].len, 25);
        assert_eq!(m.extents()[0].state, SectorState::Finished);
        let st = m.stats();
        assert_eq!(st.finished, 31);
        assert_eq!(st.bad, 5);
        assert_eq!(st.non_trimmed, 4);
        assert_eq!(st.untried, 60);
    }

    #[test]
    fn find_next_range_forward_and_reverse() {
        let mut m = SectorMap::new(100, 2048);
        m.set_range(0, 20, SectorState::Finished);
        m.set_range(20, 10, SectorState::Bad);
        m.set_range(50, 10, SectorState::NonScraped);
        m.set_range(80, 20, SectorState::Finished);

        let fwd = m.find_next_range(&[SectorState::Untried], 0, false).unwrap();
        assert_eq!((fwd.start, fwd.len), (30, 20));

        let rev = m
            .find_next_range(&[SectorState::Untried], 100, true)
            .unwrap();
        assert_eq!((rev.start, rev.len), (60, 20));

        let anchor = m.find_anchor_good(55, 20).unwrap();
        assert!(anchor == 19 || anchor == 80);
    }

    #[test]
    fn mapfile_roundtrip_atomic() {
        let dir = std::env::temp_dir().join("discreaper_test_map");
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("roundtrip.map");

        let mut m = SectorMap::new(200, 2048);
        m.meta.mode = "data-2048".into();
        m.meta.drive_model = "TEST DRIVE".into();
        m.meta.pass_count = 3;
        m.set_range(0, 100, SectorState::Finished);
        m.set_range(100, 10, SectorState::Bad);
        m.set_range(110, 90, SectorState::NonScraped);
        m.save_atomic(&path).unwrap();

        let loaded = SectorMap::load(&path, 2048).unwrap();
        assert_eq!(loaded.total_sectors(), 200);
        assert_eq!(loaded.extents(), m.extents());
        assert_eq!(loaded.meta.drive_model, "TEST DRIVE");
        assert_eq!(loaded.meta.pass_count, 3);

        // Sector size mismatch rejected cleanly
        assert!(SectorMap::load(&path, 2352).is_err());

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn heatmap_surfaces_bad_sectors() {
        let mut m = SectorMap::new(100, 2048);
        m.set_range(0, 100, SectorState::Finished);
        m.set_range(50, 1, SectorState::Bad);
        let h = m.heatmap(10);
        assert_eq!(h.len(), 10);
        assert_eq!(h[0].dominant, SectorState::Finished);
        assert_eq!(h[5].dominant, SectorState::Bad);
        assert!(h[5].ratio_good > 0.89 && h[5].ratio_good < 0.91);
    }
}
