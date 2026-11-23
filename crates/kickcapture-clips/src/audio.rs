//! The recording's audio on the stream timeline: loudness per
//! [`HOP_SECONDS`] for detection, and mono samples of a time range for
//! transcription.
//!
//! Audio is decoded segment by segment with one continuous AAC decoder; each
//! segment's samples are placed from that segment's start, so small duration
//! mismatches never accumulate.

use std::{
    io::{Read, Seek, SeekFrom},
    ops::Range,
};

use symphonia::core::{
    audio::SampleBuffer,
    codecs::{CODEC_TYPE_AAC, CodecParameters, Decoder, DecoderOptions},
    formats::Packet,
};

use crate::{
    Error, HOP_SECONDS, Result,
    timeline::Timeline,
    ts::{AudioDemuxer, adts_frames},
};

/// A decoder and the stream format (profile, rate, channels) it was made for.
type FormatDecoder = (Box<dyn Decoder>, (u8, u32, u8));

/// Level reported for silence and for stretches without audio.
pub const SILENCE_DB: f32 = -100.0;

/// Decodes the segments `spans` (indices into the timeline) and calls
/// `sink(stream_time, mono_sample, sample_rate)` for every sample.
fn decode(timeline: &Timeline, spans: Range<usize>, mut sink: impl FnMut(f64, f32, u32)) -> Result<()> {
    let mut file = std::fs::File::open(&timeline.output)
        .map_err(|e| Error::io(format!("opening {}", timeline.output.display()), e))?;
    let mut demux = AudioDemuxer::default();
    let mut decoder: Option<FormatDecoder> = None;
    let mut buf = Vec::new();
    let mut es = Vec::new();
    let mut decoded_frames = 0u64;
    let mut failures = 0u64;
    for span in timeline.spans.get(spans).unwrap_or_default() {
        buf.resize(span.size as usize, 0);
        file.seek(SeekFrom::Start(span.offset))
            .and_then(|_| file.read_exact(&mut buf))
            .map_err(|e| Error::io("reading the recording", e))?;
        es.clear();
        demux.push(&buf, &mut es);
        demux.flush(&mut es);
        let mut sample_index = 0u64;
        for frame in adts_frames(&es) {
            let format = (frame.profile, frame.sample_rate, frame.channels);
            if decoder.as_ref().is_none_or(|(_, f)| *f != format) {
                decoder = Some((make_decoder(format)?, format));
            }
            let Some((dec, _)) = decoder.as_mut() else { continue };
            let packet = Packet::new_from_slice(0, sample_index, 1024, frame.data);
            let decoded = match dec.decode(&packet) {
                Ok(d) => d,
                Err(_) => {
                    // A damaged frame: skip it, keep the timing.
                    failures += 1;
                    sample_index += 1024;
                    continue;
                }
            };
            let spec = *decoded.spec();
            let frames = decoded.frames() as u64;
            let mut samples = SampleBuffer::<f32>::new(decoded.capacity() as u64, spec);
            samples.copy_interleaved_ref(decoded);
            let channels = spec.channels.count().max(1);
            let rate = spec.rate.max(1);
            for (i, chunk) in samples.samples().chunks_exact(channels).enumerate() {
                let t = span.start + (sample_index + i as u64) as f64 / f64::from(rate);
                if t >= span.end() + 0.25 {
                    break; // audio running past its segment: ignore the overhang
                }
                sink(t, chunk.iter().sum::<f32>() / channels as f32, rate);
            }
            sample_index += frames;
            decoded_frames += 1;
        }
    }
    if decoded_frames == 0 {
        return Err(Error::Audio("the recording has no decodable AAC audio".into()));
    }
    if failures > 0 {
        tracing::debug!(failures, "skipped damaged audio frames");
    }
    Ok(())
}

/// Mean loudness (dBFS) of each half-second bin of the stream timeline.
pub fn loudness(timeline: &Timeline) -> Result<Vec<f32>> {
    let bins = (timeline.duration / HOP_SECONDS).ceil() as usize;
    let mut energy = vec![0f64; bins];
    let mut count = vec![0u64; bins];
    decode(timeline, 0..timeline.spans.len(), |t, s, _| {
        let bin = (t / HOP_SECONDS) as usize;
        if let Some(e) = energy.get_mut(bin) {
            *e += f64::from(s * s);
            count[bin] += 1;
        }
    })?;
    Ok(energy
        .iter()
        .zip(&count)
        .map(|(&e, &n)| if n == 0 || e <= 0.0 { SILENCE_DB } else { (10.0 * (e / n as f64).log10()).max(f64::from(SILENCE_DB)) as f32 })
        .collect())
}

const LOUDNESS_CACHE: &str = ".loudness";
const LOUDNESS_MAGIC: &[u8; 4] = b"KCL1";

/// [`loudness`], cached in `<dir>/.loudness` (keyed by the size of
/// recording.ts and the timeline length), so the AI analysis and the clip
/// cutter decode the audio only once.
pub fn loudness_cached(timeline: &Timeline, dir: &std::path::Path) -> Result<Vec<f32>> {
    let path = dir.join(LOUDNESS_CACHE);
    let size = std::fs::metadata(&timeline.output).map(|m| m.len()).unwrap_or(0);
    let bins = (timeline.duration / HOP_SECONDS).ceil() as usize;
    if let Ok(b) = std::fs::read(&path)
        && b.len() == 16 + 4 * bins
        && &b[..4] == LOUDNESS_MAGIC
        && b[4..12] == size.to_le_bytes()
        && b[12..16] == (bins as u32).to_le_bytes()
    {
        return Ok(b[16..].as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect());
    }
    let l = loudness(timeline)?;
    let mut b = Vec::with_capacity(16 + 4 * l.len());
    b.extend_from_slice(LOUDNESS_MAGIC);
    b.extend_from_slice(&size.to_le_bytes());
    b.extend_from_slice(&(l.len() as u32).to_le_bytes());
    for v in &l {
        b.extend_from_slice(&v.to_le_bytes());
    }
    if let Err(e) = kickcapture_core::util::write_atomic(&path, &b) {
        tracing::debug!(error = %e, "could not cache loudness");
    }
    Ok(l)
}

