//! Offline processing for pads: time-stretching without changing pitch
//! (Tempo and Fit To Time), reverb, and finding a seamless loop near the
//! end of a track (AutoLoop Tail).
//!
//! All of this runs on the control side, never on the audio thread; the
//! results are ordinary buffers the engine plays. Nothing here changes a
//! file on disk.

use sbj_engine::AudioBuffer;

/// Fastest and slowest speeds [`stretch`] accepts.
pub const MIN_SPEED: f64 = 0.5;
pub const MAX_SPEED: f64 = 2.0;

fn channels(buffer: &AudioBuffer) -> usize {
    usize::from(buffer.channels())
}

/// Mono mix of a buffer.
fn mono(buffer: &AudioBuffer) -> Vec<f32> {
    let ch = channels(buffer);
    buffer
        .data()
        .chunks_exact(ch)
        .map(|f| f.iter().sum::<f32>() / ch as f32)
        .collect()
}

/// Plays `input` `speed` times as fast (2.0 = half the length) without
/// changing its pitch, by WSOLA (waveform-similarity overlap-add): short
/// windowed grains are taken from the input at the new rate, each nudged
/// (up to ~12 ms) to where it best continues the previous one, and
/// overlap-added. Clean for modest changes (±15 %); bigger ones are
/// audible, as with any stretcher.
pub fn stretch(input: &AudioBuffer, speed: f64) -> AudioBuffer {
    let speed = if speed.is_finite() {
        speed.clamp(MIN_SPEED, MAX_SPEED)
    } else {
        1.0
    };
    let rate = input.sample_rate();
    let ch = channels(input);
    let n = input.frames() as usize;
    if (speed - 1.0).abs() < 1e-4 || n == 0 {
        return input.clone();
    }

    // ~46 ms grains, half overlapping; ±12 ms search.
    let win = ((f64::from(rate) * 0.046) as usize / 2 * 2).max(64);
    let hop = win / 2;
    let tol = (f64::from(rate) * 0.012) as usize;
    let window: Vec<f32> = (0..win)
        .map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / win as f32).cos())
        .collect();

    let out_len = (n as f64 / speed).round() as usize;
    let data = input.data();
    let reference = mono(input);
    let mut out = vec![0.0f32; (out_len + win) * ch];
    let mut weight = vec![0.0f32; out_len + win];

    // Input frame `i`, or silence past the ends.
    let frame = |i: isize, c: usize| -> f32 {
        if i < 0 || i as usize >= n {
            0.0
        } else {
            data[i as usize * ch + c]
        }
    };
    let at = |i: isize| -> f32 {
        if i < 0 || i as usize >= n {
            0.0
        } else {
            reference[i as usize]
        }
    };

    let mut previous: isize = 0;
    let mut out_pos = 0usize;
    let mut first = true;
    while out_pos < out_len {
        let nominal = (out_pos as f64 * speed).round() as isize;
        let chosen = if first {
            first = false;
            0
        } else {
            // Match the grain's start to how the previous grain would
            // have carried on (`previous + hop`).
            let natural = previous + hop as isize;
            let score = |c: isize, stride: usize| -> f32 {
                let (mut dot, mut energy) = (0.0f32, 1e-9f32);
                let mut i = 0;
                while i < hop {
                    let a = at(natural + i as isize);
                    let b = at(c + i as isize);
                    dot += a * b;
                    energy += b * b;
                    i += stride;
                }
                dot / energy.sqrt()
            };
            let mut best = nominal;
            let mut best_score = f32::MIN;
            let mut d = -(tol as isize);
            while d <= tol as isize {
                let s = score(nominal + d, 4);
                if s > best_score {
                    best_score = s;
                    best = nominal + d;
                }
                d += 2;
            }
            // Refine at full resolution (scores at a different stride
            // aren't comparable, so start afresh).
            let coarse = best;
            let mut fine = f32::MIN;
            for d in -2..=2 {
                let s = score(coarse + d, 1);
                if s > fine {
                    fine = s;
                    best = coarse + d;
                }
            }
            best
        };
        for (i, w) in window.iter().enumerate() {
            let o = out_pos + i;
            for c in 0..ch {
                out[o * ch + c] += frame(chosen + i as isize, c) * w;
            }
            weight[o] += w;
        }
        previous = chosen;
        out_pos += hop;
    }

    out.truncate(out_len * ch);
    for (f, w) in out.chunks_exact_mut(ch).zip(&weight) {
        if *w > 1e-3 {
            for s in f {
                *s /= w;
            }
        }
    }
    AudioBuffer::from_interleaved(rate, input.channels(), out).unwrap_or_else(|_| input.clone())
}

