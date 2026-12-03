//! Loudness, true peak and correlation, measured the way ITU-R BS.1770-4 and EBU R128 / Tech 3342
//! describe: K-weighting, 400 ms momentary and 3 s short-term windows, integrated loudness with the
//! absolute (-70 LUFS) and relative (-10 LU) gates, loudness range from the short-term values with
//! a -20 LU relative gate between the 10th and 95th percentiles, and true peak from a 4x
//! interpolation. Everything is kept in fixed-size storage: `push` is safe on the audio thread.
use ij_dsp::common::Oversampler4x;

const BIN_LO: f64 = -70.0;
const BIN_STEP: f64 = 0.1;
const BINS: usize = 800; // -70 .. +10 LUFS
/// Sub-blocks of 100 ms kept: 3 s, the short-term window.
const SUBS: usize = 30;

#[derive(Clone, Copy, Default)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    z: [f64; 2],
}
impl Biquad {
    #[inline]
    fn run(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

/// The two K-weighting stages for a sample rate (the BS.1770 filters, re-derived for any rate the
/// way libebur128 and pyloudnorm do).
fn k_weighting(fs: f64) -> [Biquad; 2] {
    let (f0, g, q) = (1681.974450955533, 3.999843853973347, 0.7071752369554196);
    let k = (std::f64::consts::PI * f0 / fs).tan();
    let vh = 10f64.powf(g / 20.0);
    let vb = vh.powf(0.4996667741545416);
    let a0 = 1.0 + k / q + k * k;
    let shelf = Biquad {
        b: [(vh + vb * k / q + k * k) / a0, 2.0 * (k * k - vh) / a0, (vh - vb * k / q + k * k) / a0],
        a: [2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0],
        z: [0.0; 2],
    };
    let (f0, q) = (38.13547087602444, 0.5003270373238773);
    let k = (std::f64::consts::PI * f0 / fs).tan();
    let d = 1.0 + k / q + k * k;
    let hp = Biquad { b: [1.0, -2.0, 1.0], a: [2.0 * (k * k - 1.0) / d, (1.0 - k / q + k * k) / d], z: [0.0; 2] };
    [shelf, hp]
}

fn lufs(mean_square: f64) -> f64 {
    if mean_square > 1e-20 { -0.691 + 10.0 * mean_square.log10() } else { f64::NEG_INFINITY }
}

/// Energy-weighted histogram of block loudness values (bins of 0.1 LU).
struct Hist {
    count: Vec<u64>,
    energy: Vec<f64>,
}
impl Hist {
    fn new() -> Self {
        Self { count: vec![0; BINS], energy: vec![0.0; BINS] }
    }
    fn clear(&mut self) {
        self.count.iter_mut().for_each(|c| *c = 0);
        self.energy.iter_mut().for_each(|e| *e = 0.0);
    }
    fn add(&mut self, ms: f64) {
        let l = lufs(ms);
        if l <= BIN_LO {
            return; // the absolute gate
        }
        let b = (((l - BIN_LO) / BIN_STEP) as usize).min(BINS - 1);
        self.count[b] += 1;
        self.energy[b] += ms;
    }
    fn bin_of(l: f64) -> usize {
        (((l - BIN_LO) / BIN_STEP).max(0.0).ceil() as usize).min(BINS)
    }
    /// Loudness of the blocks at or above the gate `rel_lu` below their own mean loudness.
    fn gated_mean(&self, rel_lu: f64) -> Option<(f64, usize)> {
        let (n, e): (u64, f64) = self.count.iter().zip(&self.energy).fold((0, 0.0), |a, (c, x)| (a.0 + c, a.1 + x));
        if n == 0 {
            return None;
        }
        let gate = lufs(e / n as f64) + rel_lu;
        let from = Self::bin_of(gate);
        let (n2, e2): (u64, f64) = self.count[from..].iter().zip(&self.energy[from..]).fold((0, 0.0), |a, (c, x)| (a.0 + c, a.1 + x));
        (n2 > 0).then(|| (lufs(e2 / n2 as f64), from))
    }
    fn integrated(&self) -> f64 {
        self.gated_mean(-10.0).map_or(f64::NEG_INFINITY, |m| m.0)
    }
    /// Loudness range: 10th to 95th percentile of the short-term values above the -20 LU gate.
    fn range(&self) -> f64 {
        let Some((_, from)) = self.gated_mean(-20.0) else { return 0.0 };
        let total: u64 = self.count[from..].iter().sum();
        if total < 2 {
            return 0.0;
        }
        let pct = |p: f64| {
            let want = (p * (total - 1) as f64).round() as u64;
            let mut seen = 0;
            for (i, c) in self.count[from..].iter().enumerate() {
                seen += c;
                if seen > want {
                    return BIN_LO + (from + i) as f64 * BIN_STEP + BIN_STEP * 0.5;
                }
            }
            BIN_LO + BINS as f64 * BIN_STEP
        };
        (pct(0.95) - pct(0.10)).max(0.0)
    }
}

/// What the meter shows, refreshed every 100 ms.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reading {
    pub momentary: f64,
    pub short_term: f64,
    pub integrated: f64,
    pub range: f64,
    /// highest true peak since the last reset, dBTP
    pub true_peak: f64,
    /// highest true peak in the last 3 s minus the short-term loudness
    pub psr: f64,
    /// highest true peak minus the integrated loudness
    pub plr: f64,
    /// -1 .. 1 over the last 400 ms (0 for silence)
    pub correlation: f64,
}

pub struct Loudness {
    k: [[Biquad; 2]; 2],
    up: [Oversampler4x; 2],
    sub_len: usize,
    in_sub: usize,
    acc: f64,
    acc_lr: f64,
    acc_ll: f64,
    acc_rr: f64,
    acc_tp: f64,
    /// per 100 ms sub-block: K-weighted energy (sum of the channels' mean squares), LR / LL / RR
    /// products, true peak
    ring: [[f64; 5]; SUBS],
    pos: usize,
    filled: usize,
    gating: Hist,
    short: Hist,
    tp_max: f64,
    pub reading: Reading,
}

impl Loudness {
    pub fn new(sample_rate: f64) -> Self {
        let fs = sample_rate.max(8000.0);
        let mut up = [Oversampler4x::default(), Oversampler4x::default()];
        up.iter_mut().for_each(|u| u.prepare());
        let mut m = Self {
            k: [k_weighting(fs), k_weighting(fs)],
            up,
            sub_len: (fs * 0.1).round() as usize,
            in_sub: 0,
            acc: 0.0,
            acc_lr: 0.0,
            acc_ll: 0.0,
            acc_rr: 0.0,
            acc_tp: 0.0,
            ring: [[0.0; 5]; SUBS],
            pos: 0,
            filled: 0,
            gating: Hist::new(),
            short: Hist::new(),
            tp_max: 0.0,
            reading: Reading { momentary: f64::NEG_INFINITY, short_term: f64::NEG_INFINITY, integrated: f64::NEG_INFINITY, range: 0.0, true_peak: f64::NEG_INFINITY, psr: 0.0, plr: 0.0, correlation: 0.0 },
        };
        m.reset();
        m
    }

