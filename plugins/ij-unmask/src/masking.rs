//! Where two tracks fight: both spectra in third-octave bands, and for each band how strongly the
//! two compete there (each is a real part of its own sound in that band, and they sit at similar
//! levels). Runs on a measuring thread, never on the audio thread.
use rustfft::{num_complex::Complex, Fft, FftPlanner};
use std::sync::Arc;

pub const BANDS: usize = 31;
/// Samples per spectrum at 48 kHz (scaled with the rate): 170 ms, enough for the lowest bands.
pub const FRAME_48K: usize = 8192;

/// ISO third-octave centres, 20 Hz to 20 kHz.
pub fn centre(b: usize) -> f32 {
    1000.0 * 2f32.powf((b as f32 - 17.0) / 3.0)
}
pub fn edges(b: usize) -> (f32, f32) {
    let c = centre(b);
    (c * 2f32.powf(-1.0 / 6.0), c * 2f32.powf(1.0 / 6.0))
}

pub struct Analyzer {
    n: usize,
    sr: f32,
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    buf: Vec<Complex<f32>>,
    /// smoothed band levels, dB (mean square of the band's part of the signal)
    pub own: [f32; BANDS],
    pub reference: [f32; BANDS],
    /// smoothed fight score per band, 0 .. 1
    pub fight: [f32; BANDS],
    /// how much each band matters to either track right now (for the overall number)
    weight: [f32; BANDS],
}

impl Analyzer {
    pub fn new(sr: f32) -> Self {
        let n = ((FRAME_48K as f32 * sr / 48_000.0) as usize).next_power_of_two().max(1024);
        let fft = FftPlanner::new().plan_fft_forward(n);
        // Hann, scaled so a band's power reads as the mean square of that part of the signal
        let w: Vec<f32> = (0..n).map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / n as f32).cos()).collect();
        Self { n, sr, fft, window: w, buf: vec![Complex::new(0.0, 0.0); n], own: [-120.0; BANDS], reference: [-120.0; BANDS], fight: [0.0; BANDS], weight: [0.0; BANDS] }
    }
    pub fn frame_len(&self) -> usize {
        self.n
    }
    pub fn reset(&mut self) {
        self.own = [-120.0; BANDS];
        self.reference = [-120.0; BANDS];
        self.fight = [0.0; BANDS];
        self.weight = [0.0; BANDS];
    }

    /// Band levels of one frame (the last `frame_len` samples), dB.
    pub fn bands(&mut self, x: &[f32]) -> [f32; BANDS] {
        let n = self.n;
        let start = x.len().saturating_sub(n);
        for i in 0..n {
            let v = x.get(start + i).copied().unwrap_or(0.0);
            self.buf[i] = Complex::new(if v.is_finite() { v } else { 0.0 } * self.window[i], 0.0);
        }
        self.fft.process(&mut self.buf);
        // Parseval with the Hann window's power (3/8): sum over a band's bins = that part's mean square
        let scale = 2.0 / (n as f32 * n as f32 * 0.375);
        let mut out = [-120.0f32; BANDS];
        let bin_hz = self.sr / n as f32;
        for (b, o) in out.iter_mut().enumerate() {
            let (lo, hi) = edges(b);
            if lo >= self.sr * 0.5 {
                continue;
            }
            let (k0, k1) = (((lo / bin_hz).round() as usize).max(1), ((hi / bin_hz).round() as usize).min(n / 2));
            // narrow low bands still get one bin
            let k1 = k1.max(k0 + 1);
            let p: f32 = self.buf[k0..k1].iter().map(|c| c.norm_sqr()).sum::<f32>() * scale;
            *o = if p > 1e-12 { 10.0 * p.log10() } else { -120.0 };
        }
        out
    }

    /// One step: this track's and the reference's latest frames, `dt` seconds since the last step,
    /// averaged over about `tau` seconds.
    pub fn step(&mut self, own: &[f32], reference: &[f32], dt: f32, tau: f32) {
        let (a, b) = (self.bands(own), self.bands(reference));
        let k = 1.0 - (-dt / tau.max(0.05)).exp();
        // the spectra are averaged as power, so a kick that sounds in one frame of three still
        // shows at its real share instead of sinking towards silence
        let fast = 1.0 - (-dt / 0.6).exp();
        let p = |db: f32| 10f32.powf(db / 10.0);
        let db = |pw: f32| if pw > 1e-12 { 10.0 * pw.log10() } else { -120.0 };
        for i in 0..BANDS {
            self.own[i] = db(p(self.own[i]) + (p(a[i]) - p(self.own[i])) * fast);
            self.reference[i] = db(p(self.reference[i]) + (p(b[i]) - p(self.reference[i])) * fast);
        }
        let (f, w) = score(&a, &b);
        for i in 0..BANDS {
            self.fight[i] += (f[i] - self.fight[i]) * k;
            self.weight[i] += (w[i] - self.weight[i]) * k;
        }
    }

    /// How much of what matters to the two tracks they fight over, 0 .. 1.
    pub fn overall(&self) -> f32 {
        let wsum: f32 = self.weight.iter().sum();
        if wsum < 1e-6 {
            return 0.0;
        }
        self.fight.iter().zip(self.weight.iter()).map(|(f, w)| f * w).sum::<f32>() / wsum
    }
}

