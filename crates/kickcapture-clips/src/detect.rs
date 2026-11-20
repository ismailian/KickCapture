//! Highlight detection: relative loudness and chat spikes, scored per half
//! second and combined.
//!
//! Both signals are measured against a rolling baseline (the median of the
//! surrounding ±2 minutes), so "loud" means loud for this streamer right now
//! and "busy chat" means busy for this chat. Chat reacts after the moment
//! (stream delay + reading time), so it is shifted back by `chat_lag`.

use crate::{HOP_SECONDS, chat::ChatSignal};

/// Each signal's score is capped near `MAX_SCORE`, softly (tanh), so one
/// signal cannot dominate yet a stronger moment always scores higher.
pub const MAX_SCORE: f32 = 6.0;
const BASELINE_HALF_WINDOW_S: f64 = 120.0;
const BASELINE_STRIDE: usize = 10;
/// Audio short-term window (2 s) and chat window (6 s).
const AUDIO_WINDOW_BINS: usize = 4;
const CHAT_WINDOW_BINS: usize = 12;
/// A peak is the maximum within ±3 s; keeping moments apart is `min_gap`'s job.
const PEAK_RADIUS_BINS: usize = 6;
const MIN_CHAT_MESSAGES: f32 = 3.0;

#[derive(Debug, Clone)]
pub struct DetectOptions {
    /// Seconds between a moment and chat reacting to it.
    pub chat_lag: f64,
    /// Minimum combined score (`0..=6`; 2 = clearly above normal).
    pub min_score: f32,
    pub max_clips: usize,
    /// Minimum distance between two moments.
    pub min_gap: f64,
    /// Seconds kept before / after the peak.
    pub pre: f64,
    pub post: f64,
    pub min_len: f64,
    pub max_len: f64,
}

impl Default for DetectOptions {
    fn default() -> Self {
        Self {
            chat_lag: 6.0,
            min_score: 2.0,
            max_clips: 10,
            min_gap: 60.0,
            pre: 20.0,
            post: 10.0,
            min_len: 15.0,
            max_len: 60.0,
        }
    }
}

/// A detected moment and why.
#[derive(Debug, Clone, PartialEq)]
pub struct Moment {
    /// Stream time of the peak.
    pub peak: f64,
    pub start: f64,
    pub end: f64,
    pub score: f32,
    pub audio_score: f32,
    pub chat_score: f32,
    /// Loudness above the rolling baseline at the peak (dB).
    pub loudness_above_baseline_db: f32,
    /// Chat activity right after the moment, relative to the baseline.
    pub chat_ratio: f32,
    /// Messages in the chat window after the moment.
    pub chat_messages: u32,
}

/// Per-bin scores, kept for inspection and tests.
#[derive(Debug, Clone, Default)]
pub struct Scores {
    pub audio: Vec<f32>,
    pub audio_excess_db: Vec<f32>,
    pub chat: Vec<f32>,
    pub chat_ratio: Vec<f32>,
    pub chat_messages: Vec<u32>,
    pub combined: Vec<f32>,
}

fn cap(x: f32) -> f32 {
    MAX_SCORE * (x.max(0.0) / MAX_SCORE).tanh()
}