    /// Start a new measurement (integrated, range and peak start again).
    pub fn reset(&mut self) {
        for c in self.k.iter_mut() {
            for b in c.iter_mut() {
                b.z = [0.0; 2];
            }
        }
        self.up.iter_mut().for_each(|u| u.reset());
        self.in_sub = 0;
        (self.acc, self.acc_lr, self.acc_ll, self.acc_rr, self.acc_tp) = (0.0, 0.0, 0.0, 0.0, 0.0);
        self.ring = [[0.0; 5]; SUBS];
        self.pos = 0;
        self.filled = 0;
        self.gating.clear();
        self.short.clear();
        self.tp_max = 0.0;
        self.reading = Reading { momentary: f64::NEG_INFINITY, short_term: f64::NEG_INFINITY, integrated: f64::NEG_INFINITY, range: 0.0, true_peak: f64::NEG_INFINITY, psr: 0.0, plr: 0.0, correlation: 0.0 };
    }

    /// Feeds a stereo block. Returns true when a new reading is ready (every 100 ms).
    pub fn push(&mut self, l: &[f32], r: &[f32]) -> bool {
        let mut fresh = false;
        for i in 0..l.len().min(r.len()) {
            let (x, y) = (l[i] as f64, r[i] as f64);
            let (x, y) = (if x.is_finite() { x } else { 0.0 }, if y.is_finite() { y } else { 0.0 });
            let kl = {
                let t = self.k[0][0].run(x);
                self.k[0][1].run(t)
            };
            let kr = {
                let t = self.k[1][0].run(y);
                self.k[1][1].run(t)
            };
            self.acc += kl * kl + kr * kr;
            self.acc_lr += x * y;
            self.acc_ll += x * x;
            self.acc_rr += y * y;
            for (c, v) in [x, y].into_iter().enumerate() {
                let mut o = [0.0; 4];
                self.up[c].up(v, &mut o);
                for s in o {
                    self.acc_tp = self.acc_tp.max(s.abs());
                }
            }
            self.in_sub += 1;
            if self.in_sub >= self.sub_len {
                self.end_sub();
                fresh = true;
            }
        }
        fresh
    }

