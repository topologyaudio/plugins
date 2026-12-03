//! Shared DSP building blocks (port of ij_common.h): Biquad, OnePole, Oversampler4x and helpers.

pub const K_PI: f64 = 3.14159265358979323846;

/// `std::max` semantics: `(a < b) ? b : a`.
#[inline(always)]
pub fn max(a: f64, b: f64) -> f64 {
    if a < b { b } else { a }
}
/// `std::min` semantics: `(b < a) ? b : a`.
#[inline(always)]
pub fn min(a: f64, b: f64) -> f64 {
    if b < a { b } else { a }
}
/// `std::clamp` semantics.
#[inline(always)]
pub fn clamp(v: f64, lo: f64, hi: f64) -> f64 {
    if v < lo { lo } else if hi < v { hi } else { v }
}
/// `std::lround` (half away from zero) for in-range values.
#[inline(always)]
pub fn lround(x: f64) -> i64 {
    x.round() as i64
}

#[inline]
pub fn db_to_lin(db: f64) -> f64 {
    10f64.powf(db / 20.0)
}
#[inline]
pub fn lin_to_db(x: f64) -> f64 {
    20.0 * max(x, 1e-30).log10()
}
/// one-pole smoothing coefficient for a time constant in seconds
#[inline]
pub fn tau_coef(tau: f64, sr: f64) -> f64 {
    if tau <= 0.0 { 1.0 } else { 1.0 - (-1.0 / (tau * sr)).exp() }
}

/// Transposed direct form II biquad (double precision state).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Biquad {
    pub b0: f64,
    pub b1: f64,
    pub b2: f64,
    pub a1: f64,
    pub a2: f64,
    pub z1: f64,
    pub z2: f64,
}

impl Default for Biquad {
    fn default() -> Self {
        Self { b0: 1.0, b1: 0.0, b2: 0.0, a1: 0.0, a2: 0.0, z1: 0.0, z2: 0.0 }
    }
}

