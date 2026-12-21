use std::collections::{HashSet, VecDeque};

use crate::fs_probe::{classify_path, ContentScan, DiscFile, SectorReader, SECTOR_2048};
use crate::timestamp::FileTimestamp;

#[derive(Debug, Clone, Copy)]
struct LongAd {
    len: u32,
    lbn: u32,
    #[allow(dead_code)]
    part_ref: u16,
}

pub fn scan_udf<R: SectorReader>(reader: &mut R, max_dir_sectors: usize) -> Option<ContentScan> {
    if !has_udf_vrs(reader) {
        return None;
    }
    let mut sec = [0u8; SECTOR_2048];
    // Anchor Volume Descriptor Pointer (Tag 2) at LBA 256
    if reader.read_sector_2048(256, &mut sec).is_err() || tag_id(&sec) != 2 {
        return None;
    }
    let vds_len = u32::from_le_bytes([sec[16], sec[17], sec[18], sec[19]]);
    let vds_lba = u32::from_le_bytes([sec[20], sec[21], sec[22], sec[23]]) as u64;
    let vds_sectors = (vds_len as u64).div_ceil(SECTOR_2048 as u64).clamp(1, 32);

    let mut part_start: Option<u64> = None;
    let mut volume_label = String::new();
    let mut vol_ts: Option<FileTimestamp> = None;
    let mut fsd_ad: Option<LongAd> = None;

    for off in 0..vds_sectors {
        if reader.read_sector_2048(vds_lba + off, &mut sec).is_err() {
            continue;
        }
        match tag_id(&sec) {
            1 => {
                // Primary Volume Descriptor (Tag 1): RecordingDateAndTime at offset 376 (12 B)
                if vol_ts.is_none() && sec.len() >= 388 {
                    vol_ts = parse_udf_ts(&sec[376..388]);
                }
            }
            5 => {
                // Partition Descriptor (Tag 5): partition starting location at offset 188
                if sec.len() >= 196 {
                    part_start = Some(u32::from_le_bytes([sec[188], sec[189], sec[190], sec[191]]) as u64);
                }
            }
            6 => {
                // Logical Volume Descriptor (Tag 6): LogicalVolumeIdentifier at offset 84 (128 B)
                let label = decode_dstring(&sec[84..212]);
                if !label.is_empty() {
                    volume_label = label;
                }
                // LogicalVolumeContentsUse (16 B long_ad) at offset 248
                fsd_ad = Some(parse_long_ad(&sec[248..264]));
            }
            8 => break, // Terminating Descriptor
            _ => {}
        }
    }

    let part_start = part_start?;
    let fsd_ad = fsd_ad?;
    let fsd_lba = part_start + fsd_ad.lbn as u64;
    if reader.read_sector_2048(fsd_lba, &mut sec).is_err() || tag_id(&sec) != 256 {
        return None;
    }

    if vol_ts.is_none() {
        vol_ts = parse_udf_ts(&sec[16..28]);
    }

    // File Set Descriptor (Tag 256): Root Directory ICB long_ad at offset 400
    let root_icb = parse_long_ad(&sec[400..416]);
    let mut scan = ContentScan {
        filesystem: "UDF".into(),
        volume_label,
        creation_date: vol_ts.map(|t| t.to_date_str()),
        creation_timestamp: vol_ts,
        ..Default::default()
    };

    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    let root_lba = part_start + root_icb.lbn as u64;
    queue.push_back((String::new(), root_lba));
    visited.insert(root_lba);

    let mut sectors_read = 0usize;
    while let Some((dir_path, icb_lba)) = queue.pop_front() {
        if sectors_read >= max_dir_sectors {
            scan.scan_errors += 1;
            break;
        }
        sectors_read += 1;
        let Ok((is_dir, _size, _ts, inline_opt, extents)) = read_file_entry(reader, part_start, icb_lba) else {
            scan.scan_errors += 1;
            continue;
        };
        if !is_dir {
            continue;
        }

        let dir_bytes = if let Some(inline) = inline_opt {
            inline
        } else {
            let mut buf = Vec::new();
            for (lba, cnt) in extents {
                for i in 0..cnt {
                    if sectors_read >= max_dir_sectors {
                        scan.scan_errors += 1;
                        break;
                    }
                    sectors_read += 1;
                    if reader.read_sector_2048(lba + i, &mut sec).is_ok() {
                        buf.extend_from_slice(&sec);
                    } else {
                        scan.scan_errors += 1;
                    }
                }
            }
            buf
        };

        parse_fids(
            reader,
            part_start,
            &dir_path,
            &dir_bytes,
            &mut visited,
            &mut queue,
            &mut scan,
        );
    }

    if scan.creation_timestamp.is_none() {
        if let Some(earliest) = scan.files.iter().filter_map(|f| f.timestamp).min() {
            scan.creation_timestamp = Some(earliest);
            scan.creation_date = Some(earliest.to_date_str());
        }
    }

    Some(scan)
}