/// Per band: the fight score (0 .. 1) and how much the band matters to either track (0 .. 1).
/// A band counts for a track when it is within 30 dB of that track's loudest band (fully within
/// 15 dB); two tracks fight in it when it counts for both and their levels there are close (fully
/// at the same level, not at all 15 dB apart).
pub fn score(own: &[f32; BANDS], reference: &[f32; BANDS]) -> ([f32; BANDS], [f32; BANDS]) {
    let max_o = own.iter().cloned().fold(-120.0f32, f32::max);
    let max_r = reference.iter().cloned().fold(-120.0f32, f32::max);
    let mut f = [0.0; BANDS];
    let mut w = [0.0; BANDS];
    if max_o < -90.0 || max_r < -90.0 {
        return (f, w);
    }
    let counts = |v: f32, max: f32| ((v - max + 30.0) / 15.0).clamp(0.0, 1.0);
    for i in 0..BANDS {
        let (co, cr) = (counts(own[i], max_o), counts(reference[i], max_r));
        let close = (1.0 - (own[i] - reference[i]).abs() / 15.0).clamp(0.0, 1.0);
        f[i] = co.min(cr) * close;
        w[i] = co.max(cr);
    }
    (f, w)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f32, amp: f32, n: usize, sr: f32) -> Vec<f32> {
        (0..n).map(|i| amp * (2.0 * std::f32::consts::PI * hz * i as f32 / sr).sin()).collect()
    }
    fn band_of(hz: f32) -> usize {
        (0..BANDS).find(|&b| { let (lo, hi) = edges(b); hz >= lo && hz < hi }).unwrap()
    }

    #[test]
    fn a_tone_lands_in_its_band_at_its_level() {
        let sr = 48_000.0;
        let mut a = Analyzer::new(sr);
        for (hz, amp) in [(1000.0, 1.0), (125.0, 0.5), (4000.0, 0.25)] {
            let b = a.bands(&tone(hz, amp, a.frame_len(), sr));
            let k = band_of(hz);
            let want = 10.0 * (amp * amp / 2.0f32).log10();
            assert!((b[k] - want).abs() < 0.5, "{hz} Hz: {:.2} dB, want {want:.2}", b[k]);
            // the neighbours are far below
            assert!(b[k - 2] < want - 30.0 && b[k + 2] < want - 30.0);
        }
    }

    #[test]
    fn two_tracks_in_the_same_band_fight_there_and_nowhere_else() {
        let sr = 48_000.0;
        let mut a = Analyzer::new(sr);
        let n = a.frame_len();
        // own: 250 Hz and 3 kHz; reference: 250 Hz and 8 kHz
        let own: Vec<f32> = tone(250.0, 0.4, n, sr).iter().zip(tone(3000.0, 0.3, n, sr)).map(|(x, y)| x + y).collect();
        let rf: Vec<f32> = tone(250.0, 0.35, n, sr).iter().zip(tone(8000.0, 0.3, n, sr)).map(|(x, y)| x + y).collect();
        for _ in 0..40 {
            a.step(&own, &rf, 0.1, 0.5);
        }
        let k = band_of(250.0);
        assert!(a.fight[k] > 0.8, "250 Hz fight {:.2}", a.fight[k]);
        assert!(a.fight[band_of(3000.0)] < 0.05 && a.fight[band_of(8000.0)] < 0.05);
        assert!(a.overall() > 0.2 && a.overall() < 0.6, "overall {:.2}", a.overall());
    }

    #[test]
    fn levels_far_apart_do_not_count_as_a_fight() {
        let sr = 48_000.0;
        let mut a = Analyzer::new(sr);
        let n = a.frame_len();
        // the reference has 500 Hz as its main band; own has a whisper there 30 dB down from its own peak
        let own: Vec<f32> = tone(500.0, 0.01, n, sr).iter().zip(tone(2000.0, 0.4, n, sr)).map(|(x, y)| x + y).collect();
        let rf = tone(500.0, 0.4, n, sr);
        for _ in 0..40 {
            a.step(&own, &rf, 0.1, 0.5);
        }
        assert!(a.fight[band_of(500.0)] < 0.1, "fight {:.2}", a.fight[band_of(500.0)]);
    }

    #[test]
    fn silence_gives_no_fight() {
        let mut a = Analyzer::new(48_000.0);
        let z = vec![0.0; a.frame_len()];
        a.step(&z, &tone(100.0, 0.5, z.len(), 48_000.0), 0.1, 0.5);
        assert_eq!(a.overall(), 0.0);
    }
}