pub fn score(loudness: &[f32], chat: Option<&ChatSignal>, opts: &DetectOptions) -> Scores {
    let n = loudness.len();
    let half = (BASELINE_HALF_WINDOW_S / HOP_SECONDS) as usize;

    // Audio: 2 s short-term loudness against the rolling median and spread.
    let short: Vec<f32> = (0..n)
        .map(|i| {
            // Centred: bins i-1 ..= i+2.
            let a = i.saturating_sub(AUDIO_WINDOW_BINS / 2 - 1);
            let b = (a + AUDIO_WINDOW_BINS).min(n);
            let e: f64 = loudness[a..b].iter().map(|&db| 10f64.powf(f64::from(db) / 10.0)).sum::<f64>() / (b - a) as f64;
            (10.0 * e.max(1e-10).log10()) as f32
        })
        .collect();
    let (base, spread) = rolling_median_mad(&short, half, |v| v > -90.0);
    let mut audio_excess_db = vec![0f32; n];
    let audio: Vec<f32> = (0..n)
        .map(|i| {
            let excess = short[i] - base[i];
            audio_excess_db[i] = excess;
            cap(excess / (spread[i] * 1.4826).max(2.0))
        })
        .collect();

    // Chat: activity in the 6 s after `t + lag`, against its rolling median.
    let mut chat_score = vec![0f32; n];
    let mut chat_ratio = vec![0f32; n];
    let mut chat_messages = vec![0u32; n];
    let chat = chat.filter(|c| !c.is_empty());
    if let Some(c) = chat {
        let lag = (opts.chat_lag / HOP_SECONDS).round() as usize;
        let window = |i: usize| (i + lag).min(c.activity.len())..(i + lag + CHAT_WINDOW_BINS).min(c.activity.len());
        let rate: Vec<f32> = (0..n).map(|i| c.activity[window(i)].iter().sum()).collect();
        let covered: Vec<bool> = (0..n).map(|i| c.covered[window(i)].iter().all(|&x| x) && !window(i).is_empty()).collect();
        let usable: Vec<f32> = rate.iter().zip(&covered).map(|(&r, &cv)| if cv { r } else { f32::NAN }).collect();
        let (cbase, _) = rolling_median_mad(&usable, half, |v| !v.is_nan());
        for i in 0..n {
            chat_messages[i] = c.messages[window(i)].iter().sum();
            if !covered[i] || rate[i] < MIN_CHAT_MESSAGES {
                continue;
            }
            let ratio = (rate[i] + 1.0) / (cbase[i].max(0.0) + 1.0);
            chat_ratio[i] = ratio;
            chat_score[i] = cap(2.0 * ratio.log2());
        }
    }

    let mix = |a: f32, c: f32| if chat.is_some() { 0.5 * a + 0.5 * c + 0.3 * a.min(c) } else { a };
    let combined = (0..n).map(|i| mix(audio[i], chat_score[i])).collect();
    Scores { audio, audio_excess_db, chat: chat_score, chat_ratio, chat_messages, combined }
}

/// Picks the strongest, well separated moments, in time order.
pub fn detect(scores: &Scores, duration: f64, opts: &DetectOptions) -> Vec<Moment> {
    let s = &scores.combined;
    let n = s.len();
    let mut peaks: Vec<usize> = (0..n)
        .filter(|&i| {
            s[i] >= opts.min_score && {
                let (a, b) = (i.saturating_sub(PEAK_RADIUS_BINS), (i + PEAK_RADIUS_BINS + 1).min(n));
                // First maximum of a plateau wins.
                s[a..b].iter().enumerate().all(|(k, &v)| v < s[i] || (v == s[i] && a + k >= i))
            }
        })
        .collect();
    peaks.sort_by(|&a, &b| s[b].total_cmp(&s[a]).then(a.cmp(&b)));
    let mut chosen: Vec<usize> = Vec::new();
    for p in peaks {
        if chosen.len() >= opts.max_clips {
            break;
        }
        let t = p as f64 * HOP_SECONDS;
        if chosen.iter().all(|&c| (c as f64 * HOP_SECONDS - t).abs() >= opts.min_gap) {
            chosen.push(p);
        }
    }
    chosen.sort_unstable();
    chosen
        .into_iter()
        .map(|i| {
            let peak = i as f64 * HOP_SECONDS + HOP_SECONDS / 2.0;
            let (start, end) = window(peak, duration, opts);
            Moment {
                peak,
                start,
                end,
                score: s[i],
                audio_score: scores.audio[i],
                chat_score: scores.chat[i],
                loudness_above_baseline_db: scores.audio_excess_db[i],
                chat_ratio: scores.chat_ratio[i],
                chat_messages: scores.chat_messages[i],
            }
        })
        .collect()
}

/// `[peak - pre, peak + post]`, kept inside the recording and within the
/// length limits.
fn window(peak: f64, duration: f64, opts: &DetectOptions) -> (f64, f64) {
    let mut start = (peak - opts.pre).max(0.0);
    let mut end = (peak + opts.post).min(duration);
    if end - start < opts.min_len {
        end = (start + opts.min_len).min(duration);
        start = (end - opts.min_len).max(0.0);
    }
    if end - start > opts.max_len {
        end = start + opts.max_len;
    }
    (start, end)
}

/// Rolling median and median absolute deviation over `±half` bins of the
/// values accepted by `keep`, sampled every few bins and held in between.
fn rolling_median_mad(v: &[f32], half: usize, keep: impl Fn(f32) -> bool) -> (Vec<f32>, Vec<f32>) {
    let n = v.len();
    let mut med = vec![0f32; n];
    let mut mad = vec![0f32; n];
    let mut window = Vec::with_capacity(2 * half + 1);
    let mut i = 0;
    while i < n {
        let (a, b) = (i.saturating_sub(half), (i + half + 1).min(n));
        window.clear();
        // Every other bin is plenty for a median and halves the cost.
        window.extend(v[a..b].iter().step_by(2).copied().filter(|&x| keep(x)));
        let (m, d) = if window.is_empty() {
            (0.0, 0.0)
        } else {
            let m = median(&mut window);
            for x in &mut window {
                *x = (*x - m).abs();
            }
            (m, median(&mut window))
        };
        let end = (i + BASELINE_STRIDE).min(n);
        med[i..end].fill(m);
        mad[i..end].fill(d);
        i = end;
    }
    (med, mad)
}

