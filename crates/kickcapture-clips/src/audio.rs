//! Loudness of the recording's audio, per [`HOP_SECONDS`], on the stream
//! timeline. Audio is decoded segment by segment with one continuous AAC
//! decoder; each segment's samples are placed from that segment's start, so
//! small duration mismatches never accumulate.

use std::io::{Read, Seek, SeekFrom};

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

/// Mean loudness (dBFS) of each half-second bin of the stream timeline.
pub fn loudness(timeline: &Timeline) -> Result<Vec<f32>> {
    let bins = (timeline.duration / HOP_SECONDS).ceil() as usize;
    let mut energy = vec![0f64; bins];
    let mut count = vec![0u64; bins];
    let mut file = std::fs::File::open(&timeline.output)
        .map_err(|e| Error::io(format!("opening {}", timeline.output.display()), e))?;
    let mut demux = AudioDemuxer::default();
    let mut decoder: Option<FormatDecoder> = None;
    let mut buf = Vec::new();
    let mut es = Vec::new();
    let mut decoded_frames = 0u64;
    let mut failures = 0u64;
    for span in &timeline.spans {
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
            let rate = f64::from(spec.rate.max(1));
            for (i, chunk) in samples.samples().chunks_exact(channels).enumerate() {
                let t = span.start + (sample_index + i as u64) as f64 / rate;
                if t >= span.end() + 0.25 {
                    break; // audio running past its segment: ignore the overhang
                }
                let bin = (t / HOP_SECONDS) as usize;
                let Some(e) = energy.get_mut(bin) else { break };
                let mono = chunk.iter().sum::<f32>() / channels as f32;
                *e += f64::from(mono * mono);
                count[bin] += 1;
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
    Ok(energy
        .iter()
        .zip(&count)
        .map(|(&e, &n)| if n == 0 || e <= 0.0 { SILENCE_DB } else { (10.0 * (e / n as f64).log10()).max(f64::from(SILENCE_DB)) as f32 })
        .collect())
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
