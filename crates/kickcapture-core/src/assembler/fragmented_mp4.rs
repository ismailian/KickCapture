use std::collections::HashMap;

use super::{AssemblyReport, OutputWriter, load_segment};
use crate::{
    Error, Result,
    hls::MediaType,
    storage::{Manifest, RecordingLayout, SegmentRecord},
};

/// Walks top-level ISO-BMFF boxes. Returns their four-character types, or an
/// error if the box sizes do not tile the buffer exactly.
pub fn walk_boxes(buf: &[u8]) -> std::result::Result<Vec<[u8; 4]>, String> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < buf.len() {
        if buf.len() - pos < 8 {
            return Err(format!("truncated box header at {pos}"));
        }
        let size32 = u32::from_be_bytes(buf[pos..pos + 4].try_into().expect("4 bytes")) as u64;
        let mut kind = [0u8; 4];
        kind.copy_from_slice(&buf[pos + 4..pos + 8]);
        if !kind.iter().all(|b| b.is_ascii_graphic()) {
            return Err(format!("invalid box type at {pos}"));
        }
        let size = match size32 {
            0 => (buf.len() - pos) as u64,
            1 => {
                if buf.len() - pos < 16 {
                    return Err(format!("truncated largesize at {pos}"));
                }
                u64::from_be_bytes(buf[pos + 8..pos + 16].try_into().expect("8 bytes"))
            }
            s => s,
        };
        if size < 8 || size > (buf.len() - pos) as u64 {
            return Err(format!("box `{}` at {pos} has invalid size {size}", String::from_utf8_lossy(&kind)));
        }
        out.push(kind);
        pos += size as usize;
    }
    Ok(out)
}

pub(super) fn assemble(
    layout: &RecordingLayout,
    manifest: &Manifest,
    segments: &[&SegmentRecord],
    verify: bool,
) -> Result<AssemblyReport> {
    let mut report = AssemblyReport::default();
    let inits: HashMap<&str, _> = manifest.inits.iter().map(|i| (i.id.as_str(), i)).collect();
    let mut buf = Vec::with_capacity(8 * 1024 * 1024);
    let mut current: Option<(String, OutputWriter)> = None;
    let mut part = 0usize;

    for seg in segments {
        let Some(init_id) = seg.init.as_deref() else {
            report.unusable.push((seg.epoch, seg.sequence, "fragment without initialization section".into()));
            continue;
        };
        let Some(init) = inits.get(init_id) else {
            report.unusable.push((seg.epoch, seg.sequence, "initialization section was not captured".into()));
            continue;
        };
        if current.as_ref().is_none_or(|(id, _)| id != init_id) {
            let mut init_buf = Vec::new();
            if let Err(why) =
                load_segment(&layout.segment_path(&init.filename), verify.then_some(init.checksum.as_str()), &mut init_buf)
            {
                report.unusable.push((seg.epoch, seg.sequence, format!("initialization section: {why}")));
                continue;
            }
            if let Some((_, w)) = current.take() {
                report.outputs.push(w.finish(validate_output)?);
            }
            part += 1;
            let mut w = OutputWriter::create(layout.root().join(RecordingLayout::output_name(MediaType::Fmp4, part)))?;
            w.write(&init_buf)?;
            if part > 1 {
                report.warnings.push(format!(
                    "initialization section changed at {}/{}: started output part {part}",
                    seg.epoch, seg.sequence
                ));
            }
            current = Some((init_id.to_owned(), w));
        }
        if let Err(why) = load_segment(&layout.segment_path(&seg.filename), verify.then_some(seg.checksum.as_str()), &mut buf)
        {
            report.unusable.push((seg.epoch, seg.sequence, why));
            continue;
        }
        if let Err(why) = walk_boxes(&buf) {
            report.unusable.push((seg.epoch, seg.sequence, why));
            continue;
        }
        let (_, w) = current.as_mut().expect("writer initialized above");
        w.write(&buf)?;
        w.segments += 1;
    }
    match current {
        Some((_, w)) => report.outputs.push(w.finish(validate_output)?),
        None if report.outputs.is_empty() => {
            return Err(Error::Assembly("no usable fragmented MP4 data".into()));
        }
        None => {}
    }
    Ok(report)
}

fn validate_output(path: &std::path::Path) -> Result<()> {
    // Outputs are bounded by the recording size; checking the box structure
    // needs only the headers, so stream through the file box by box.
    use std::io::{Read, Seek, SeekFrom};
    let bad = |m: String| Error::Assembly(format!("{}: {m}", path.display()));
    let mut f = std::fs::File::open(path).map_err(|e| Error::io("opening output", e))?;
    let len = f.metadata().map_err(|e| Error::io("stat output", e))?.len();
    let mut pos = 0u64;
    let mut first = true;
    while pos < len {
        let mut h = [0u8; 16];
        let n = (len - pos).min(16) as usize;
        f.seek(SeekFrom::Start(pos)).map_err(|e| Error::io("seeking output", e))?;
        f.read_exact(&mut h[..n]).map_err(|e| Error::io("reading output", e))?;
        if n < 8 {
            return Err(bad(format!("truncated box at {pos}")));
        }
        if first && &h[4..8] != b"ftyp" && &h[4..8] != b"styp" {
            return Err(bad("does not start with ftyp".into()));
        }
        first = false;
        let size = match u32::from_be_bytes(h[0..4].try_into().expect("4")) as u64 {
            0 => len - pos,
            1 if n >= 16 => u64::from_be_bytes(h[8..16].try_into().expect("8")),
            s => s,
        };
        if size < 8 || pos + size > len {
            return Err(bad(format!("invalid box size at {pos}")));
        }
        pos += size;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bx(kind: &[u8; 4], payload: usize) -> Vec<u8> {
        let mut v = ((8 + payload) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(kind);
        v.resize(8 + payload, 0);
        v
    }

    #[test]
    fn walks_boxes() {
        let mut buf = bx(b"moof", 10);
        buf.extend(bx(b"mdat", 100));
        assert_eq!(walk_boxes(&buf).unwrap(), [*b"moof", *b"mdat"]);
        buf.pop();
        assert!(walk_boxes(&buf).is_err());
    }
}