fn has_udf_vrs<R: SectorReader>(reader: &mut R) -> bool {
    let mut sec = [0u8; SECTOR_2048];
    let mut saw_nsr = false;
    for lba in 16..32u64 {
        if reader.read_sector_2048(lba, &mut sec).is_err() {
            continue;
        }
        let id = &sec[1..6];
        if id == b"NSR02" || id == b"NSR03" {
            saw_nsr = true;
            break;
        }
        if id == b"TEA01" {
            break;
        }
    }
    saw_nsr
}

fn read_file_entry<R: SectorReader>(
    reader: &mut R,
    part_start: u64,
    icb_lba: u64,
) -> Result<(bool, u64, Option<FileTimestamp>, Option<Vec<u8>>, Vec<(u64, u64)>), ()> {
    let mut sec = [0u8; SECTOR_2048];
    reader.read_sector_2048(icb_lba, &mut sec).map_err(|_| ())?;
    let tid = tag_id(&sec);
    if tid != 261 && tid != 266 {
        return Err(());
    }
    // ICBTag fileType at offset 27 (4 = directory, 5 = regular file)
    let file_type = sec[27];
    let is_dir = file_type == 4;
    let icb_flags = u16::from_le_bytes([sec[34], sec[35]]);
    let alloc_type = icb_flags & 0x07;
    let info_len = u64::from_le_bytes(sec[56..64].try_into().unwrap_or([0; 8]));
    let mod_ts_off = if tid == 261 { 120 } else { 124 };
    let mod_ts = parse_udf_ts(&sec[mod_ts_off..mod_ts_off + 12]);

    let (ea_off, ad_len_off) = if tid == 261 { (168, 172) } else { (208, 212) };
    let ea_len = u32::from_le_bytes(sec[ea_off..ea_off + 4].try_into().unwrap_or([0; 4])) as usize;
    let ad_len =
        u32::from_le_bytes(sec[ad_len_off..ad_len_off + 4].try_into().unwrap_or([0; 4])) as usize;
    let ad_start = ea_off + 8 + ea_len;
    if ad_start + ad_len > SECTOR_2048 {
        return Err(());
    }
    let ad = &sec[ad_start..ad_start + ad_len];

    match alloc_type {
        // Short Allocation Descriptors (8 bytes each)
        0 => {
            let mut exts = Vec::new();
            for chunk in ad.chunks_exact(8) {
                let raw_len = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                let byte_len = raw_len & 0x3FFF_FFFF;
                let lbn = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]) as u64;
                if byte_len > 0 {
                    exts.push((part_start + lbn, (byte_len as u64).div_ceil(SECTOR_2048 as u64)));
                }
            }
            Ok((is_dir, info_len, mod_ts, None, exts))
        }
        // Long Allocation Descriptors (16 bytes each)
        1 => {
            let mut exts = Vec::new();
            for chunk in ad.chunks_exact(16) {
                let lad = parse_long_ad(chunk);
                let byte_len = lad.len & 0x3FFF_FFFF;
                if byte_len > 0 {
                    exts.push((
                        part_start + lad.lbn as u64,
                        (byte_len as u64).div_ceil(SECTOR_2048 as u64),
                    ));
                }
            }
            Ok((is_dir, info_len, mod_ts, None, exts))
        }
        // Embedded / inline data
        3 => Ok((is_dir, info_len, mod_ts, Some(ad.to_vec()), Vec::new())),
        _ => Ok((is_dir, info_len, mod_ts, None, Vec::new())),
    }
}