/// Mono audio of the segments `spans`: the samples, their rate, and the
/// stream time of the first sample.
#[derive(Debug, Clone)]
pub struct MonoAudio {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
    pub start: f64,
}

impl MonoAudio {
    pub fn duration(&self) -> f64 {
        self.samples.len() as f64 / f64::from(self.sample_rate.max(1))
    }
}

/// Decodes the segments `spans` to mono samples placed on a continuous grid
/// starting at the first segment (gaps inside the range are silence).
pub fn mono(timeline: &Timeline, spans: Range<usize>) -> Result<MonoAudio> {
    let start = timeline.spans.get(spans.start).map_or(0.0, |s| s.start);
    let mut samples = Vec::new();
    let mut sample_rate = 0;
    decode(timeline, spans, |t, s, rate| {
        if sample_rate == 0 {
            sample_rate = rate;
        }
        let i = ((t - start) * f64::from(sample_rate)).round();
        if i < 0.0 {
            return;
        }
        let i = i as usize;
        if i >= samples.len() {
            samples.resize(i + 1, 0.0);
        }
        samples[i] = s;
    })?;
    Ok(MonoAudio { samples, sample_rate: sample_rate.max(1), start })
}

/// Converts `samples` from `from` Hz to `to` Hz with a windowed-sinc
/// (Hann) low-pass, good enough for speech recognition.
pub fn resample(samples: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to || samples.is_empty() || from == 0 || to == 0 {
        return samples.to_vec();
    }
    const HALF_TAPS: f64 = 16.0;
    let ratio = f64::from(to) / f64::from(from);
    // Below the new Nyquist frequency when downsampling.
    let cutoff = ratio.min(1.0) * 0.94;
    let half = HALF_TAPS / cutoff;
    let n_out = (samples.len() as f64 * ratio).floor() as usize;
    let mut out = Vec::with_capacity(n_out);
    for n in 0..n_out {
        let center = n as f64 / ratio;
        let (a, b) = ((center - half).ceil().max(0.0) as usize, ((center + half).floor() as usize).min(samples.len() - 1));
        let (mut acc, mut norm) = (0.0f64, 0.0f64);
        for (k, &x) in samples.iter().enumerate().take(b + 1).skip(a) {
            let d = center - k as f64;
            let sinc = if d.abs() < 1e-9 { 1.0 } else { (std::f64::consts::PI * cutoff * d).sin() / (std::f64::consts::PI * cutoff * d) };
            let w = 0.5 + 0.5 * (std::f64::consts::PI * d / half).cos();
            let h = sinc * w;
            acc += f64::from(x) * h;
            norm += h;
        }
        out.push(if norm.abs() > 1e-12 { (acc / norm) as f32 } else { 0.0 });
    }
    out
}

fn make_decoder((profile, rate, channels): (u8, u32, u8)) -> Result<Box<dyn Decoder>> {
    let sf_index = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350]
        .iter()
        .position(|&r| r == rate)
        .unwrap_or(3) as u8;
    // AudioSpecificConfig: object type (5) | frequency index (4) | channels (4) | 0 (3).
    let object_type = profile + 1;
    let asc = [(object_type << 3) | (sf_index >> 1), ((sf_index & 1) << 7) | (channels << 3)];
    let mut params = CodecParameters::new();
    params.for_codec(CODEC_TYPE_AAC).with_sample_rate(rate).with_extra_data(Box::new(asc));
    symphonia::default::get_codecs()
        .make(&params, &DecoderOptions::default())
        .map_err(|e| Error::Audio(format!("no AAC decoder: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(freq: f64, rate: u32, secs: f64) -> Vec<f32> {
        (0..(f64::from(rate) * secs) as usize).map(|i| (2.0 * std::f64::consts::PI * freq * i as f64 / f64::from(rate)).sin() as f32 * 0.5).collect()
    }

    fn rms(v: &[f32]) -> f64 {
        (v.iter().map(|&x| f64::from(x) * f64::from(x)).sum::<f64>() / v.len() as f64).sqrt()
    }

    #[test]
    fn resampling_keeps_speech_and_removes_aliases() {
        // 1 kHz passes at the same level; 12 kHz (above 8 kHz) is filtered out.
        let speech = resample(&tone(1000.0, 48_000, 0.5), 48_000, 16_000);
        assert_eq!(speech.len(), 8000);
        let inner = &speech[200..7800];
        assert!((rms(inner) - 0.5 / 2f64.sqrt()).abs() < 0.02, "{}", rms(inner));
        let alias = resample(&tone(12_000.0, 48_000, 0.5), 48_000, 16_000);
        assert!(rms(&alias[200..7800]) < 0.02, "{}", rms(&alias[200..7800]));
        assert_eq!(resample(&[0.1, 0.2], 16_000, 16_000), [0.1, 0.2]);
        assert_eq!(resample(&tone(440.0, 44_100, 1.0), 44_100, 16_000).len(), 16_000);
    }
}
