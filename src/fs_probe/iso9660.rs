use std::collections::{HashSet, VecDeque};

use crate::fs_probe::{classify_path, ContentScan, DiscFile, SectorReader, SECTOR_2048};
use crate::timestamp::FileTimestamp;

struct VolumeDesc {
    label: String,
    creation_date: Option<String>,
    creation_timestamp: Option<FileTimestamp>,
    publisher: Option<String>,
    root_lba: u64,
    root_size: u64,
    is_joliet: bool,
}

pub fn scan_iso9660<R: SectorReader>(
    reader: &mut R,
    session_start_lba: u64,
    max_dir_sectors: usize,
) -> Option<ContentScan> {
    let mut vd = if session_start_lba > 0 {
        read_best_volume_desc(reader, session_start_lba + 16)
    } else {
        None
    };
    if vd.is_none() {
        vd = read_best_volume_desc(reader, 16);
    }
    let vd = vd?;

    let mut scan = ContentScan {
        filesystem: if vd.is_joliet {
            "ISO 9660 + Joliet".into()
        } else {
            "ISO 9660".into()
        },
        volume_label: vd.label,
        creation_date: vd.creation_date,
        creation_timestamp: vd.creation_timestamp,
        publisher_or_app: vd.publisher,
        ..Default::default()
    };

    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    queue.push_back((String::new(), vd.root_lba, vd.root_size));
    visited.insert(vd.root_lba);

    let mut sectors_read = 0usize;
    let mut sec = [0u8; SECTOR_2048];
    let mut pending_multi: Option<(String, u64, Vec<(u64, u64)>, Option<FileTimestamp>)> = None;

    while let Some((dir_path, dir_lba, dir_size)) = queue.pop_front() {
        let dir_sectors = dir_size.div_ceil(SECTOR_2048 as u64).max(1);
        for off in 0..dir_sectors {
            if sectors_read >= max_dir_sectors {
                scan.scan_errors += 1;
                return Some(scan);
            }
            sectors_read += 1;
            if reader.read_sector_2048(dir_lba + off, &mut sec).is_err() {
                scan.scan_errors += 1;
                continue;
            }
            let valid_len = if off + 1 == dir_sectors {
                let rem = (dir_size as usize) % SECTOR_2048;
                if rem == 0 { SECTOR_2048 } else { rem }
            } else {
                SECTOR_2048
            };
            parse_dir_sector(
                &sec[..valid_len],
                &dir_path,
                vd.is_joliet,
                &mut visited,
                &mut queue,
                &mut scan.files,
                &mut pending_multi,
            );
        }
    }

    if let Some((path, size_bytes, extents, timestamp)) = pending_multi.take() {
        let category = classify_path(&path);
        scan.files.push(DiscFile {
            path,
            size_bytes,
            extents,
            category,
            timestamp,
        });
    }

    Some(scan)
}

fn read_best_volume_desc<R: SectorReader>(reader: &mut R, start_lba: u64) -> Option<VolumeDesc> {
    let mut sec = [0u8; SECTOR_2048];
    let mut pvd: Option<VolumeDesc> = None;
    let mut joliet: Option<VolumeDesc> = None;

    for i in 0..16u64 {
        if reader.read_sector_2048(start_lba + i, &mut sec).is_err() {
            break;
        }
        if &sec[1..6] != b"CD001" {
            break;
        }
        let vtype = sec[0];
        match vtype {
            1 => {
                pvd = parse_vd(&sec, false);
            }
            2 => {
                let esc = &sec[88..91];
                if esc == b"%/@" || esc == b"%/C" || esc == b"%/E" {
                    joliet = parse_vd(&sec, true);
                }
            }
            255 => break,
            _ => {}
        }
    }

    match (joliet, pvd) {
        (Some(mut j), Some(p)) => {
            if j.creation_date.is_none() {
                j.creation_date = p.creation_date;
            }
            if j.creation_timestamp.is_none() {
                j.creation_timestamp = p.creation_timestamp;
            }
            if j.publisher.is_none() {
                j.publisher = p.publisher;
            }
            Some(j)
        }
        (Some(j), None) => Some(j),
        (None, Some(p)) => Some(p),
        (None, None) => None,
    }
}