fn parse_fids<R: SectorReader>(
    reader: &mut R,
    part_start: u64,
    dir_path: &str,
    dir_bytes: &[u8],
    visited: &mut HashSet<u64>,
    queue: &mut VecDeque<(String, u64)>,
    scan: &mut ContentScan,
) {
    let mut off = 0usize;
    while off + 38 <= dir_bytes.len() {
        let fid = &dir_bytes[off..];
        if tag_id(fid) != 257 {
            break;
        }
        let chars = fid[18];
        let l_fi = fid[19] as usize;
        let icb = parse_long_ad(&fid[20..36]);
        let l_iu = u16::from_le_bytes([fid[36], fid[37]]) as usize;
        let total = (38 + l_iu + l_fi + 3) & !3;
        if off + total > dir_bytes.len() {
            break;
        }
        // Skip deleted (0x04) and parent (0x08) entries
        let is_deleted = (chars & 0x04) != 0;
        let is_parent = (chars & 0x08) != 0;
        let is_dir = (chars & 0x02) != 0;
        if !is_deleted && !is_parent && l_fi > 0 {
            let name = decode_cs0(&fid[38 + l_iu..38 + l_iu + l_fi]);
            if !name.is_empty() {
                let full_path = if dir_path.is_empty() {
                    name
                } else {
                    format!("{dir_path}/{name}")
                };
                let target_lba = part_start + icb.lbn as u64;
                if is_dir {
                    if visited.insert(target_lba) {
                        queue.push_back((full_path, target_lba));
                    }
                } else if let Ok((_, size_bytes, timestamp, _, extents)) =
                    read_file_entry(reader, part_start, target_lba)
                {
                    let category = classify_path(&full_path);
                    scan.files.push(DiscFile {
                        path: full_path,
                        size_bytes,
                        extents,
                        category,
                        timestamp,
                    });
                } else {
                    scan.scan_errors += 1;
                }
            }
        }
        off += total;
    }
}

pub(crate) fn parse_udf_ts(buf: &[u8]) -> Option<FileTimestamp> {
    if buf.len() < 12 {
        return None;
    }
    let type_and_tz = u16::from_le_bytes([buf[0], buf[1]]);
    let raw_tz = (type_and_tz & 0x0FFF) as i16;
    let tz_mins = if raw_tz == -2047 || raw_tz == 0x0801 {
        0
    } else if (raw_tz & 0x0800) != 0 {
        raw_tz - 0x1000
    } else {
        raw_tz
    };
    let year = u16::from_le_bytes([buf[2], buf[3]]);
    let ts = FileTimestamp {
        year,
        month: buf[4],
        day: buf[5],
        hour: buf[6],
        minute: buf[7],
        second: buf[8],
        tz_offset_mins: tz_mins.clamp(-840, 840),
    };
    ts.is_valid().then_some(ts)
}

pub(crate) fn tag_id(buf: &[u8]) -> u16 {
    if buf.len() < 2 {
        0
    } else {
        u16::from_le_bytes([buf[0], buf[1]])
    }
}

fn parse_long_ad(buf: &[u8]) -> LongAd {
    LongAd {
        len: u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]),
        lbn: u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]),
        part_ref: u16::from_le_bytes([buf[8], buf[9]]),
    }
}

/// Decodes OSTA Compressed Unicode (CS0): compression ID 8 (Latin-1) or 16 (UTF-16BE).
pub fn decode_cs0(bytes: &[u8]) -> String {
    let Some(&comp) = bytes.first() else {
        return String::new();
    };
    let payload = &bytes[1..];
    match comp {
        8 => payload
            .iter()
            .take_while(|&&b| b != 0)
            .map(|&b| b as char)
            .collect::<String>()
            .trim()
            .to_string(),
        16 => {
            let units: Vec<u16> = payload
                .chunks_exact(2)
                .map(|c| u16::from_be_bytes([c[0], c[1]]))
                .take_while(|&u| u != 0)
                .collect();
            String::from_utf16_lossy(&units).trim().to_string()
        }
        _ => String::new(),
    }
}