fn median(v: &mut [f32]) -> f32 {
    let mid = v.len() / 2;
    *v.select_nth_unstable_by(mid, f32::total_cmp).1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts() -> DetectOptions {
        DetectOptions::default()
    }

    #[test]
    fn loud_moments_stand_out_from_a_noisy_baseline() {
        // 10 minutes around -30 dB with ±2 dB jitter, two shouts.
        let mut l: Vec<f32> = (0..1200).map(|i| -30.0 + ((i * 7919) % 5) as f32 - 2.0).collect();
        for b in &mut l[400..406] {
            *b = -8.0;
        }
        for b in &mut l[900..904] {
            *b = -12.0;
        }
        let s = score(&l, None, &opts());
        let m = detect(&s, 600.0, &opts());
        assert_eq!(m.len(), 2, "{m:?}");
        assert!((199.0..204.0).contains(&m[0].peak), "{}", m[0].peak);
        assert!((449.0..453.0).contains(&m[1].peak), "{}", m[1].peak);
        assert!(m[0].loudness_above_baseline_db > 15.0);
        assert!((m[0].start - (m[0].peak - 20.0)).abs() < 1e-9 && (m[0].end - (m[0].peak + 10.0)).abs() < 1e-9);
    }

    #[test]
    fn a_steady_stream_yields_nothing() {
        let l: Vec<f32> = (0..1200).map(|i| -25.0 + ((i * 31) % 3) as f32).collect();
        assert!(detect(&score(&l, None, &opts()), 600.0, &opts()).is_empty());
    }

    #[test]
    fn chat_spikes_count_and_are_shifted_back() {
        let n = 1200;
        let l = vec![-30.0f32; n];
        let mut c = ChatSignal {
            activity: vec![0.0; n],
            messages: vec![0; n],
            covered: vec![true; n],
            texts: vec![Vec::new(); n],
            total_messages: 0,
        };
        // A message every 2 s, and a burst of 40 messages at t = 306..309 s.
        for i in (0..n).step_by(4) {
            c.activity[i] = 1.0;
            c.messages[i] = 1;
        }
        for i in 612..618 {
            c.activity[i] += 10.0;
            c.messages[i] += 7;
        }
        c.total_messages = 400;
        let o = DetectOptions { min_score: 1.5, ..opts() };
        let m = detect(&score(&l, Some(&c), &o), 600.0, &o);
        assert_eq!(m.len(), 1, "{m:?}");
        // The moment is before the reaction: burst at ~306 s minus the 6 s lag
        // and the 6 s window.
        assert!((294.0..306.0).contains(&m[0].peak), "{}", m[0].peak);
        assert!(m[0].chat_ratio > 4.0 && m[0].chat_messages >= 40);
    }

    #[test]
    fn chat_gaps_are_not_counted_as_spikes() {
        let n = 400;
        let l = vec![-30.0f32; n];
        let mut c = ChatSignal {
            activity: vec![5.0; n],
            messages: vec![5; n],
            covered: vec![true; n],
            texts: vec![Vec::new(); n],
            total_messages: 2000,
        };
        for b in &mut c.covered[100..200] {
            *b = false;
        }
        for b in &mut c.activity[150..160] {
            *b = 50.0;
        }
        let m = detect(&score(&l, Some(&c), &opts()), 200.0, &opts());
        assert!(m.is_empty(), "{m:?}");
    }

    #[test]
    fn moments_respect_gap_cap_and_edges() {
        let mut l = vec![-30.0f32; 400];
        for i in [10usize, 60, 100, 300, 390] {
            l[i] = -5.0;
        }
        let o = DetectOptions { max_clips: 2, ..opts() };
        let m = detect(&score(&l, None, &o), 200.0, &o);
        assert_eq!(m.len(), 2);
        assert!(m.windows(2).all(|w| w[1].peak - w[0].peak >= 60.0));
        let o = DetectOptions { max_clips: 10, min_gap: 1.0, ..opts() };
        for x in detect(&score(&l, None, &o), 200.0, &o) {
            assert!(x.start >= 0.0 && x.end <= 200.0 && x.end - x.start >= 15.0 - 1e-9, "{x:?}");
        }
    }
}