fn parse_vd(sec: &[u8], is_joliet: bool) -> Option<VolumeDesc> {
    let label = if is_joliet {
        decode_ucs2be(&sec[40..72])
    } else {
        decode_ascii(&sec[40..72])
    };
    let publisher_raw = if is_joliet {
        decode_ucs2be(&sec[318..446])
    } else {
        decode_ascii(&sec[318..446])
    };
    let app_raw = if is_joliet {
        decode_ucs2be(&sec[574..702])
    } else {
        decode_ascii(&sec[574..702])
    };
    let publisher = if !publisher_raw.is_empty() {
        Some(publisher_raw)
    } else if !app_raw.is_empty() {
        Some(app_raw)
    } else {
        None
    };

    let creation_date = parse_iso_date(&sec[813..830]);
    let creation_timestamp = parse_iso_volume_ts(&sec[813..830]);
    let root = &sec[156..190];
    if root[0] < 34 {
        return None;
    }
    let root_lba = u32::from_le_bytes([root[2], root[3], root[4], root[5]]) as u64;
    let root_size = u32::from_le_bytes([root[10], root[11], root[12], root[13]]) as u64;
    Some(VolumeDesc {
        label,
        creation_date,
        creation_timestamp,
        publisher,
        root_lba,
        root_size,
        is_joliet,
    })
}

fn parse_dir_sector(
    data: &[u8],
    dir_path: &str,
    is_joliet: bool,
    visited: &mut HashSet<u64>,
    queue: &mut VecDeque<(String, u64, u64)>,
    files: &mut Vec<DiscFile>,
    pending_multi: &mut Option<(String, u64, Vec<(u64, u64)>, Option<FileTimestamp>)>,
) {
    let mut off = 0usize;
    while off < data.len() {
        let len = data[off] as usize;
        if len == 0 {
            break;
        }
        if off + len > data.len() || len < 33 {
            break;
        }
        let rec = &data[off..off + len];
        let ext_lba = u32::from_le_bytes([rec[2], rec[3], rec[4], rec[5]]) as u64;
        let data_len = u32::from_le_bytes([rec[10], rec[11], rec[12], rec[13]]) as u64;
        let rec_ts = parse_iso_dir_ts(&rec[18..25]);
        let flags = rec[25];
        let id_len = rec[32] as usize;
        if 33 + id_len <= rec.len() {
            let id_bytes = &rec[33..33 + id_len];
            // Skip "." (0x00) and ".." (0x01)
            if !(id_len == 1 && (id_bytes[0] == 0x00 || id_bytes[0] == 0x01)) {
                let raw_name = if is_joliet {
                    decode_ucs2be(id_bytes)
                } else {
                    decode_ascii(id_bytes)
                };
                let name = strip_iso_version(&raw_name);
                if !name.is_empty() {
                    let full_path = if dir_path.is_empty() {
                        name
                    } else {
                        format!("{dir_path}/{name}")
                    };
                    let is_dir = (flags & 0x02) != 0;
                    let is_multi_more = (flags & 0x80) != 0;
                    let sectors = data_len.div_ceil(SECTOR_2048 as u64);

                    if is_dir {
                        if visited.insert(ext_lba) {
                            queue.push_back((full_path, ext_lba, data_len));
                        }
                    } else if is_multi_more {
                        let entry = pending_multi
                            .get_or_insert_with(|| (full_path.clone(), 0, Vec::new(), rec_ts));
                        if entry.0 != full_path {
                            let (p, sz, ex, ts) = std::mem::replace(
                                entry,
                                (full_path, 0, Vec::new(), rec_ts),
                            );
                            files.push(DiscFile {
                                category: classify_path(&p),
                                path: p,
                                size_bytes: sz,
                                extents: ex,
                                timestamp: ts,
                            });
                        }
                        entry.1 += data_len;
                        if sectors > 0 {
                            entry.2.push((ext_lba, sectors));
                        }
                    } else if let Some((p, mut sz, mut ex, ts)) = pending_multi.take() {
                        if p == full_path {
                            sz += data_len;
                            if sectors > 0 {
                                ex.push((ext_lba, sectors));
                            }
                            files.push(DiscFile {
                                category: classify_path(&p),
                                path: p,
                                size_bytes: sz,
                                extents: ex,
                                timestamp: ts.or(rec_ts),
                            });
                        } else {
                            files.push(DiscFile {
                                category: classify_path(&p),
                                path: p,
                                size_bytes: sz,
                                extents: ex,
                                timestamp: ts,
                            });
                            let extents = if sectors > 0 {
                                vec![(ext_lba, sectors)]
                            } else {
                                Vec::new()
                            };
                            files.push(DiscFile {
                                category: classify_path(&full_path),
                                path: full_path,
                                size_bytes: data_len,
                                extents,
                                timestamp: rec_ts,
                            });
                        }
                    } else {
                        let extents = if sectors > 0 {
                            vec![(ext_lba, sectors)]
                        } else {
                            Vec::new()
                        };
                        files.push(DiscFile {
                            category: classify_path(&full_path),
                            path: full_path,
                            size_bytes: data_len,
                            extents,
                            timestamp: rec_ts,
                        });
                    }
                }
            }
        }
        off += len;
    }
}

