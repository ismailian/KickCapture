//! Just enough MPEG-TS demuxing to pull out the AAC audio track: PAT -> PMT
//! -> the ADTS AAC elementary stream (stream type 0x0F), reassembled from
//! PES packets into a byte stream of ADTS frames.

const PACKET: usize = 188;
const STREAM_TYPE_ADTS_AAC: u8 = 0x0F;

#[derive(Debug, Default)]
pub(crate) struct AudioDemuxer {
    pmt_pid: Option<u16>,
    audio_pid: Option<u16>,
    /// Payload of the PES packet being assembled.
    pes: Vec<u8>,
    in_pes: bool,
}

impl AudioDemuxer {
    /// Feeds whole TS packets (one segment); appends the audio elementary
    /// stream (ADTS frames) to `out`.
    pub(crate) fn push(&mut self, data: &[u8], out: &mut Vec<u8>) {
        for pkt in data.as_chunks::<PACKET>().0 {
            if pkt[0] != 0x47 {
                continue;
            }
            let pusi = pkt[1] & 0x40 != 0;
            let pid = (u16::from(pkt[1] & 0x1F) << 8) | u16::from(pkt[2]);
            let afc = (pkt[3] >> 4) & 0x3;
            if afc & 0x1 == 0 {
                continue; // no payload
            }
            let mut start = 4;
            if afc & 0x2 != 0 {
                start += 1 + usize::from(pkt[4]);
            }
            let Some(payload) = pkt.get(start..) else { continue };
            if pid == 0 {
                if pusi && let Some(p) = parse_pat(payload) {
                    self.pmt_pid = Some(p);
                }
            } else if Some(pid) == self.pmt_pid {
                if pusi && let Some(a) = parse_pmt(payload) {
                    self.audio_pid = Some(a);
                }
            } else if Some(pid) == self.audio_pid {
                if pusi {
                    self.flush(out);
                    self.in_pes = true;
                }
                if self.in_pes {
                    self.pes.extend_from_slice(payload);
                }
            }
        }
    }

    /// Emits the PES packet being assembled (call at the end of the stream
    /// or before a discontinuity).
    pub(crate) fn flush(&mut self, out: &mut Vec<u8>) {
        if self.in_pes
            && let Some(es) = pes_payload(&self.pes)
        {
            out.extend_from_slice(es);
        }
        self.pes.clear();
        self.in_pes = false;
    }
}

fn section(payload: &[u8]) -> Option<&[u8]> {
    let pointer = usize::from(*payload.first()?);
    let s = payload.get(1 + pointer..)?;
    let len = usize::from(u16::from(s.get(1)? & 0x0F) << 8 | u16::from(*s.get(2)?));
    s.get(..3 + len)
}

fn parse_pat(payload: &[u8]) -> Option<u16> {
    let s = section(payload)?;
    // 8 byte header, 4 byte CRC; entries of 4 bytes.
    let entries = s.get(8..s.len().checked_sub(4)?)?;
    entries.as_chunks::<4>().0.iter().find_map(|e| {
        let program = u16::from_be_bytes([e[0], e[1]]);
        (program != 0).then_some((u16::from(e[2] & 0x1F) << 8) | u16::from(e[3]))
    })
}

fn parse_pmt(payload: &[u8]) -> Option<u16> {
    let s = section(payload)?;
    let info_len = usize::from(u16::from(s.get(10)? & 0x0F) << 8 | u16::from(*s.get(11)?));
    let mut i = 12 + info_len;
    let end = s.len().checked_sub(4)?;
    while i + 5 <= end {
        let stream_type = s[i];
        let pid = (u16::from(s[i + 1] & 0x1F) << 8) | u16::from(s[i + 2]);
        let es_len = usize::from(u16::from(s[i + 3] & 0x0F) << 8 | u16::from(s[i + 4]));
        if stream_type == STREAM_TYPE_ADTS_AAC {
            return Some(pid);
        }
        i += 5 + es_len;
    }
    None
}

fn pes_payload(pes: &[u8]) -> Option<&[u8]> {
    if pes.get(..3)? != [0, 0, 1] {
        return None;
    }
    let header_len = usize::from(*pes.get(8)?);
    pes.get(9 + header_len..)
}

/// One AAC frame from an ADTS stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AdtsFrame<'a> {
    pub(crate) profile: u8,
    pub(crate) sample_rate: u32,
    pub(crate) channels: u8,
    /// Raw AAC data without the ADTS header.
    pub(crate) data: &'a [u8],
}

const SAMPLE_RATES: [u32; 13] = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350];

/// Splits an ADTS byte stream into frames, resynchronizing after damage.
pub(crate) fn adts_frames(mut data: &[u8]) -> impl Iterator<Item = AdtsFrame<'_>> {
    std::iter::from_fn(move || {
        loop {
            if data.len() < 7 {
                return None;
            }
            if data[0] != 0xFF || data[1] & 0xF6 != 0xF0 {
                data = &data[1..];
                continue;
            }
            let protection_absent = data[1] & 0x01 != 0;
            let profile = (data[2] >> 6) & 0x3;
            let sf = usize::from((data[2] >> 2) & 0xF);
            let channels = ((data[2] & 0x1) << 2) | (data[3] >> 6);
            let len = (usize::from(data[3] & 0x3) << 11) | (usize::from(data[4]) << 3) | usize::from(data[5] >> 5);
            let header = if protection_absent { 7 } else { 9 };
            let (Some(&sample_rate), true) = (SAMPLE_RATES.get(sf), len > header && len <= data.len()) else {
                data = &data[1..];
                continue;
            };
            let frame = AdtsFrame { profile, sample_rate, channels: channels.max(1), data: &data[header..len] };
            data = &data[len..];
            return Some(frame);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adts_frames_resync_after_garbage() {
        // Two 10-byte frames (7-byte header + 3 payload bytes), garbage between.
        let frame = |b: u8| {
            let len = 10usize;
            vec![
                0xFF,
                0xF1,
                (1 << 6) | (3 << 2), // AAC LC, 48 kHz
                (1 << 6) | ((len >> 11) as u8 & 0x3),
                (len >> 3) as u8,
                ((len & 0x7) as u8) << 5,
                0xFC,
                b,
                b,
                b,
            ]
        };
        let mut stream = frame(1);
        stream.extend_from_slice(&[0x00, 0xFF, 0x12]);
        stream.extend(frame(2));
        let frames: Vec<_> = adts_frames(&stream).collect();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].sample_rate, 48000);
        assert_eq!(frames[0].channels, 1);
        assert_eq!(frames[1].data, &[2, 2, 2]);
    }

    #[test]
    fn hostile_input_never_panics() {
        let mut rng = 0x1234_5678u32;
        let mut d = AudioDemuxer::default();
        for _ in 0..200 {
            let mut buf = vec![0u8; 188 * 4];
            for b in &mut buf {
                rng ^= rng << 13;
                rng ^= rng >> 17;
                rng ^= rng << 5;
                *b = rng as u8;
            }
            for i in (0..buf.len()).step_by(188) {
                buf[i] = 0x47;
            }
            let mut out = Vec::new();
            d.push(&buf, &mut out);
            d.flush(&mut out);
            let _ = adts_frames(&out).count();
        }
    }
}
