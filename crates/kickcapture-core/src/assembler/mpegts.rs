use super::{AssemblyReport, OutputWriter, load_segment};
use crate::{
    Error, Result,
    hls::MediaType,
    storage::{RecordingLayout, SegmentRecord},
};

pub const TS_PACKET: usize = 188;

/// Structural check of an MPEG-TS buffer: length multiple of 188 and a sync
/// byte at the start of every packet. Returns the number of packets.
pub fn check_ts(buf: &[u8]) -> std::result::Result<usize, String> {
    if buf.is_empty() {
        return Err("empty".into());
    }
    if !buf.len().is_multiple_of(TS_PACKET) {
        return Err(format!("length {} is not a multiple of {TS_PACKET}", buf.len()));
    }
    if let Some(i) = buf.as_chunks::<TS_PACKET>().0.iter().position(|p| p[0] != 0x47) {
        return Err(format!("lost sync at packet {i}"));
    }
    Ok(buf.len() / TS_PACKET)
}

pub(super) fn assemble(
    layout: &RecordingLayout,
    segments: &[&SegmentRecord],
    verify: bool,
) -> Result<AssemblyReport> {
    let mut report = AssemblyReport::default();
    let path = layout.root().join(RecordingLayout::output_name(MediaType::Mpegts, 1));
    let mut out = OutputWriter::create(path)?;
    let mut buf = Vec::with_capacity(8 * 1024 * 1024);
    let mut prev: Option<(u32, u64)> = None;
    for seg in segments {
        let p = layout.segment_path(&seg.filename);
        if let Err(why) = load_segment(&p, verify.then_some(seg.checksum.as_str()), &mut buf) {
            report.unusable.push((seg.epoch, seg.sequence, why));
            continue;
        }
        if let Err(why) = check_ts(&buf) {
            // Still keep the bytes: demuxers resync, and dropping data would
            // be worse. Report it instead of hiding it.
            report.warnings.push(format!("segment {}/{}: {why}", seg.epoch, seg.sequence));
        }
        if let Some((e, s)) = prev
            && e == seg.epoch
            && seg.sequence != s + 1
        {
            report.warnings.push(format!("sequence gap before {}/{}", seg.epoch, seg.sequence));
        }
        prev = Some((seg.epoch, seg.sequence));
        out.write(&buf)?;
        out.segments += 1;
    }
    if out.segments == 0 {
        return Err(Error::Assembly("none of the recorded segments are readable".into()));
    }
    report.outputs.push(out.finish(validate_output)?);
    Ok(report)
}

/// Light validation of the assembled file: starts with a sync byte and the
/// first and last packets are aligned.
pub(crate) fn validate_output(path: &std::path::Path) -> Result<()> {
    use std::io::{Read, Seek, SeekFrom};
    let bad = |m: &str| Error::Assembly(format!("{}: {m}", path.display()));
    let mut f = std::fs::File::open(path).map_err(|e| Error::io("opening output", e))?;
    let len = f.metadata().map_err(|e| Error::io("stat output", e))?.len();
    let mut b = [0u8; 1];
    f.read_exact(&mut b).map_err(|e| Error::io("reading output", e))?;
    if b[0] != 0x47 {
        return Err(bad("does not start with a sync byte"));
    }
    if len >= TS_PACKET as u64 && len % TS_PACKET as u64 == 0 {
        f.seek(SeekFrom::Start(len - TS_PACKET as u64)).map_err(|e| Error::io("seeking output", e))?;
        f.read_exact(&mut b).map_err(|e| Error::io("reading output", e))?;
        if b[0] != 0x47 {
            return Err(bad("last packet is misaligned"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ts_checks() {
        let mut ok = vec![0u8; TS_PACKET * 3];
        for p in ok.as_chunks_mut::<TS_PACKET>().0 {
            p[0] = 0x47;
        }
        assert_eq!(check_ts(&ok), Ok(3));
        let mut bad = ok.clone();
        bad[TS_PACKET] = 0;
        assert!(check_ts(&bad).is_err());
        assert!(check_ts(&ok[..100]).is_err());
    }
}