/// A Schroeder–Moorer ("Freeverb") reverb: eight damped comb filters and
/// four all-passes per channel, the right channel slightly detuned.
struct Freeverb {
    combs: Vec<(Vec<f32>, usize, f32)>,
    allpasses: Vec<(Vec<f32>, usize)>,
    feedback: f32,
    damp: f32,
}

impl Freeverb {
    fn new(rate: u32, size: f32, spread: usize) -> Self {
        let scale = f64::from(rate) / 44_100.0;
        let len = |t: usize| (((t + spread) as f64 * scale) as usize).max(1);
        Self {
            combs: [1116, 1188, 1277, 1356, 1422, 1491, 1557, 1617]
                .iter()
                .map(|&t| (vec![0.0; len(t)], 0, 0.0))
                .collect(),
            allpasses: [556, 441, 341, 225]
                .iter()
                .map(|&t| (vec![0.0; len(t)], 0))
                .collect(),
            feedback: 0.7 + 0.28 * size,
            damp: 0.25,
        }
    }

    fn process(&mut self, input: f32) -> f32 {
        let mut out = 0.0;
        for (buffer, index, store) in &mut self.combs {
            let y = buffer[*index];
            *store = y * (1.0 - self.damp) + *store * self.damp;
            buffer[*index] = input + *store * self.feedback;
            *index = (*index + 1) % buffer.len();
            out += y;
        }
        for (buffer, index) in &mut self.allpasses {
            let delayed = buffer[*index];
            buffer[*index] = out + delayed * 0.5;
            out = delayed - out;
            *index = (*index + 1) % buffer.len();
        }
        out
    }
}

/// Adds reverb: `mix` 0–1 (wet share), `size` 0–1 (small room to hall).
/// The result is longer than the input by the reverb's tail.
pub fn reverb(input: &AudioBuffer, mix: f32, size: f32) -> AudioBuffer {
    let mix = if mix.is_finite() {
        mix.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let size = if size.is_finite() {
        size.clamp(0.0, 1.0)
    } else {
        0.5
    };
    if mix <= 0.0 {
        return input.clone();
    }
    let rate = input.sample_rate();
    let ch = channels(input);
    let n = input.frames() as usize;
    let tail = (f64::from(rate) * (1.5 + 4.5 * f64::from(size))) as usize;
    let data = input.data();
    let mut verbs: Vec<Freeverb> = (0..ch).map(|c| Freeverb::new(rate, size, c * 23)).collect();
    let mut out = vec![0.0f32; (n + tail) * ch];
    let input_gain = 0.015;
    let wet = mix * 3.0;
    let dry = 1.0 - mix;
    for f in 0..n + tail {
        // Each channel's reverb hears the mono mix, so a mono file gets a
        // full reverb and a stereo one stays balanced.
        let source = if f < n {
            data[f * ch..(f + 1) * ch].iter().sum::<f32>() / ch as f32
        } else {
            0.0
        };
        for (c, verb) in verbs.iter_mut().enumerate() {
            let x = if f < n { data[f * ch + c] } else { 0.0 };
            out[f * ch + c] = x * dry + verb.process(source * input_gain) * wet;
        }
    }
    // Trim the silent end of the tail.
    let threshold = 10f32.powf(-70.0 / 20.0);
    let mut end = n + tail;
    while end > n
        && out[(end - 1) * ch..end * ch]
            .iter()
            .all(|s| s.abs() < threshold)
    {
        end -= 1;
    }
    out.truncate(end * ch);
    AudioBuffer::from_interleaved(rate, input.channels(), out).unwrap_or_else(|_| input.clone())
}

/// A loop found near the end of a track: playing on from `end` jumps back
/// to `start` (sample frames), seamlessly.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TailLoop {
    pub start: u64,
    pub end: u64,
    /// How alike the music before the two points is, 0–1 (above ~0.8
    /// sounds seamless).
    pub score: f32,
}

