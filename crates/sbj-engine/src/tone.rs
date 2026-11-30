//! Filters: a per-player three-band EQ, and low-pass filters whose cutoff
//! can sweep (for Stop All and the Duck button's "muffled" sound).
//!
//! Coefficients for fixed filters (the EQ) are computed on the control
//! thread and sent in. Sweeping low-passes recompute theirs on the audio
//! thread every [`SWEEP_STEP`] frames; that's arithmetic only (no
//! allocation, locks or I/O). Filter state is allocated when the engine is
//! created.

use crate::Samples;

/// Frames between coefficient updates while a low-pass sweeps.
const SWEEP_STEP: usize = 32;

/// Low-pass cutoffs at or above this are treated as "open" (bypassed).
pub const LOWPASS_OPEN_HZ: f32 = 20_000.0;

/// Coefficients of one biquad section, normalised so `a0 = 1`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
}

impl Biquad {
    pub const IDENTITY: Self = Self {
        b0: 1.0,
        b1: 0.0,
        b2: 0.0,
        a1: 0.0,
        a2: 0.0,
    };

    fn normalise(b0: f64, b1: f64, b2: f64, a0: f64, a1: f64, a2: f64) -> Self {
        Self {
            b0: (b0 / a0) as f32,
            b1: (b1 / a0) as f32,
            b2: (b2 / a0) as f32,
            a1: (a1 / a0) as f32,
            a2: (a2 / a0) as f32,
        }
    }

    fn omega(rate: f64, hz: f64) -> (f64, f64) {
        let w = 2.0 * std::f64::consts::PI * (hz / rate).clamp(1e-5, 0.49);
        (w.cos(), w.sin())
    }

    /// 12 dB/octave low-pass (Butterworth Q).
    pub fn lowpass(rate: u32, hz: f32) -> Self {
        let (cos, sin) = Self::omega(f64::from(rate), f64::from(hz));
        let alpha = sin / (2.0 * std::f64::consts::FRAC_1_SQRT_2);
        Self::normalise(
            (1.0 - cos) / 2.0,
            1.0 - cos,
            (1.0 - cos) / 2.0,
            1.0 + alpha,
            -2.0 * cos,
            1.0 - alpha,
        )
    }

    /// Bell boost or cut of `db` around `hz`.
    pub fn peaking(rate: u32, hz: f32, db: f32, q: f32) -> Self {
        let a = 10f64.powf(f64::from(db) / 40.0);
        let (cos, sin) = Self::omega(f64::from(rate), f64::from(hz));
        let alpha = sin / (2.0 * f64::from(q.max(0.05)));
        Self::normalise(
            1.0 + alpha * a,
            -2.0 * cos,
            1.0 - alpha * a,
            1.0 + alpha / a,
            -2.0 * cos,
            1.0 - alpha / a,
        )
    }

    /// Low (`high` false) or high shelf of `db` at `hz` (slope 1).
    pub fn shelf(rate: u32, hz: f32, db: f32, high: bool) -> Self {
        let a = 10f64.powf(f64::from(db) / 40.0);
        let (cos, sin) = Self::omega(f64::from(rate), f64::from(hz));
        let alpha = sin / 2.0 * std::f64::consts::SQRT_2;
        let k = 2.0 * a.sqrt() * alpha;
        if high {
            Self::normalise(
                a * ((a + 1.0) + (a - 1.0) * cos + k),
                -2.0 * a * ((a - 1.0) + (a + 1.0) * cos),
                a * ((a + 1.0) + (a - 1.0) * cos - k),
                (a + 1.0) - (a - 1.0) * cos + k,
                2.0 * ((a - 1.0) - (a + 1.0) * cos),
                (a + 1.0) - (a - 1.0) * cos - k,
            )
        } else {
            Self::normalise(
                a * ((a + 1.0) - (a - 1.0) * cos + k),
                2.0 * a * ((a - 1.0) - (a + 1.0) * cos),
                a * ((a + 1.0) - (a - 1.0) * cos - k),
                (a + 1.0) + (a - 1.0) * cos + k,
                -2.0 * ((a - 1.0) + (a + 1.0) * cos),
                (a + 1.0) + (a - 1.0) * cos - k,
            )
        }
    }