fn strip_iso_version(name: &str) -> String {
    let trimmed = if let Some((base, ver)) = name.rsplit_once(';') {
        if ver.chars().all(|c| c.is_ascii_digit()) {
            base
        } else {
            name
        }
    } else {
        name
    };
    trimmed.trim_end_matches('.').to_string()
}

fn parse_iso_date(bytes: &[u8]) -> Option<String> {
    if bytes.len() < 8 {
        return None;
    }
    let s = std::str::from_utf8(&bytes[..8]).ok()?;
    if s == "00000000" || !s.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(format!("{}-{}-{}", &s[0..4], &s[4..6], &s[6..8]))
}

pub(crate) fn parse_iso_volume_ts(bytes: &[u8]) -> Option<FileTimestamp> {
    if bytes.len() < 17 {
        return None;
    }
    let s = std::str::from_utf8(&bytes[..16]).ok()?;
    if !s.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let ts = FileTimestamp {
        year: s[0..4].parse().ok()?,
        month: s[4..6].parse().ok()?,
        day: s[6..8].parse().ok()?,
        hour: s[8..10].parse().ok()?,
        minute: s[10..12].parse().ok()?,
        second: s[12..14].parse().ok()?,
        tz_offset_mins: (bytes[16] as i8 as i16) * 15,
    };
    ts.is_valid().then_some(ts)
}

fn parse_iso_dir_ts(bytes: &[u8]) -> Option<FileTimestamp> {
    if bytes.len() < 7 {
        return None;
    }
    let year = 1900u16.saturating_add(bytes[0] as u16);
    let ts = FileTimestamp {
        year,
        month: bytes[1],
        day: bytes[2],
        hour: bytes[3],
        minute: bytes[4],
        second: bytes[5],
        tz_offset_mins: (bytes[6] as i8 as i16) * 15,
    };
    ts.is_valid().then_some(ts)
}

fn decode_ascii(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .trim_matches(|c: char| c.is_whitespace() || c == '\0')
        .to_string()
}