    fn end_sub(&mut self) {
        let n = self.in_sub as f64;
        self.ring[self.pos] = [self.acc / n, self.acc_lr, self.acc_ll, self.acc_rr, self.acc_tp];
        self.pos = (self.pos + 1) % SUBS;
        self.filled = (self.filled + 1).min(SUBS);
        self.tp_max = self.tp_max.max(self.acc_tp);
        (self.acc, self.acc_lr, self.acc_ll, self.acc_rr, self.acc_tp, self.in_sub) = (0.0, 0.0, 0.0, 0.0, 0.0, 0);

        let (pos, filled, ring) = (self.pos, self.filled, self.ring);
        let last = move |k: usize| (1..=k.min(filled)).map(move |j| (pos + SUBS - j) % SUBS);
        let mean = move |k: usize, f: usize| last(k).map(|i| ring[i][f]).sum::<f64>() / k as f64;
        let rd = &mut self.reading;
        if self.filled >= 4 {
            let m = mean(4, 0);
            rd.momentary = lufs(m);
            // gating blocks: 400 ms, a new one every 100 ms (75 % overlap)
            self.gating.add(m);
            rd.integrated = self.gating.integrated();
        }
        if self.filled >= SUBS {
            let s = mean(SUBS, 0);
            rd.short_term = lufs(s);
            self.short.add(s);
            rd.range = self.short.range();
        }
        let (lr, ll, rr) = (mean(4, 1), mean(4, 2), mean(4, 3));
        rd.correlation = if ll * rr > 1e-18 { (lr / (ll * rr).sqrt()).clamp(-1.0, 1.0) } else { 0.0 };
        let db = |v: f64| if v > 1e-12 { 20.0 * v.log10() } else { f64::NEG_INFINITY };
        rd.true_peak = db(self.tp_max);
        let tp3 = last(SUBS).map(|i| ring[i][4]).fold(0.0, f64::max);
        rd.psr = if rd.short_term.is_finite() { db(tp3) - rd.short_term } else { 0.0 };
        rd.plr = if rd.integrated.is_finite() { rd.true_peak - rd.integrated } else { 0.0 };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(fs: f64, hz: f64, amp_db: f64, secs: f64) -> Vec<f32> {
        let a = 10f64.powf(amp_db / 20.0);
        (0..(fs * secs) as usize).map(|i| (a * (2.0 * std::f64::consts::PI * hz * i as f64 / fs).sin()) as f32).collect()
    }

    #[test]
    fn k_weighting_matches_the_standard_coefficients_at_48k() {
        let [s, h] = k_weighting(48_000.0);
        let close = |a: f64, b: f64| (a - b).abs() < 1e-9;
        assert!(close(s.b[0], 1.53512485958697) && close(s.b[1], -2.69169618940638) && close(s.b[2], 1.19839281085285));
        assert!(close(s.a[0], -1.69065929318241) && close(s.a[1], 0.73248077421585));
        assert!(close(h.a[0], -1.99004745483398) && close(h.a[1], 0.99007225036621));
    }

    #[test]
    fn a_1k_sine_at_minus_23_dbfs_in_both_channels_reads_minus_23_lufs() {
        // EBU Tech 3341 case 1: stereo sine, 1 kHz, -23 dBFS, reads -23.0 LUFS (+-0.1)
        for fs in [44_100.0, 48_000.0, 96_000.0] {
            let x = sine(fs, 1000.0, -23.0, 20.0);
            let mut m = Loudness::new(fs);
            m.push(&x, &x);
            let r = m.reading;
            for (what, v) in [("momentary", r.momentary), ("short-term", r.short_term), ("integrated", r.integrated)] {
                assert!((v + 23.0).abs() < 0.1, "{fs} Hz {what}: {v:.2}");
            }
            assert!(r.range < 0.2, "steady tone, range {:.2}", r.range);
            assert!((r.correlation - 1.0).abs() < 1e-6);
        }
    }

    #[test]
    fn the_relative_gate_ignores_quiet_passages() {
        // EBU Tech 3341 case 3-like: 10 s at -36, 60 s at -23, 10 s at -36: integrated -23.0
        let fs = 48_000.0;
        let mut x = sine(fs, 1000.0, -36.0, 10.0);
        x.extend(sine(fs, 1000.0, -23.0, 60.0));
        x.extend(sine(fs, 1000.0, -36.0, 10.0));
        let mut m = Loudness::new(fs);
        m.push(&x, &x);
        assert!((m.reading.integrated + 23.0).abs() < 0.1, "integrated {:.2}", m.reading.integrated);
    }

    #[test]
    fn loudness_range_of_two_levels_is_their_difference() {
        // EBU Tech 3342 case 1: 20 s at -20 LUFS then 20 s at -30 LUFS: LRA 10 LU (+-1)
        let fs = 48_000.0;
        let mut x = sine(fs, 1000.0, -20.0, 20.0);
        x.extend(sine(fs, 1000.0, -30.0, 20.0));
        let mut m = Loudness::new(fs);
        m.push(&x, &x);
        assert!((m.reading.range - 10.0).abs() < 1.0, "range {:.2}", m.reading.range);
    }

    #[test]
    fn true_peak_sees_the_peak_between_samples() {
        // fs/4 sine with a 45 degree phase: samples at -3 dB of the true peak
        let fs = 48_000.0;
        let x: Vec<f32> = (0..48_000).map(|i| (0.5 * (std::f64::consts::FRAC_PI_2 * i as f64 + std::f64::consts::FRAC_PI_4).sin()) as f32).collect();
        let mut m = Loudness::new(fs);
        m.push(&x, &x);
        let sample_peak = 20.0 * (x.iter().fold(0.0f32, |a, v| a.max(v.abs())) as f64).log10();
        assert!((m.reading.true_peak - (-6.02)).abs() < 0.2, "true peak {:.2}, sample peak {sample_peak:.2}", m.reading.true_peak);
        assert!(m.reading.true_peak > sample_peak + 2.5);
    }

    #[test]
    fn opposite_channels_correlate_at_minus_one_and_reset_starts_again() {
        let fs = 48_000.0;
        let x = sine(fs, 440.0, -12.0, 2.0);
        let y: Vec<f32> = x.iter().map(|v| -v).collect();
        let mut m = Loudness::new(fs);
        m.push(&x, &y);
        assert!((m.reading.correlation + 1.0).abs() < 1e-6);
        m.reset();
        assert!(m.reading.integrated.is_infinite() && m.reading.true_peak.is_infinite());
    }
}
