//! `inspect`: streaming structural analysis of recordings (no decoding).

use std::{
    collections::BTreeMap,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

use crate::{
    Error, Result,
    assembler::TS_PACKET,
    recovery::read_manifest,
    storage::{Manifest, RecordingLayout},
};

#[derive(Debug, Clone, Default)]
pub struct TsReport {
    pub size: u64,
    pub packets: u64,
    pub sync_losses: u64,
    /// PID -> packet count.
    pub pids: BTreeMap<u16, u64>,
    pub pcr_pid: Option<u16>,
    /// Sum of PCR deltas, robust to discontinuities.
    pub duration_secs: Option<f64>,
    pub pcr_discontinuities: u64,
    pub continuity_errors: u64,
}

#[derive(Debug, Clone, Default)]
pub struct Mp4Report {
    pub size: u64,
    /// Top-level box type -> count, in first-seen order.
    pub boxes: Vec<(String, u64)>,
    pub valid_structure: bool,
    pub error: Option<String>,
}

#[derive(Debug)]
pub enum InspectReport {
    Ts(TsReport),
    Mp4(Mp4Report),
    Recording { manifest: Box<Manifest>, journal_lines_skipped: usize },
}

pub fn inspect(path: &Path) -> Result<InspectReport> {
    if path.is_dir() {
        let layout = RecordingLayout::open(path)?;
        let (manifest, skipped) = read_manifest(&layout)?;
        return Ok(InspectReport::Recording { manifest: Box::new(manifest), journal_lines_skipped: skipped });
    }
    let mut f = std::fs::File::open(path).map_err(|e| Error::io(format!("opening {}", path.display()), e))?;
    let mut head = [0u8; 8];
    let n = f.read(&mut head).map_err(|e| Error::io("reading", e))?;
    f.seek(SeekFrom::Start(0)).map_err(|e| Error::io("seeking", e))?;
    if n >= 1 && head[0] == 0x47 {
        inspect_ts(f).map(InspectReport::Ts)
    } else if n >= 8 && head[4..8].iter().all(u8::is_ascii_alphanumeric) {
        inspect_mp4(f).map(InspectReport::Mp4)
    } else {
        Err(Error::InvalidMedia(format!("{}: not an MPEG-TS or MP4 file", path.display())))
    }
}

const PCR_HZ: f64 = 90_000.0;
/// Larger PCR jumps are discontinuities, not elapsed time.
const MAX_PCR_STEP: u64 = 10 * 90_000;

pub fn inspect_ts(mut f: impl Read) -> Result<TsReport> {
    let mut r = TsReport::default();
    let mut buf = vec![0u8; TS_PACKET * 8192];
    let mut carry = 0usize;
    let mut last_cc: BTreeMap<u16, u8> = BTreeMap::new();
    let mut last_pcr: Option<u64> = None;
    let mut pcr_ticks: u64 = 0;
    loop {
        let n = f.read(&mut buf[carry..]).map_err(|e| Error::io("reading", e))?;
        r.size += n as u64;
        let avail = carry + n;
        if n == 0 && avail < TS_PACKET {
            break;
        }
        let mut i = 0usize;
        while i + TS_PACKET <= avail {
            let p = &buf[i..i + TS_PACKET];
            if p[0] != 0x47 {
                r.sync_losses += 1;
                // Resync on the next 0x47 byte.
                i += 1 + buf[i + 1..avail].iter().position(|&b| b == 0x47).unwrap_or(avail - i - 1);
                continue;
            }
            r.packets += 1;
            let pid = (u16::from(p[1] & 0x1f) << 8) | u16::from(p[2]);
            *r.pids.entry(pid).or_default() += 1;
            let afc = (p[3] >> 4) & 0x3;
            let cc = p[3] & 0x0f;
            if pid != 0x1fff && afc & 1 == 1 {
                let discontinuity_flag = afc & 2 == 2 && p[4] > 0 && p[5] & 0x80 != 0;
                if let Some(&prev) = last_cc.get(&pid)
                    && cc != prev
                    && cc != (prev + 1) & 0x0f
                    && !discontinuity_flag
                {
                    r.continuity_errors += 1;
                }
                last_cc.insert(pid, cc);
            }
            if afc & 2 == 2 && p[4] >= 7 && p[5] & 0x10 != 0 && r.pcr_pid.is_none_or(|x| x == pid) {
                r.pcr_pid = Some(pid);
                let base = (u64::from(p[6]) << 25)
                    | (u64::from(p[7]) << 17)
                    | (u64::from(p[8]) << 9)
                    | (u64::from(p[9]) << 1)
                    | (u64::from(p[10]) >> 7);
                if let Some(prev) = last_pcr {
                    match base.checked_sub(prev) {
                        Some(d) if d <= MAX_PCR_STEP => pcr_ticks += d,
                        _ => r.pcr_discontinuities += 1,
                    }
                }
                last_pcr = Some(base);
            }
            i += TS_PACKET;
        }
        buf.copy_within(i..avail, 0);
        carry = avail - i;
        if n == 0 {
            break;
        }
    }
    if last_pcr.is_some() {
        r.duration_secs = Some(pcr_ticks as f64 / PCR_HZ);
    }
    Ok(r)
}

pub fn inspect_mp4(mut f: impl Read + Seek) -> Result<Mp4Report> {
    let len = f.seek(SeekFrom::End(0)).map_err(|e| Error::io("seeking", e))?;
    let mut r = Mp4Report { size: len, valid_structure: true, ..Default::default() };
    let mut pos = 0u64;
    while pos < len {
        let mut h = [0u8; 16];
        let n = (len - pos).min(16) as usize;
        f.seek(SeekFrom::Start(pos)).map_err(|e| Error::io("seeking", e))?;
        f.read_exact(&mut h[..n]).map_err(|e| Error::io("reading", e))?;
        if n < 8 || !h[4..8].iter().all(u8::is_ascii_graphic) {
            r.valid_structure = false;
            r.error = Some(format!("invalid box header at offset {pos}"));
            break;
        }
        let kind = String::from_utf8_lossy(&h[4..8]).into_owned();
        let size = match u32::from_be_bytes(h[0..4].try_into().expect("4")) as u64 {
            0 => len - pos,
            1 if n >= 16 => u64::from_be_bytes(h[8..16].try_into().expect("8")),
            s => s,
        };
        if size < 8 || pos + size > len {
            r.valid_structure = false;
            r.error = Some(format!("box `{kind}` at offset {pos} overruns the file"));
            break;
        }
        match r.boxes.iter_mut().find(|(k, _)| *k == kind) {
            Some((_, c)) => *c += 1,
            None => r.boxes.push((kind, 1)),
        }
        pos += size;
    }
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(pid: u16, cc: u8, pcr: Option<u64>) -> [u8; TS_PACKET] {
        let mut p = [0xffu8; TS_PACKET];
        p[0] = 0x47;
        p[1] = (pid >> 8) as u8 & 0x1f;
        p[2] = pid as u8;
        match pcr {
            Some(base) => {
                p[3] = 0x30 | cc;
                p[4] = 7;
                p[5] = 0x10;
                p[6] = (base >> 25) as u8;
                p[7] = (base >> 17) as u8;
                p[8] = (base >> 9) as u8;
                p[9] = (base >> 1) as u8;
                p[10] = ((base & 1) << 7) as u8;
            }
            None => p[3] = 0x10 | cc,
        }
        p
    }

    #[test]
    fn ts_duration_and_continuity() {
        let mut data = Vec::new();
        for i in 0..11u64 {
            data.extend_from_slice(&packet(256, (i % 16) as u8, Some(i * 90_000)));
        }
        data.extend_from_slice(&packet(257, 0, None));
        data.extend_from_slice(&packet(257, 5, None)); // CC jump
        let r = inspect_ts(&data[..]).unwrap();
        assert_eq!(r.packets, 13);
        assert_eq!(r.pcr_pid, Some(256));
        assert_eq!(r.duration_secs, Some(10.0));
        assert_eq!(r.continuity_errors, 1);
        assert_eq!(r.sync_losses, 0);
    }

    #[test]
    fn ts_resyncs_after_garbage() {
        let mut data = vec![1, 2, 3];
        data.extend_from_slice(&packet(256, 0, None));
        data.extend_from_slice(&packet(256, 1, None));
        let r = inspect_ts(&data[..]).unwrap();
        assert_eq!(r.packets, 2);
        assert_eq!(r.sync_losses, 1);
    }
}