/// Below this a loop isn't offered.
pub const MIN_LOOP_SCORE: f32 = 0.75;

/// Analysis frames: 10 ms.
const FRAME_SECONDS: f64 = 0.01;

/// Per-frame loudness and "brightness" (loudness of the first
/// difference), in dB.
fn features(signal: &[f32], frame: usize) -> (Vec<f32>, Vec<f32>) {
    let to_db = |sum: f32, n: usize| 10.0 * (sum / n as f32 + 1e-10).log10();
    let mut level = Vec::new();
    let mut bright = Vec::new();
    for chunk in signal.chunks(frame) {
        let energy: f32 = chunk.iter().map(|s| s * s).sum();
        let diff: f32 = chunk.windows(2).map(|w| (w[1] - w[0]).powi(2)).sum();
        level.push(to_db(energy, chunk.len()));
        bright.push(to_db(diff, chunk.len().max(2) - 1));
    }
    (level, bright)
}

/// Pearson correlation of `a[i..i+n]` with `a[j..j+n]` (and the same for
/// `b`), averaged.
fn similarity(a: &[f32], b: &[f32], i: usize, j: usize, n: usize) -> f32 {
    let corr = |x: &[f32]| -> f32 {
        let (p, q) = (&x[i..i + n], &x[j..j + n]);
        let mp = p.iter().sum::<f32>() / n as f32;
        let mq = q.iter().sum::<f32>() / n as f32;
        let (mut num, mut dp, mut dq) = (0.0, 0.0, 0.0);
        for (u, v) in p.iter().zip(q) {
            let (u, v) = (u - mp, v - mq);
            num += u * v;
            dp += u * u;
            dq += v * v;
        }
        if dp < 1e-6 || dq < 1e-6 {
            0.0
        } else {
            num / (dp * dq).sqrt()
        }
    };
    0.5 * (corr(a) + corr(b))
}