    /// Runs the section over channel `c` of interleaved `span`; `z` holds
    /// that channel's two state values.
    #[inline]
    fn run(&self, span: &mut [f32], ch: usize, c: usize, z: &mut [f32]) {
        let (mut z1, mut z2) = (z[0], z[1]);
        for frame in span.chunks_exact_mut(ch) {
            let x = frame[c];
            let y = self.b0 * x + z1;
            z1 = self.b1 * x - self.a1 * y + z2;
            z2 = self.b2 * x - self.a2 * y;
            frame[c] = y;
        }
        // Keep denormals out of the state when audio goes quiet.
        z[0] = if z1.abs() < 1e-20 { 0.0 } else { z1 };
        z[1] = if z2.abs() < 1e-20 { 0.0 } else { z2 };
    }
}

/// A three-band EQ: low shelf, mid bell, high shelf. Flat when all gains
/// are 0 dB.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Eq {
    /// Low shelf at `low_hz`, dB.
    pub low_db: f32,
    pub low_hz: f32,
    /// Bell at `mid_hz`, dB.
    pub mid_db: f32,
    pub mid_hz: f32,
    /// High shelf at `high_hz`, dB.
    pub high_db: f32,
    pub high_hz: f32,
}

impl Default for Eq {
    fn default() -> Self {
        Self {
            low_db: 0.0,
            low_hz: 120.0,
            mid_db: 0.0,
            mid_hz: 1_000.0,
            high_db: 0.0,
            high_hz: 8_000.0,
        }
    }
}

impl Eq {
    pub fn is_flat(&self) -> bool {
        self.low_db.abs() < 0.01 && self.mid_db.abs() < 0.01 && self.high_db.abs() < 0.01
    }

    /// Coefficients at `rate` (flat bands are identities).
    pub(crate) fn sections(&self, rate: u32) -> [Biquad; 3] {
        let clamp = |db: f32| {
            if db.is_finite() {
                db.clamp(-24.0, 24.0)
            } else {
                0.0
            }
        };
        let hz = |hz: f32, fallback: f32| {
            if hz.is_finite() && hz > 10.0 {
                hz
            } else {
                fallback
            }
        };
        let (low, mid, high) = (clamp(self.low_db), clamp(self.mid_db), clamp(self.high_db));
        [
            if low.abs() < 0.01 {
                Biquad::IDENTITY
            } else {
                Biquad::shelf(rate, hz(self.low_hz, 120.0), low, false)
            },
            if mid.abs() < 0.01 {
                Biquad::IDENTITY
            } else {
                Biquad::peaking(rate, hz(self.mid_hz, 1_000.0), mid, 0.9)
            },
            if high.abs() < 0.01 {
                Biquad::IDENTITY
            } else {
                Biquad::shelf(rate, hz(self.high_hz, 8_000.0), high, true)
            },
        ]
    }
}

/// A low-pass whose cutoff sweeps (exponentially, so it sounds even)
/// from where it is to a target over a number of frames.
pub(crate) struct Sweep {
    rate: u32,
    open: f32,
    from: f32,
    current: f32,
    target: f32,
    total: Samples,
    remaining: Samples,
    coef: Biquad,
    /// Frames left before the next coefficient update.
    until_update: usize,
}

impl Sweep {
    pub(crate) fn new(rate: u32) -> Self {
        let open = LOWPASS_OPEN_HZ.min(rate as f32 * 0.45);
        Self {
            rate,
            open,
            from: open,
            current: open,
            target: open,
            total: 0,
            remaining: 0,
            coef: Biquad::IDENTITY,
            until_update: 0,
        }
    }

    fn clamp(&self, hz: f32) -> f32 {
        if hz.is_finite() && hz > 0.0 {
            hz.clamp(20.0, self.open)
        } else {
            self.open
        }
    }