fn decode_dstring(field: &[u8]) -> String {
    let Some(&len) = field.last() else {
        return String::new();
    };
    let take = (len as usize).min(field.len().saturating_sub(1));
    decode_cs0(&field[..take])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_osta_cs0_8bit_and_16bit() {
        assert_eq!(decode_cs0(&[8, b'M', b'O', b'V', b'I', b'E']), "MOVIE");
        assert_eq!(decode_cs0(&[16, 0x00, b'F', 0x00, b'e', 0x00, b'r', 0x00, b'i', 0x00, b'e']), "Ferie");
        assert_eq!(decode_cs0(&[]), "");
    }

    #[test]
    fn parses_synthetic_udf_dvd_video() {
        struct Mem(Vec<[u8; SECTOR_2048]>);
        impl SectorReader for Mem {
            fn read_sector_2048(&mut self, lba: u64, out: &mut [u8]) -> Result<(), String> {
                let s = self.0.get(lba as usize).ok_or_else(|| "OOB".to_string())?;
                out[..SECTOR_2048].copy_from_slice(s);
                Ok(())
            }
        }

        let mut secs = vec![[0u8; SECTOR_2048]; 300];
        // VRS NSR02 at LBA 17
        secs[17][1..6].copy_from_slice(b"NSR02");
        // AVDP (Tag 2) at LBA 256 -> Main VDS at LBA 32 (length 6144)
        secs[256][0..2].copy_from_slice(&2u16.to_le_bytes());
        secs[256][16..20].copy_from_slice(&6144u32.to_le_bytes());
        secs[256][20..24].copy_from_slice(&32u32.to_le_bytes());

        // Primary Volume Descriptor (Tag 1) at LBA 32 -> RecordingDateAndTime at offset 376 (2009-08-14 10:30:00)
        secs[32][0..2].copy_from_slice(&1u16.to_le_bytes());
        secs[32][376..378].copy_from_slice(&0x1000u16.to_le_bytes()); // local time, tz=0
        secs[32][378..380].copy_from_slice(&2009u16.to_le_bytes());
        secs[32][380..385].copy_from_slice(&[8, 14, 10, 30, 0]);

        // Partition Descriptor (Tag 5) at LBA 33 -> part_start = 100
        secs[33][0..2].copy_from_slice(&5u16.to_le_bytes());
        secs[33][188..192].copy_from_slice(&100u32.to_le_bytes());
        // Logical Volume Descriptor (Tag 6) at LBA 34 -> label "SOMMER", FSD at lbn 0
        secs[34][0..2].copy_from_slice(&6u16.to_le_bytes());
        let label = [8u8, b'S', b'O', b'M', b'M', b'E', b'R'];
        secs[34][84..84 + label.len()].copy_from_slice(&label);
        secs[34][211] = label.len() as u8;
        secs[34][248..252].copy_from_slice(&2048u32.to_le_bytes());
        secs[34][252..256].copy_from_slice(&0u32.to_le_bytes()); // lbn 0

        // FSD (Tag 256) at LBA 100 -> Root ICB at lbn 1
        secs[100][0..2].copy_from_slice(&256u16.to_le_bytes());
        secs[100][404..408].copy_from_slice(&1u32.to_le_bytes());

        // Root FE (Tag 261) at LBA 101 -> inline FID for "CLIP.MP4" pointing to lbn 2
        secs[101][0..2].copy_from_slice(&261u16.to_le_bytes());
        secs[101][27] = 4; // directory
        secs[101][34..36].copy_from_slice(&3u16.to_le_bytes()); // inline
        let fid_name = [8u8, b'C', b'L', b'I', b'P', b'.', b'M', b'P', b'4'];
        let mut fid = vec![0u8; 52];
        fid[0..2].copy_from_slice(&257u16.to_le_bytes());
        fid[19] = fid_name.len() as u8;
        fid[24..28].copy_from_slice(&2u32.to_le_bytes()); // file FE at lbn 2
        fid[38..38 + fid_name.len()].copy_from_slice(&fid_name);
        secs[101][172..176].copy_from_slice(&(fid.len() as u32).to_le_bytes());
        secs[101][176..176 + fid.len()].copy_from_slice(&fid);

        // File FE (Tag 261) at LBA 102 -> short_ad extent at lbn 50 (len 4096)
        secs[102][0..2].copy_from_slice(&261u16.to_le_bytes());
        secs[102][27] = 5; // file
        secs[102][34..36].copy_from_slice(&0u16.to_le_bytes()); // short_ad
        secs[102][56..64].copy_from_slice(&4096u64.to_le_bytes());
        secs[102][172..176].copy_from_slice(&8u32.to_le_bytes());
        secs[102][176..180].copy_from_slice(&4096u32.to_le_bytes());
        secs[102][180..184].copy_from_slice(&50u32.to_le_bytes());

        let mut mem = Mem(secs);
        let scan = scan_udf(&mut mem, 32).expect("UDF scan ok");
        assert_eq!(scan.volume_label, "SOMMER");
        assert_eq!(scan.creation_date.as_deref(), Some("2009-08-14"));
        assert_eq!(scan.creation_timestamp.map(|t| t.year), Some(2009));
        assert_eq!(scan.files.len(), 1);
        assert_eq!(scan.files[0].path, "CLIP.MP4");
        assert_eq!(scan.files[0].extents, vec![(150, 2)]);
    }
}