/// Finds the longest seamless loop in the last `window_seconds` of
/// `input`, ending before any fade-out or trailing silence. `None` if
/// nothing loops convincingly (see [`MIN_LOOP_SCORE`]).
pub fn find_tail_loop(input: &AudioBuffer, window_seconds: f64) -> Option<TailLoop> {
    let rate = f64::from(input.sample_rate());
    let signal = mono(input);
    let frame = (rate * FRAME_SECONDS) as usize;
    let (level, bright) = features(&signal, frame);
    let frames = level.len();
    let context = (3.0 / FRAME_SECONDS) as usize; // 3 s of music before each point
    let min_loop = (3.0 / FRAME_SECONDS) as usize;
    let window = (window_seconds.max(5.0) / FRAME_SECONDS) as usize;
    let window_start = frames.saturating_sub(window);

    // The fade-out: loudness smoothed over 1 s (so notes and beats don't
    // count), and the last point still within 1.5 dB of the window's
    // typical level, less half a second to stay clear of it.
    let smooth_span = (1.0 / FRAME_SECONDS) as usize;
    let energy: Vec<f64> = level
        .iter()
        .map(|db| 10f64.powf(f64::from(*db) / 10.0))
        .collect();
    let mut running = vec![0.0f64; frames + 1];
    for (i, e) in energy.iter().enumerate() {
        running[i + 1] = running[i] + e;
    }
    let smoothed: Vec<f32> = (0..frames)
        .map(|f| {
            let lo = f.saturating_sub(smooth_span / 2);
            let hi = (f + smooth_span / 2).min(frames);
            let mean = (running[hi] - running[lo]) / (hi - lo).max(1) as f64;
            (10.0 * (mean + 1e-10).log10()) as f32
        })
        .collect();
    let mut sorted: Vec<f32> = smoothed[window_start..].to_vec();
    sorted.sort_by(f32::total_cmp);
    let typical = *sorted.get(sorted.len() / 2)?;
    let fade_start = (window_start..frames)
        .rev()
        .find(|&f| smoothed[f] >= typical - 1.5)?
        .saturating_sub(smooth_span / 2);
    if typical < -60.0 || fade_start < window_start + min_loop {
        return None;
    }

    let mut best: Option<(f32, f32, usize, usize)> = None; // (rank, score, s, e)
    let longest = fade_start.saturating_sub(window_start.max(context));
    let e_lowest = fade_start.saturating_sub((1.0 / FRAME_SECONDS) as usize);
    let mut e = fade_start;
    while e >= e_lowest && e >= context + min_loop {
        let mut length = min_loop;
        while length <= longest && e >= length + context && e - length >= window_start {
            let s = e - length;
            let score = similarity(&level, &bright, s - context, e - context, context);
            // Prefer longer loops when they're nearly as good.
            let rank = score + 0.04 * (length as f32 / longest.max(1) as f32);
            if best.is_none_or(|b| rank > b.0) {
                best = Some((rank, score, s, e));
            }
            length += 1;
        }
        if e < 5 {
            break;
        }
        e -= 5;
    }
    let (_, score, s, e) = best?;
    if score < MIN_LOOP_SCORE {
        return None;
    }

    // Line the two points up to the sample: shift the start so the
    // waveform before it matches the waveform before the end.
    let end = (e * frame) as isize;
    let rough = (s * frame) as isize;
    let span = 2048isize;
    let reach = frame as isize;
    let sample = |i: isize| -> f32 {
        if i < 0 || i as usize >= signal.len() {
            0.0
        } else {
            signal[i as usize]
        }
    };
    let mut start = rough;
    let mut best_corr = f32::MIN;
    for d in -reach..=reach {
        let c = rough + d;
        let (mut dot, mut energy) = (0.0f32, 1e-9f32);
        for i in -span..0 {
            let b = sample(c + i);
            dot += sample(end + i) * b;
            energy += b * b;
        }
        let corr = dot / energy.sqrt();
        if corr > best_corr {
            best_corr = corr;
            start = c;
        }
    }
    Some(TailLoop {
        start: start.max(0) as u64,
        end: end as u64,
        score,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    fn buffer(data: Vec<f32>, ch: u16) -> AudioBuffer {
        AudioBuffer::from_interleaved(RATE, ch, data).unwrap()
    }

    fn sine(hz: f32, seconds: f32) -> Vec<f32> {
        (0..(seconds * RATE as f32) as usize)
            .map(|i| (2.0 * std::f32::consts::PI * hz * i as f32 / RATE as f32).sin() * 0.5)
            .collect()
    }

    /// Zero-crossings per second ≈ 2 × frequency.
    fn pitch(signal: &[f32]) -> f32 {
        let crossings = signal
            .windows(2)
            .filter(|w| w[0] < 0.0 && w[1] >= 0.0)
            .count();
        crossings as f32 / (signal.len() as f32 / RATE as f32)
    }

    #[test]
    fn stretching_changes_length_not_pitch() {
        let input = buffer(sine(440.0, 2.0), 1);
        for speed in [0.8, 1.25, 1.5] {
            let out = stretch(&input, speed);
            let expected = (input.frames() as f64 / speed).round() as u64;
            assert_eq!(out.frames(), expected, "speed {speed}");
            let middle = &out.data()[4_800..out.data().len() - 4_800];
            let hz = pitch(middle);
            assert!((hz - 440.0).abs() < 6.0, "speed {speed}: {hz} Hz");
            let peak = middle.iter().fold(0.0f32, |m, s| m.max(s.abs()));
            assert!((0.4..0.6).contains(&peak), "speed {speed}: level {peak}");
        }
        // Stereo stays stereo; 1.0 is untouched.
        let stereo = buffer(
            sine(440.0, 1.0).into_iter().flat_map(|s| [s, -s]).collect(),
            2,
        );
        let out = stretch(&stereo, 1.1);
        assert_eq!(out.channels(), 2);
        assert_eq!(stretch(&stereo, 1.0), stereo);
    }

    #[test]
    fn reverb_adds_a_tail_and_keeps_the_dry_sound() {
        let mut click = vec![0.0f32; RATE as usize / 2];
        click[0] = 1.0;
        let input = buffer(click, 1);
        let out = reverb(&input, 0.3, 0.6);
        assert!(out.frames() > input.frames(), "a tail was added");
        assert!((out.data()[0] - 0.7).abs() < 0.01, "dry part");
        let late: f32 = out.data()[RATE as usize / 4..RATE as usize / 2]
            .iter()
            .map(|s| s.abs())
            .sum();
        assert!(late > 0.01, "the room rings on");
        assert_eq!(reverb(&input, 0.0, 0.5), input, "no mix: unchanged");
    }

    /// A riff: four notes of 0.25 s, repeated, with a 4 s fade at the end.
    fn riff(seconds: f32, fade: f32) -> Vec<f32> {
        let notes = [220.0f32, 330.0, 277.0, 440.0];
        let total = (seconds * RATE as f32) as usize;
        let fade_from = ((seconds - fade) * RATE as f32) as usize;
        (0..total)
            .map(|i| {
                let t = i as f32 / RATE as f32;
                let note = notes[((t / 0.25) as usize) % 4];
                let within = (t % 0.25) / 0.25;
                let envelope = (1.0 - within).powi(2); // plucked
                let fade = if i > fade_from {
                    1.0 - (i - fade_from) as f32 / (total - fade_from) as f32
                } else {
                    1.0
                };
                (2.0 * std::f32::consts::PI * note * t).sin() * 0.5 * envelope * fade
            })
            .collect()
    }

    #[test]
    fn finds_a_seamless_loop_before_the_fade() {
        let input = buffer(riff(24.0, 4.0), 1);
        let found = find_tail_loop(&input, 15.0).expect("a loop");
        let (start, end) = (
            found.start as f64 / f64::from(RATE),
            found.end as f64 / f64::from(RATE),
        );
        assert!(found.score > 0.9, "{found:?}");
        assert!(end <= 20.5, "ends before the fade: {end}");
        assert!(start >= 24.0 - 15.0 - 0.1, "inside the window: {start}");
        // A whole number of riffs (1 s), and long.
        let length = end - start;
        let riffs = length / 1.0;
        assert!((riffs - riffs.round()).abs() < 0.02, "length {length}");
        assert!(length >= 8.0, "longest loop preferred: {length}");
    }

    #[test]
    fn noise_has_no_loop() {
        let mut state = 12345u32;
        let noise: Vec<f32> = (0..RATE as usize * 20)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state >> 8) as f32 / (1u32 << 24) as f32 - 0.5
            })
            .collect();
        // Make the noise's loudness wander so it isn't flat.
        let wandering: Vec<f32> = noise
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let mut x = (i as u32 / 4_800).wrapping_mul(2_654_435_761);
                x ^= x >> 13;
                s * (0.2 + (x % 100) as f32 / 120.0)
            })
            .collect();
        assert_eq!(find_tail_loop(&buffer(wandering, 1), 15.0), None);
        assert_eq!(
            find_tail_loop(&buffer(vec![0.0; 48_000 * 10], 1), 15.0),
            None
        );
    }
}