    /// Sweeps to `hz` (≥ the open frequency = no filtering) over `frames`.
    pub(crate) fn set(&mut self, hz: f32, frames: Samples) {
        self.target = self.clamp(hz);
        if frames == 0 {
            self.jump(self.target);
        } else {
            self.from = self.current;
            self.total = frames;
            self.remaining = frames;
            self.until_update = 0;
        }
    }

    pub(crate) fn jump(&mut self, hz: f32) {
        self.target = self.clamp(hz);
        self.from = self.target;
        self.current = self.target;
        self.remaining = 0;
        self.until_update = 0;
        self.coef = Biquad::lowpass(self.rate, self.current);
    }

    /// Filtering (cutoff below open, or on its way somewhere).
    pub(crate) fn active(&self) -> bool {
        self.remaining > 0 || self.current < self.open
    }

    /// Filters interleaved `span` in place; `state` holds two values per
    /// channel.
    pub(crate) fn process(&mut self, span: &mut [f32], ch: usize, state: &mut [f32]) {
        let frames = span.len() / ch;
        let mut f = 0;
        while f < frames {
            if self.until_update == 0 {
                if self.remaining > 0 {
                    let done = (self.total - self.remaining) as f32 / self.total as f32;
                    self.current = self.from * (self.target / self.from).powf(done);
                } else {
                    self.current = self.target;
                }
                self.coef = Biquad::lowpass(self.rate, self.current);
                self.until_update = SWEEP_STEP;
            }
            let n = self.until_update.min(frames - f);
            let chunk = &mut span[f * ch..(f + n) * ch];
            for c in 0..ch {
                self.coef.run(chunk, ch, c, &mut state[c * 2..c * 2 + 2]);
            }
            f += n;
            self.until_update -= n;
            let step = n as Samples;
            self.remaining = self.remaining.saturating_sub(step);
            if self.remaining == 0 && self.current != self.target {
                self.current = self.target;
                self.until_update = 0;
            }
        }
        if !self.active() {
            state.fill(0.0);
        }
    }
}

/// Per-player processing: EQ then a sweepable low-pass.
pub(crate) struct Tone {
    eq: [Biquad; 3],
    eq_on: bool,
    pub(crate) lowpass: Sweep,
    /// Three EQ sections and the low-pass, two values per channel each.
    state: Box<[f32]>,
    channels: usize,
}

impl Tone {
    pub(crate) fn new(rate: u32, channels: usize) -> Self {
        Self {
            eq: [Biquad::IDENTITY; 3],
            eq_on: false,
            lowpass: Sweep::new(rate),
            state: vec![0.0; channels * 8].into_boxed_slice(),
            channels,
        }
    }

    pub(crate) fn set_eq(&mut self, sections: [Biquad; 3], on: bool) {
        self.eq = sections;
        if !on && self.eq_on {
            self.state[..self.channels * 6].fill(0.0);
        }
        self.eq_on = on;
    }

    /// Clears filter memory and opens the low-pass (a fresh start).
    pub(crate) fn reset(&mut self) {
        self.state.fill(0.0);
        self.lowpass.jump(f32::INFINITY);
    }

    /// Filters interleaved `span` (`ch` must be the engine's channel
    /// count).
    pub(crate) fn process(&mut self, span: &mut [f32], ch: usize) {
        debug_assert_eq!(ch, self.channels);
        if self.eq_on {
            for (s, section) in self.eq.iter().enumerate() {
                if *section == Biquad::IDENTITY {
                    continue;
                }
                for c in 0..ch {
                    let base = (s * self.channels + c) * 2;
                    section.run(span, ch, c, &mut self.state[base..base + 2]);
                }
            }
        }
        if self.lowpass.active() {
            let base = self.channels * 6;
            let (lp, state) = (&mut self.lowpass, &mut self.state[base..]);
            lp.process(span, ch, state);
        }
    }
}