fn decode_ucs2be(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| u16::from_be_bytes([c[0], c[1]]))
        .collect();
    String::from_utf16_lossy(&units)
        .trim_matches(|c: char| c.is_whitespace() || c == '\0')
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs_probe::{finalize_scan, ContentVerdict, FileCategory};

    struct MemDisc {
        sectors: Vec<[u8; SECTOR_2048]>,
    }

    impl SectorReader for MemDisc {
        fn read_sector_2048(&mut self, lba: u64, out: &mut [u8]) -> Result<(), String> {
            let s = self
                .sectors
                .get(lba as usize)
                .ok_or_else(|| "OOB".to_string())?;
            out[..SECTOR_2048].copy_from_slice(s);
            Ok(())
        }
    }

    fn write_dir_rec(buf: &mut [u8], lba: u32, size: u32, flags: u8, name: &[u8]) -> usize {
        let len = (33 + name.len() + if name.len() % 2 == 0 { 1 } else { 0 }) as usize;
        buf[0] = len as u8;
        buf[2..6].copy_from_slice(&lba.to_le_bytes());
        buf[6..10].copy_from_slice(&lba.to_be_bytes());
        buf[10..14].copy_from_slice(&size.to_le_bytes());
        buf[14..18].copy_from_slice(&size.to_be_bytes());
        buf[25] = flags;
        buf[32] = name.len() as u8;
        buf[33..33 + name.len()].copy_from_slice(name);
        len
    }

    #[test]
    fn parses_synthetic_iso9660_with_media_and_music() {
        let mut disc = MemDisc {
            sectors: vec![[0u8; SECTOR_2048]; 40],
        };
        // LBA 16: PVD
        disc.sectors[16][0] = 1;
        disc.sectors[16][1..6].copy_from_slice(b"CD001");
        disc.sectors[16][40..50].copy_from_slice(b"FERIE_2007");
        disc.sectors[16][813..821].copy_from_slice(b"20070815");
        let mut root_rec = [0u8; 34];
        write_dir_rec(&mut root_rec, 20, SECTOR_2048 as u32, 0x02, &[0x00]);
        disc.sectors[16][156..190].copy_from_slice(&root_rec);
        // LBA 17: Terminator
        disc.sectors[17][0] = 255;
        disc.sectors[17][1..6].copy_from_slice(b"CD001");

        // LBA 20: Root dir with DCIM/, VIDEO_TS/, MUSIC/
        let mut o = 0;
        o += write_dir_rec(&mut disc.sectors[20][o..], 20, 2048, 0x02, &[0x00]);
        o += write_dir_rec(&mut disc.sectors[20][o..], 20, 2048, 0x02, &[0x01]);
        o += write_dir_rec(&mut disc.sectors[20][o..], 21, 2048, 0x02, b"DCIM");
        o += write_dir_rec(&mut disc.sectors[20][o..], 22, 2048, 0x02, b"VIDEO_TS");
        let _ = write_dir_rec(&mut disc.sectors[20][o..], 23, 2048, 0x02, b"MUSIC");

        // LBA 21: DCIM/IMG_001.JPG;1
        let mut o = 0;
        o += write_dir_rec(&mut disc.sectors[21][o..], 21, 2048, 0x02, &[0x00]);
        o += write_dir_rec(&mut disc.sectors[21][o..], 21, 2048, 0x02, &[0x01]);
        let _ = write_dir_rec(&mut disc.sectors[21][o..], 30, 5000, 0x00, b"IMG_001.JPG;1");
        // Set ISO 9660 recording date on IMG_001.JPG to 2007-08-15 10:20:30 UTC
        disc.sectors[21][o + 18..o + 25].copy_from_slice(&[107, 8, 15, 10, 20, 30, 0]);

        // LBA 22: VIDEO_TS/VTS_01_1.VOB;1
        let mut o = 0;
        o += write_dir_rec(&mut disc.sectors[22][o..], 22, 2048, 0x02, &[0x00]);
        o += write_dir_rec(&mut disc.sectors[22][o..], 22, 2048, 0x02, &[0x01]);
        let _ = write_dir_rec(&mut disc.sectors[22][o..], 33, 8192, 0x00, b"VTS_01_1.VOB;1");

        // LBA 23: MUSIC/SONG.MP3;1
        let mut o = 0;
        o += write_dir_rec(&mut disc.sectors[23][o..], 23, 2048, 0x02, &[0x00]);
        o += write_dir_rec(&mut disc.sectors[23][o..], 23, 2048, 0x02, &[0x01]);
        let _ = write_dir_rec(&mut disc.sectors[23][o..], 38, 4096, 0x00, b"SONG.MP3;1");

        let mut scan = scan_iso9660(&mut disc, 0, 64).expect("ISO scan ok");
        finalize_scan(&mut scan);

        assert_eq!(scan.volume_label, "FERIE_2007");
        assert_eq!(scan.creation_date.as_deref(), Some("2007-08-15"));
        assert!(scan.is_dvd_video);
        assert_eq!(scan.photo_count, 1);
        assert_eq!(scan.video_count, 1);
        assert_eq!(scan.audio_count, 1);
        assert_eq!(scan.verdict, ContentVerdict::DumpMedia);

        let jpg = scan.files.iter().find(|f| f.path == "DCIM/IMG_001.JPG").unwrap();
        assert_eq!(jpg.category, FileCategory::Photo);
        assert_eq!(jpg.extents, vec![(30, 3)]);
        assert_eq!(
            jpg.timestamp.map(|t| t.to_iso8601_utc()).as_deref(),
            Some("2007-08-15T10:20:30Z")
        );
    }
}