impl Biquad {
    pub fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }
    #[inline(always)]
    pub fn process(&mut self, x: f64) -> f64 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }
    pub fn set_identity(&mut self) {
        self.b0 = 1.0;
        self.b1 = 0.0;
        self.b2 = 0.0;
        self.a1 = 0.0;
        self.a2 = 0.0;
    }
    /// H(s) = (B0 + B1 s + B2 s^2) / (A0 + A1 s + A2 s^2), bilinear with prewarp at fw (Hz)
    #[allow(clippy::too_many_arguments)]
    pub fn set_analog(&mut self, bb0: f64, bb1: f64, bb2: f64, aa0: f64, aa1: f64, aa2: f64, sr: f64, fw: f64) {
        let w = 2.0 * K_PI * fw;
        let k = if fw > 0.0 && fw < sr * 0.49 { w / (w / (2.0 * sr)).tan() } else { 2.0 * sr };
        let k2 = k * k;
        let a0 = aa0 + aa1 * k + aa2 * k2;
        self.b0 = (bb0 + bb1 * k + bb2 * k2) / a0;
        self.b1 = (2.0 * bb0 - 2.0 * bb2 * k2) / a0;
        self.b2 = (bb0 - bb1 * k + bb2 * k2) / a0;
        self.a1 = (2.0 * aa0 - 2.0 * aa2 * k2) / a0;
        self.a2 = (aa0 - aa1 * k + aa2 * k2) / a0;
    }
    pub fn highpass(&mut self, f: f64, q: f64, sr: f64) {
        let w = 2.0 * K_PI * f / sr;
        let c = w.cos();
        let al = w.sin() / (2.0 * q);
        let a0 = 1.0 + al;
        self.b0 = (1.0 + c) / 2.0 / a0;
        self.b1 = -(1.0 + c) / a0;
        self.b2 = self.b0;
        self.a1 = -2.0 * c / a0;
        self.a2 = (1.0 - al) / a0;
    }
    pub fn lowpass(&mut self, f: f64, q: f64, sr: f64) {
        let w = 2.0 * K_PI * f / sr;
        let c = w.cos();
        let al = w.sin() / (2.0 * q);
        let a0 = 1.0 + al;
        self.b0 = (1.0 - c) / 2.0 / a0;
        self.b1 = (1.0 - c) / a0;
        self.b2 = self.b0;
        self.a1 = -2.0 * c / a0;
        self.a2 = (1.0 - al) / a0;
    }
    pub fn peak(&mut self, f: f64, q: f64, gain_db: f64, sr: f64) {
        let a = 10f64.powf(gain_db / 40.0);
        let w = 2.0 * K_PI * f / sr;
        let al = w.sin() / (2.0 * q);
        let c = w.cos();
        let a0 = 1.0 + al / a;
        self.b0 = (1.0 + al * a) / a0;
        self.b1 = -2.0 * c / a0;
        self.b2 = (1.0 - al * a) / a0;
        self.a1 = -2.0 * c / a0;
        self.a2 = (1.0 - al / a) / a0;
    }
    pub fn low_shelf(&mut self, f: f64, q: f64, gain_db: f64, sr: f64) {
        let a = 10f64.powf(gain_db / 40.0);
        let w = 2.0 * K_PI * f / sr;
        let c = w.cos();
        let s = w.sin();
        let al = s / (2.0 * q);
        let sa = 2.0 * a.sqrt() * al;
        let a0 = (a + 1.0) + (a - 1.0) * c + sa;
        self.b0 = a * ((a + 1.0) - (a - 1.0) * c + sa) / a0;
        self.b1 = 2.0 * a * ((a - 1.0) - (a + 1.0) * c) / a0;
        self.b2 = a * ((a + 1.0) - (a - 1.0) * c - sa) / a0;
        self.a1 = -2.0 * ((a - 1.0) + (a + 1.0) * c) / a0;
        self.a2 = ((a + 1.0) + (a - 1.0) * c - sa) / a0;
    }
    pub fn high_shelf(&mut self, f: f64, q: f64, gain_db: f64, sr: f64) {
        let a = 10f64.powf(gain_db / 40.0);
        let w = 2.0 * K_PI * f / sr;
        let c = w.cos();
        let s = w.sin();
        let al = s / (2.0 * q);
        let sa = 2.0 * a.sqrt() * al;
        let a0 = (a + 1.0) - (a - 1.0) * c + sa;
        self.b0 = a * ((a + 1.0) + (a - 1.0) * c + sa) / a0;
        self.b1 = -2.0 * a * ((a - 1.0) + (a + 1.0) * c) / a0;
        self.b2 = a * ((a + 1.0) + (a - 1.0) * c - sa) / a0;
        self.a1 = 2.0 * ((a - 1.0) - (a + 1.0) * c) / a0;
        self.a2 = ((a + 1.0) - (a - 1.0) * c - sa) / a0;
    }
}

/// First-order section from analog H(s) = (B0 + B1 s) / (A0 + A1 s), bilinear.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OnePole {
    pub b0: f64,
    pub b1: f64,
    pub a1: f64,
    pub z: f64,
}

impl Default for OnePole {
    fn default() -> Self {
        Self { b0: 1.0, b1: 0.0, a1: 0.0, z: 0.0 }
    }
}

impl OnePole {
    pub fn reset(&mut self) {
        self.z = 0.0;
    }
    #[inline(always)]
    pub fn process(&mut self, x: f64) -> f64 {
        let y = self.b0 * x + self.z;
        self.z = self.b1 * x - self.a1 * y;
        y
    }
    pub fn set_analog(&mut self, bb0: f64, bb1: f64, aa0: f64, aa1: f64, sr: f64, fw: f64) {
        let w = 2.0 * K_PI * fw;
        let k = if fw > 0.0 && fw < sr * 0.49 { w / (w / (2.0 * sr)).tan() } else { 2.0 * sr };
        let a0 = aa0 + aa1 * k;
        self.b0 = (bb0 + bb1 * k) / a0;
        self.b1 = (bb0 - bb1 * k) / a0;
        self.a1 = (aa0 - aa1 * k) / a0;
    }
    pub fn highpass(&mut self, f: f64, sr: f64) {
        self.set_analog(0.0, 1.0, 2.0 * K_PI * f, 1.0, sr, f);
    }
    pub fn lowpass(&mut self, f: f64, sr: f64) {
        self.set_analog(2.0 * K_PI * f, 0.0, 2.0 * K_PI * f, 1.0, sr, f);
    }
}

/// Smooth asymmetric saturator: tanh-like with a 2nd-harmonic bias term.
#[inline]
pub fn sat_tanh_asym(x: f64, asym: f64) -> f64 {
    (x + asym).tanh() - asym.tanh()
}

