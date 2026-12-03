//! Topology Mono: the processing (low end made mono, overall width) and the analysis (what each
//! third-octave band loses when the two channels are summed to mono).
use ij_dsp::common::scrub;
use rustfft::{num_complex::Complex, Fft, FftPlanner};
use std::sync::Arc;

pub const BANDS: usize = 31;
pub fn centre(b: usize) -> f32 {
    1000.0 * 2f32.powf((b as f32 - 17.0) / 3.0)
}
pub fn edges(b: usize) -> (f32, f32) {
    let c = centre(b);
    (c * 2f32.powf(-1.0 / 6.0), c * 2f32.powf(1.0 / 6.0))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MonoParams {
    /// below this the side signal is removed (Linkwitz-Riley 24 dB/oct high-pass on the side);
    /// 0 = off
    pub mono_below_hz: f64,
    /// side level, 0 .. 2 (1 = as it is)
    pub width: f64,
}
impl Default for MonoParams {
    fn default() -> Self {
        Self { mono_below_hz: 0.0, width: 1.0 }
    }
}

#[derive(Clone, Copy, Default)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    z: [f64; 2],
}
impl Biquad {
    fn highpass(f: f64, sr: f64) -> Self {
        // Butterworth (Q = 1/sqrt 2); two in a row make the Linkwitz-Riley 4th order
        let w = 2.0 * std::f64::consts::PI * f / sr;
        let (cw, sw) = (w.cos(), w.sin());
        let alpha = sw / (2.0 * std::f64::consts::FRAC_1_SQRT_2);
        let a0 = 1.0 + alpha;
        Self { b: [(1.0 + cw) / 2.0 / a0, -(1.0 + cw) / a0, (1.0 + cw) / 2.0 / a0], a: [-2.0 * cw / a0, (1.0 - alpha) / a0], z: [0.0; 2] }
    }
    #[inline]
    fn run(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

pub struct Mono {
    pub p: MonoParams,
    sr: f64,
    hp: [Biquad; 2],
    hp_for: f64,
}
impl Default for Mono {
    fn default() -> Self {
        Self { p: MonoParams::default(), sr: 48_000.0, hp: [Biquad::default(); 2], hp_for: -1.0 }
    }
}
impl Mono {
    pub fn prepare(&mut self, sr: f64) {
        self.sr = sr.max(8000.0);
        self.hp_for = -1.0;
        self.set_params(self.p);
    }
    pub fn reset(&mut self) {
        for h in self.hp.iter_mut() {
            h.z = [0.0; 2];
        }
    }
    pub fn set_params(&mut self, p: MonoParams) {
        self.p = p;
        let f = p.mono_below_hz;
        if f > 0.0 && (f - self.hp_for).abs() > 1e-6 {
            // a new corner: new coefficients, the filter state carries on (no click)
            let h = Biquad::highpass(f.min(self.sr * 0.45), self.sr);
            for s in self.hp.iter_mut() {
                s.b = h.b;
                s.a = h.a;
            }
            self.hp_for = f;
        }
    }
    pub fn latency(&self) -> usize {
        0
    }
    pub fn gr_db(&self) -> f32 {
        f32::NAN
    }
    pub fn process(&mut self, l: &mut [f32], r: &mut [f32]) {
        scrub(l, r);
        let (mono, width) = (self.p.mono_below_hz > 0.0, self.p.width);
        if !mono && width == 1.0 {
            return; // neutral: the audio passes exactly as it came
        }
        for i in 0..l.len().min(r.len()) {
            let (x, y) = (l[i] as f64, r[i] as f64);
            let m = 0.5 * (x + y);
            let mut s = 0.5 * (x - y);
            if mono {
                let t = self.hp[0].run(s);
                s = self.hp[1].run(t);
            }
            s *= width;
            l[i] = (m + s) as f32;
            r[i] = (m - s) as f32;
        }
    }
}

/// Per band: the level of the two channels together (L² + R², as they reach the ears in stereo)
/// and of their mono sum ((L + R)² / 2, the same scale), both smoothed as power.
pub struct Analyzer {
    n: usize,
    sr: f32,
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    a: Vec<Complex<f32>>,
    b: Vec<Complex<f32>>,
    pub stereo: [f32; BANDS],
    pub mono: [f32; BANDS],
}
impl Analyzer {
    pub fn new(sr: f32) -> Self {
        let n = ((8192.0 * sr / 48_000.0) as usize).next_power_of_two().max(1024);
        let fft = FftPlanner::new().plan_fft_forward(n);
        let window = (0..n).map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / n as f32).cos()).collect();
        Self { n, sr, fft, window, a: vec![Complex::new(0.0, 0.0); n], b: vec![Complex::new(0.0, 0.0); n], stereo: [-120.0; BANDS], mono: [-120.0; BANDS] }
    }
    pub fn frame_len(&self) -> usize {
        self.n
    }
    pub fn reset(&mut self) {
        self.stereo = [-120.0; BANDS];
        self.mono = [-120.0; BANDS];
    }
    /// One frame of each channel (the last `frame_len` samples), `dt` seconds after the last one.
    pub fn step(&mut self, l: &[f32], r: &[f32], dt: f32) {
        let n = self.n;
        for i in 0..n {
            let at = |x: &[f32]| x.get(x.len().saturating_sub(n) + i).copied().filter(|v| v.is_finite()).unwrap_or(0.0);
            self.a[i] = Complex::new(at(l) * self.window[i], 0.0);
            self.b[i] = Complex::new(at(r) * self.window[i], 0.0);
        }
        self.fft.process(&mut self.a);
        self.fft.process(&mut self.b);
        let scale = 2.0 / (n as f32 * n as f32 * 0.375);
        let bin_hz = self.sr / n as f32;
        let k = 1.0 - (-dt / 0.8).exp();
        let p = |db: f32| 10f32.powf(db / 10.0);
        let db = |pw: f32| if pw > 1e-12 { 10.0 * pw.log10() } else { -120.0 };
        for band in 0..BANDS {
            let (lo, hi) = edges(band);
            if lo >= self.sr * 0.5 {
                continue;
            }
            let (k0, k1) = (((lo / bin_hz).round() as usize).max(1), ((hi / bin_hz).round() as usize).min(n / 2));
            let k1 = k1.max(k0 + 1);
            let (mut st, mut mo) = (0.0f32, 0.0f32);
            for j in k0..k1 {
                st += self.a[j].norm_sqr() + self.b[j].norm_sqr();
                mo += (self.a[j] + self.b[j]).norm_sqr() * 0.5;
            }
            let (st, mo) = (st * scale, mo * scale);
            self.stereo[band] = db(p(self.stereo[band]) + (st - p(self.stereo[band])) * k);
            self.mono[band] = db(p(self.mono[band]) + (mo - p(self.mono[band])) * k);
        }
    }
    /// dB lost in mono per band (positive = quieter in mono), only where the band is in use.
    pub fn loss(&self) -> [f32; BANDS] {
        let top = self.stereo.iter().cloned().fold(-120.0f32, f32::max);
        let mut out = [0.0; BANDS];
        for b in 0..BANDS {
            if self.stereo[b] > top - 40.0 && self.stereo[b] > -90.0 {
                out[b] = (self.stereo[b] - self.mono[b]).max(0.0);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f32, amp: f32, n: usize, sr: f32, phase: f32) -> Vec<f32> {
        (0..n).map(|i| amp * (2.0 * std::f32::consts::PI * hz * i as f32 / sr + phase).sin()).collect()
    }
    fn band_of(hz: f32) -> usize {
        (0..BANDS).find(|&b| { let (lo, hi) = edges(b); hz >= lo && hz < hi }).unwrap()
    }

    #[test]
    fn neutral_settings_pass_the_audio_bit_for_bit() {
        let mut m = Mono::default();
        m.prepare(48_000.0);
        let x = tone(440.0, 0.5, 4800, 48_000.0, 0.0);
        let y = tone(660.0, 0.3, 4800, 48_000.0, 0.0);
        let (mut a, mut b) = (x.clone(), y.clone());
        m.process(&mut a, &mut b);
        assert_eq!(a, x);
        assert_eq!(b, y);
    }

    #[test]
    fn mono_below_removes_low_side_and_keeps_high_side() {
        let sr = 48_000.0;
        let mut m = Mono::default();
        m.prepare(sr as f64);
        m.set_params(MonoParams { mono_below_hz: 150.0, width: 1.0 });
        let n = 48_000;
        // pure side signals: L = s, R = -s
        for (hz, keep) in [(40.0, false), (2000.0, true)] {
            m.reset();
            let s = tone(hz, 0.5, n, sr, 0.0);
            let (mut l, mut r) = (s.clone(), s.iter().map(|v| -v).collect::<Vec<_>>());
            m.process(&mut l, &mut r);
            let side: f32 = l[n / 2..].iter().zip(&r[n / 2..]).map(|(a, b)| (0.5 * (a - b)).powi(2)).sum::<f32>() / (n / 2) as f32;
            let side_db = 10.0 * (side / 0.125).log10();
            if keep {
                assert!(side_db > -0.5, "{hz} Hz side {side_db:.1} dB");
            } else {
                assert!(side_db < -30.0, "{hz} Hz side {side_db:.1} dB");
            }
        }
        // the mid is never touched
        m.reset();
        let x = tone(40.0, 0.5, n, sr, 0.0);
        let (mut l, mut r) = (x.clone(), x.clone());
        m.process(&mut l, &mut r);
        assert!(l.iter().zip(&x).all(|(a, b)| (a - b).abs() < 1e-6));
    }

    #[test]
    fn a_band_out_of_phase_loses_everything_in_mono_and_one_in_phase_loses_nothing() {
        let sr = 48_000.0;
        let mut a = Analyzer::new(sr);
        let n = a.frame_len();
        // 100 Hz in phase in both channels, 1 kHz with the right channel inverted
        let l: Vec<f32> = tone(100.0, 0.4, n, sr, 0.0).iter().zip(tone(1000.0, 0.4, n, sr, 0.0)).map(|(x, y)| x + y).collect();
        let r: Vec<f32> = tone(100.0, 0.4, n, sr, 0.0).iter().zip(tone(1000.0, 0.4, n, sr, std::f32::consts::PI)).map(|(x, y)| x + y).collect();
        for _ in 0..30 {
            a.step(&l, &r, 0.1);
        }
        let loss = a.loss();
        assert!(loss[band_of(100.0)] < 0.2, "100 Hz loss {:.1}", loss[band_of(100.0)]);
        assert!(loss[band_of(1000.0)] > 30.0, "1 kHz loss {:.1}", loss[band_of(1000.0)]);
    }

    #[test]
    fn uncorrelated_channels_lose_about_3_db() {
        let sr = 48_000.0;
        let mut a = Analyzer::new(sr);
        let n = a.frame_len();
        let mut s = 1u32;
        let mut noise = || {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            s as f32 / u32::MAX as f32 * 2.0 - 1.0
        };
        let mut l: Vec<f32> = Vec::new();
        let mut r: Vec<f32> = Vec::new();
        for _ in 0..60 {
            l = (0..n).map(|_| 0.3 * noise()).collect();
            r = (0..n).map(|_| 0.3 * noise()).collect();
            a.step(&l, &r, 0.1);
        }
        let _ = (&l, &r);
        let loss = a.loss();
        let k = band_of(2000.0);
        assert!((loss[k] - 3.0).abs() < 1.0, "loss {:.1}", loss[k]);
    }
}