/// Kaiser-windowed sinc lowpass, cutoff at base Nyquist for a 4x rate (shared by both oversamplers).
pub(crate) fn kaiser_sinc(h: &mut [f64], beta: f64, bessel_terms: i32) {
    let k_taps = h.len();
    let fc = 0.5 / 4.0;
    let bessel0 = |x: f64| {
        let mut s = 1.0;
        let mut t = 1.0;
        for k in 1..bessel_terms {
            t *= (x / (2 * k) as f64) * (x / (2 * k) as f64);
            s += t;
        }
        s
    };
    let mm = ((k_taps - 1) / 2) as i32;
    let mut sum = 0.0;
    for n in 0..k_taps {
        let m = (n as i32 - mm) as f64;
        let sinc = if m == 0.0 { 2.0 * fc } else { (2.0 * K_PI * fc * m).sin() / (K_PI * m) };
        let r = m / mm as f64;
        let w = bessel0(beta * max(0.0, 1.0 - r * r).sqrt()) / bessel0(beta);
        h[n] = sinc * w;
        sum += h[n];
    }
    for v in h.iter_mut() {
        *v /= sum;
    }
}

/// 4x polyphase FIR oversampler (one channel). Linear phase, Kaiser-windowed sinc designed in prepare().
/// Latency: (K_TAPS - 1) / 4 = 48 base-rate samples. Allocation-free.
#[derive(Clone, Debug)]
pub struct Oversampler4x {
    pub h: [f64; Self::K_TAPS],
    xin: [f64; Self::K_PHASE_LEN],
    xpos: usize,
    win: [f64; Self::K_TAPS],
    wpos: usize,
}

impl Default for Oversampler4x {
    fn default() -> Self {
        Self { h: [0.0; Self::K_TAPS], xin: [0.0; Self::K_PHASE_LEN], xpos: 0, win: [0.0; Self::K_TAPS], wpos: 0 }
    }
}

impl Oversampler4x {
    pub const K_TAPS: usize = 193;
    pub const K_PHASE_LEN: usize = (Self::K_TAPS + 3) / 4;
    pub const fn latency() -> usize {
        (Self::K_TAPS - 1) / 4
    }
    pub fn prepare(&mut self) {
        kaiser_sinc(&mut self.h, 9.0, 30);
        self.reset();
    }
    pub fn reset(&mut self) {
        self.xin = [0.0; Self::K_PHASE_LEN];
        self.win = [0.0; Self::K_TAPS];
        self.xpos = 0;
        self.wpos = 0;
    }
    /// one base sample in, four 4x-rate samples out
    #[inline]
    pub fn up(&mut self, x: f64, o: &mut [f64; 4]) {
        const PL: usize = Oversampler4x::K_PHASE_LEN;
        self.xpos = (self.xpos + 1) % PL;
        self.xin[self.xpos] = x;
        for p in 0..4 {
            let mut acc = 0.0;
            let mut idx = self.xpos;
            let mut j = 0;
            while 4 * j + p < Self::K_TAPS {
                acc += self.h[4 * j + p] * self.xin[idx];
                idx = if idx == 0 { PL - 1 } else { idx - 1 };
                j += 1;
            }
            o[p] = 4.0 * acc;
        }
    }
    /// four 4x-rate samples in, one base sample out
    #[inline]
    pub fn down(&mut self, inp: &[f64; 4]) -> f64 {
        const T: usize = Oversampler4x::K_TAPS;
        for &x in inp.iter() {
            self.wpos = (self.wpos + 1) % T;
            self.win[self.wpos] = x;
        }
        let mut acc = 0.0;
        let mut idx = self.wpos;
        for k in 0..T {
            acc += self.h[k] * self.win[idx];
            idx = if idx == 0 { T - 1 } else { idx - 1 };
        }
        acc
    }
}

/// Replaces NaN and infinite samples with silence, in place. Every model calls this on its input: a broken
/// plugin upstream can hand over such samples, and inside a model they would index tables out of range
/// (a panic on the audio thread) or stay in the filter states for good. Finite samples are left exactly as
/// they are, bit for bit.
#[inline]
pub fn scrub(l: &mut [f32], r: &mut [f32]) {
    for s in l.iter_mut().chain(r.iter_mut()) {
        if !s.is_finite() {
            *s = 0.0;
        }
    }
}
