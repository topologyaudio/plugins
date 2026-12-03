//! Topology Spacemaker engine: a dynamic EQ that carves room for a key signal.
//!
//! The key (an external sidechain, or the input itself) is split into N log-spaced bands. Each band's level is
//! measured in dBFS, run through a threshold / ratio gain computer with a soft knee, limited to Depth (tilted
//! across the spectrum), optionally spread to neighbouring bands, and smoothed with attack / release time
//! constants. The result drives N peaking filters in series on the main signal. A band with no cut uses unity
//! coefficients, so with a quiet key the output is the input, bit for bit (after the optional lookahead delay).
//!
//! The filters overlap. Each band's filter gain is its cut divided by how much its neighbours contribute at its
//! centre, weighted by how much they are cutting themselves: a lone band cuts by its own amount, and equal cuts in
//! every band add up to that cut rather than to a multiple of it. The Depth dial is the deepest cut.
//!
//! Everything runs in f64. The gain computer, ballistics and filter coefficients run at a control rate of one
//! update per CTRL samples; the band detectors run every sample. Between two updates the filter coefficients
//! glide in a straight line, one small step per sample, so a fast attack does not step the filters every
//! CTRL samples. With a silent key and nothing left to release, the detectors, the control step and the filters
//! are all skipped.

use std::f64::consts::{LN_2, PI};

pub const MAX_BANDS: usize = 48;
pub const BAND_CHOICES: [usize; 5] = [8, 16, 24, 32, 48];
pub const MAX_LOOKAHEAD_MS: f64 = 10.0;
pub const MAX_DEPTH_DB: f64 = 24.0;
/// samples per control update
pub const CTRL: usize = 16;
/// soft-knee width of the gain computer
pub const KNEE_DB: f64 = 6.0;
/// filter bandwidth relative to the band spacing: wider than the spacing so that equal cuts join up without
/// scallops between the band centres
pub const BW_MULT: f64 = 1.5;
/// the detectors are two bandpass stages in series (12 dB/octave skirts, so a loud tone does not reach bands
/// octaves away); each stage's Q relative to the spacing Q keeps the passband flat between band centres
const DET_Q_MULT: f64 = 0.6;
/// detector power smoothing: this many cycles of the band's centre frequency, within the limits below
const DET_CYCLES: f64 = 1.5;
const DET_TC_MIN: f64 = 0.0005;
const DET_TC_MAX: f64 = 0.060;
/// cuts smaller than this become exactly zero (unity filter)
const SNAP_DB: f64 = 1e-4;
const FLUSH: f64 = 1e-25;
/// neighbours on each side that count in the overlap correction
const REACH: usize = 10;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Target {
    Stereo,
    Mid,
    Side,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Monitor {
    /// the carved signal
    Output,
    /// only what is being removed
    Delta,
    /// the key, limited to the band range
    Key,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Params {
    /// deepest cut per band, dB (0..24)
    pub depth_db: f64,
    /// key level per band where cutting starts, dBFS (sine peak)
    pub threshold_db: f64,
    /// dB of key over threshold per dB of cut is ratio / (ratio - 1)
    pub ratio: f64,
    /// time constant (63 %) of the cut coming in, ms
    pub attack_ms: f64,
    /// time constant (63 %) of the cut letting go, ms
    pub release_ms: f64,
    /// main signal delay so the cut can start before the key arrives, ms (reported as latency)
    pub lookahead_ms: f64,
    pub low_hz: f64,
    pub high_hz: f64,
    /// one of BAND_CHOICES
    pub bands: usize,
    /// Depth change per octave away from 1 kHz, dB/oct (positive = more cut in the highs)
    pub tilt_db_oct: f64,
    /// 0..1: how far a band's cut reaches into its neighbours
    pub spread: f64,
    /// key = the input itself (a dynamic resonance tamer) instead of the sidechain
    pub self_key: bool,
    pub target: Target,
    pub monitor: Monitor,
    /// 0..1 carved / dry blend
    pub mix: f64,
    pub output_db: f64,
}

impl Default for Params {
    fn default() -> Self {
        Params {
            depth_db: 6.0,
            threshold_db: -30.0,
            ratio: 4.0,
            attack_ms: 5.0,
            release_ms: 80.0,
            lookahead_ms: 0.0,
            low_hz: 40.0,
            high_hz: 18000.0,
            bands: 32,
            tilt_db_oct: 0.0,
            spread: 0.25,
            self_key: false,
            target: Target::Stereo,
            monitor: Monitor::Output,
            mix: 1.0,
            output_db: 0.0,
        }
    }
}

/// Static gain computer: cut in dB (positive) for a key level, before the Depth limit.
pub fn gain_computer(level_db: f64, threshold_db: f64, ratio: f64) -> f64 {
    let over = level_db - threshold_db;
    let k = KNEE_DB;
    let o = if over <= -k / 2.0 {
        0.0
    } else if over < k / 2.0 {
        (over + k / 2.0).powi(2) / (2.0 * k)
    } else {
        over
    };
    o * (1.0 - 1.0 / ratio.max(1.0))
}

/// Q of a bandpass whose bandwidth is `oct` octaves.
pub fn q_for(oct: f64) -> f64 {
    (1.0 / (2.0 * (LN_2 / 2.0 * oct).sinh())).clamp(0.3, 16.0)
}

/// alpha of an RBJ biquad whose bandwidth is `oct` octaves in the digital domain (bilinear warping undone, so
/// bands near the top of the range are as wide as the ones below them).
fn alpha_bw(w0: f64, oct: f64) -> f64 {
    let s = w0.sin();
    s * (LN_2 / 2.0 * oct * w0 / s).sinh()
}

/// Band centres (log-spaced, both ends included) and the spacing between them in octaves.
pub fn layout(low: f64, high: f64, n: usize, fs: f64) -> ([f64; MAX_BANDS], f64) {
    let n = n.clamp(2, MAX_BANDS);
    // lo stays far enough below Nyquist that hi always has room above it; nothing here can panic, whatever
    // the dials or the sample rate (f64::clamp panics when min > max, so it is not used for hi)
    let lo = if low.is_finite() { low } else { 40.0 }.max(10.0).min(fs * 0.40);
    let hi = if high.is_finite() { high } else { fs * 0.45 }.min(fs * 0.45).max(lo * 1.05);
    let oct = (hi / lo).log2();
    let step = oct / (n - 1) as f64;
    let mut f = [0.0; MAX_BANDS];
    for (k, v) in f.iter_mut().take(n).enumerate() {
        *v = lo * 2f64.powf(step * k as f64);
    }
    (f, step)
}

#[derive(Clone, Copy, Default, PartialEq)]
struct Coefs {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
}

impl Coefs {
    const UNITY: Coefs = Coefs { b0: 1.0, b1: 0.0, b2: 0.0, a1: 0.0, a2: 0.0 };
    const ZERO: Coefs = Coefs { b0: 0.0, b1: 0.0, b2: 0.0, a1: 0.0, a2: 0.0 };

    /// The step per sample that takes `self` to `to` in `steps` samples.
    fn step_to(&self, to: &Coefs, steps: f64) -> Coefs {
        Coefs { b0: (to.b0 - self.b0) / steps, b1: (to.b1 - self.b1) / steps, b2: (to.b2 - self.b2) / steps, a1: (to.a1 - self.a1) / steps, a2: (to.a2 - self.a2) / steps }
    }
    #[inline]
    fn advance(&mut self, d: &Coefs) {
        self.b0 += d.b0;
        self.b1 += d.b1;
        self.b2 += d.b2;
        self.a1 += d.a1;
        self.a2 += d.a2;
    }

    /// RBJ peaking filter from precomputed alpha = sin(w0)/(2Q) and cos(w0).
    fn peaking(alpha: f64, cos: f64, gain_db: f64) -> Self {
        let a = 10f64.powf(gain_db / 40.0);
        let a0 = 1.0 + alpha / a;
        Coefs {
            b0: (1.0 + alpha * a) / a0,
            b1: -2.0 * cos / a0,
            b2: (1.0 - alpha * a) / a0,
            a1: -2.0 * cos / a0,
            a2: (1.0 - alpha / a) / a0,
        }
    }
    /// RBJ bandpass, 0 dB at the centre, `oct` octaves wide.
    fn bandpass(f: f64, oct: f64, fs: f64) -> Self {
        let w0 = 2.0 * PI * f / fs;
        let cs = w0.cos();
        let al = alpha_bw(w0, oct);
        let a0 = 1.0 + al;
        Coefs { b0: al / a0, b1: 0.0, b2: -al / a0, a1: -2.0 * cs / a0, a2: (1.0 - al) / a0 }
    }
    fn highpass(f: f64, fs: f64) -> Self {
        let (sn, cs) = (2.0 * PI * f / fs).sin_cos();
        let al = sn / (2.0 * std::f64::consts::FRAC_1_SQRT_2);
        let a0 = 1.0 + al;
        Coefs { b0: (1.0 + cs) / 2.0 / a0, b1: -(1.0 + cs) / a0, b2: (1.0 + cs) / 2.0 / a0, a1: -2.0 * cs / a0, a2: (1.0 - al) / a0 }
    }
    fn lowpass(f: f64, fs: f64) -> Self {
        let (sn, cs) = (2.0 * PI * f / fs).sin_cos();
        let al = sn / (2.0 * std::f64::consts::FRAC_1_SQRT_2);
        let a0 = 1.0 + al;
        Coefs { b0: (1.0 - cs) / 2.0 / a0, b1: (1.0 - cs) / a0, b2: (1.0 - cs) / 2.0 / a0, a1: -2.0 * cs / a0, a2: (1.0 - al) / a0 }
    }
    /// |H| in dB at frequency f.
    fn response_db(&self, f: f64, fs: f64) -> f64 {
        let w = 2.0 * PI * f / fs;
        let (s1, c1) = w.sin_cos();
        let (s2, c2) = (2.0 * w).sin_cos();
        let nr = self.b0 + self.b1 * c1 + self.b2 * c2;
        let ni = -(self.b1 * s1 + self.b2 * s2);
        let dr = 1.0 + self.a1 * c1 + self.a2 * c2;
        let di = -(self.a1 * s1 + self.a2 * s2);
        10.0 * ((nr * nr + ni * ni) / (dr * dr + di * di)).log10()
    }
}

/// Transposed direct form II state.
#[derive(Clone, Copy, Default)]
struct State {
    s1: f64,
    s2: f64,
}

impl State {
    #[inline]
    fn run(&mut self, c: &Coefs, x: f64) -> f64 {
        let y = c.b0 * x + self.s1;
        self.s1 = c.b1 * x - c.a1 * y + self.s2;
        self.s2 = c.b2 * x - c.a2 * y;
        // both together: clearing one while the other still rings feeds the ring and it never runs out
        if self.s1.abs() < FLUSH && self.s2.abs() < FLUSH {
            self.s1 = 0.0;
            self.s2 = 0.0;
        }
        y
    }
    #[inline]
    fn idle(&self) -> bool {
        self.s1 == 0.0 && self.s2 == 0.0
    }
}

pub struct Engine {
    fs: f64,
    p: Params,
    n: usize,
    freq: [f64; MAX_BANDS],
    // per band: filter trig, overlap compensation, tilted depth
    alpha: [f64; MAX_BANDS],
    cos: [f64; MAX_BANDS],
    /// response at band b's centre of band b + d - REACH, per dB of that band's gain (1 dB probe)
    resp: [[f64; 2 * REACH + 1]; MAX_BANDS],
    /// sum of resp over all neighbours (every band cutting equally) ...
    overlap1: [f64; MAX_BANDS],
    /// ... and the correction of that 1 dB estimate at the band's actual depth (peaking filters are not linear in dB)
    nonlin: [f64; MAX_BANDS],
    depth: [f64; MAX_BANDS],
    // detectors
    det_c: [Coefs; MAX_BANDS],
    det_s: [[State; 2]; MAX_BANDS],
    pow: [f64; MAX_BANDS],
    pow_a: [f64; MAX_BANDS],
    key_db: [f64; MAX_BANDS],
    // cut and filters
    cut: [f64; MAX_BANDS],
    /// the coefficients in use this sample: they glide from one control update to the next
    eq_c: [Coefs; MAX_BANDS],
    /// where each glide ends (the last control update) and its step per sample
    eq_t: [Coefs; MAX_BANDS],
    eq_d: [Coefs; MAX_BANDS],
    eq_move: [bool; MAX_BANDS],
    any_move: bool,
    eq_s: [[State; MAX_BANDS]; 2],
    /// the key is silent and every detector has run out: the detectors are skipped
    det_quiet: bool,
    /// no band is cutting and every filter has run out: the filters are skipped
    flat: bool,
    att: f64,
    rel: f64,
    ctrl: usize,
    // lookahead
    delay: [Vec<f64>; 2],
    dpos: usize,
    dlen: usize,
    // key monitor
    mon_c: [Coefs; 2],
    mon_s: [State; 2],
    out_gain: f64,
}

impl Engine {
    /// Allocates the lookahead buffer: call outside the audio thread.
    pub fn new(rate: f32) -> Self {
        let fs = rate as f64;
        let cap = (MAX_LOOKAHEAD_MS * fs / 1000.0).ceil() as usize + 2;
        let mut e = Engine {
            fs,
            p: Params::default(),
            n: 0,
            freq: [0.0; MAX_BANDS],
            alpha: [0.0; MAX_BANDS],
            cos: [0.0; MAX_BANDS],
            resp: [[0.0; 2 * REACH + 1]; MAX_BANDS],
            overlap1: [1.0; MAX_BANDS],
            nonlin: [1.0; MAX_BANDS],
            depth: [0.0; MAX_BANDS],
            det_c: [Coefs::UNITY; MAX_BANDS],
            det_s: [[State::default(); 2]; MAX_BANDS],
            pow: [0.0; MAX_BANDS],
            pow_a: [0.0; MAX_BANDS],
            key_db: [-200.0; MAX_BANDS],
            cut: [0.0; MAX_BANDS],
            eq_c: [Coefs::UNITY; MAX_BANDS],
            eq_t: [Coefs::UNITY; MAX_BANDS],
            eq_d: [Coefs::ZERO; MAX_BANDS],
            eq_move: [false; MAX_BANDS],
            any_move: false,
            eq_s: [[State::default(); MAX_BANDS]; 2],
            det_quiet: true,
            flat: true,
            att: 0.0,
            rel: 0.0,
            ctrl: 0,
            delay: [vec![0.0; cap], vec![0.0; cap]],
            dpos: 0,
            dlen: 0,
            mon_c: [Coefs::UNITY; 2],
            mon_s: [State::default(); 2],
            out_gain: 1.0,
        };
        let p = e.p;
        e.relayout(&p);
        e.retime(&p);
        e.redepth(&p);
        e.dlen = e.lookahead_samples(&p);
        e
    }

    /// Clear all filter, detector and delay state; settings are kept.
    pub fn reset(&mut self) {
        self.det_s = [[State::default(); 2]; MAX_BANDS];
        self.pow = [0.0; MAX_BANDS];
        self.key_db = [-200.0; MAX_BANDS];
        self.cut = [0.0; MAX_BANDS];
        self.still();
        self.det_quiet = true;
        self.mon_s = [State::default(); 2];
        for d in self.delay.iter_mut() {
            d.iter_mut().for_each(|v| *v = 0.0);
        }
        self.dpos = 0;
        self.ctrl = 0;
    }

    /// Every filter back to unity with empty state.
    fn still(&mut self) {
        self.eq_c = [Coefs::UNITY; MAX_BANDS];
        self.eq_t = [Coefs::UNITY; MAX_BANDS];
        self.eq_move = [false; MAX_BANDS];
        self.any_move = false;
        self.eq_s = [[State::default(); MAX_BANDS]; 2];
        self.flat = true;
    }

    fn lookahead_samples(&self, p: &Params) -> usize {
        ((p.lookahead_ms.clamp(0.0, MAX_LOOKAHEAD_MS) * self.fs / 1000.0).round() as usize).min(self.delay[0].len() - 2)
    }

    /// Main-path delay in samples (report as plugin latency).
    pub fn latency(&self) -> usize {
        self.dlen
    }

    fn relayout(&mut self, p: &Params) {
        let n = if BAND_CHOICES.contains(&p.bands) { p.bands } else { 32 };
        if n != self.n {
            // a new band count starts from silence: old states belong to other frequencies
            self.det_s = [[State::default(); 2]; MAX_BANDS];
            self.pow = [0.0; MAX_BANDS];
            self.cut = [0.0; MAX_BANDS];
            self.still();
            self.det_quiet = true;
        }
        let (f, step) = layout(p.low_hz, p.high_hz, n, self.fs);
        // A jump of more than half an octave in one update (automation thrown between the extremes):
        // the filter and detector states belong to other frequencies, and gliding unrelated, often very
        // narrow, filters over that state can grow it without bound (NaN after about a second of
        // flipping Low between 20 Hz and 20 kHz every block). Start them from silence instead. Dial
        // moves change far less per update and keep gliding as before.
        if n == self.n && self.freq[0] > 0.0 && (0..n).any(|b| (f[b] / self.freq[b]).log2().abs() > 0.5) {
            self.det_s = [[State::default(); 2]; MAX_BANDS];
            self.pow = [0.0; MAX_BANDS];
            self.cut = [0.0; MAX_BANDS];
            self.still();
            self.det_quiet = true;
        }
        self.n = n;
        // detector stage: Q = DET_Q_MULT x the spacing Q, expressed as a bandwidth in octaves
        let qd = q_for(step) * DET_Q_MULT;
        let det_oct = 2.0 / LN_2 * (1.0 / (2.0 * qd)).asinh();
        self.freq = f;
        for b in 0..n {
            let w0 = 2.0 * PI * f[b] / self.fs;
            self.alpha[b] = alpha_bw(w0, step * BW_MULT);
            self.cos[b] = w0.cos();
            self.det_c[b] = Coefs::bandpass(f[b], det_oct, self.fs);
            let tc = (DET_CYCLES / f[b]).clamp(DET_TC_MIN, DET_TC_MAX);
            self.pow_a[b] = 1.0 - (-1.0 / (tc * self.fs)).exp();
        }
        // overlap compensation: the summed response of all bands at band b when each is cut by 1 dB
        const PROBE_DB: f64 = -1.0;
        for b in 0..n {
            let mut sum = 0.0;
            for d in 0..=2 * REACH {
                let j = b as isize + d as isize - REACH as isize;
                let r = if j < 0 || j >= n as isize {
                    0.0
                } else {
                    let j = j as usize;
                    Coefs::peaking(self.alpha[j], self.cos[j], PROBE_DB).response_db(f[b], self.fs) / PROBE_DB
                };
                self.resp[b][d] = r;
                sum += r;
            }
            self.overlap1[b] = sum.max(1.0);
        }
        let lo = f[0];
        let hi = f[n - 1];
        self.mon_c = [Coefs::highpass(lo, self.fs), Coefs::lowpass(hi.min(self.fs * 0.45), self.fs)];
    }

    fn retime(&mut self, p: &Params) {
        let step = CTRL as f64 / self.fs;
        self.att = (-step / (p.attack_ms.max(0.01) / 1000.0)).exp();
        self.rel = (-step / (p.release_ms.max(0.01) / 1000.0)).exp();
    }

    fn redepth(&mut self, p: &Params) {
        let d = p.depth_db.clamp(0.0, MAX_DEPTH_DB);
        for b in 0..self.n {
            self.depth[b] = if d <= 0.0 { 0.0 } else { (d + p.tilt_db_oct * (self.freq[b] / 1000.0).log2()).clamp(0.0, MAX_DEPTH_DB) };
        }
        // Peaking filters do not scale linearly in dB, so the 1 dB estimate is refined at the depth in use: with
        // every band at its depth, the summed response at each centre equals that depth.
        let n = self.n;
        for b in 0..n {
            let target = self.depth[b].max(1.0);
            let mut sum = 0.0;
            for j in b.saturating_sub(REACH)..=(b + REACH).min(n - 1) {
                let g = -self.depth[j].max(1.0) / self.overlap1[j];
                sum += Coefs::peaking(self.alpha[j], self.cos[j], g).response_db(self.freq[b], self.fs);
            }
            self.nonlin[b] = (-sum / target).max(0.5);
        }
    }

    pub fn set_params(&mut self, p: &Params) {
        let o = self.p;
        let first = self.n == 0;
        if first || o.low_hz != p.low_hz || o.high_hz != p.high_hz || o.bands != p.bands {
            self.relayout(p);
            self.redepth(p);
        }
        if first || o.attack_ms != p.attack_ms || o.release_ms != p.release_ms {
            self.retime(p);
        }
        if o.depth_db != p.depth_db || o.tilt_db_oct != p.tilt_db_oct {
            self.redepth(p);
        }
        if first || o.output_db != p.output_db {
            self.out_gain = 10f64.powf(p.output_db.clamp(-60.0, 24.0) / 20.0);
        }
        if o.lookahead_ms != p.lookahead_ms {
            self.dlen = self.lookahead_samples(p);
        }
        // 6. filters that sat idle in another mode start clean instead of resuming old state
        if o.target != p.target {
            self.eq_s = [[State::default(); MAX_BANDS]; 2];
        }
        if o.monitor != p.monitor {
            self.mon_s = [State::default(); 2];
        }
        self.p = *p;
    }

    /// One control step: levels -> gain computer -> depth -> spread -> ballistics -> filter coefficients.
    fn control(&mut self) {
        let n = self.n;
        let p = self.p;
        let mut t = [0.0f64; MAX_BANDS];
        for b in 0..n {
            let l = 10.0 * (2.0 * self.pow[b] + 1e-30).log10();
            self.key_db[b] = l;
            t[b] = gain_computer(l, p.threshold_db, p.ratio).min(self.depth[b]);
        }
        if p.spread > 0.0 {
            // each band's cut reaches its neighbours, falling off by w per band; capped by their own depth
            let w = p.spread.clamp(0.0, 1.0) * 0.85;
            for b in 1..n {
                t[b] = t[b].max(t[b - 1] * w);
            }
            for b in (0..n.saturating_sub(1)).rev() {
                t[b] = t[b].max(t[b + 1] * w);
            }
            for b in 0..n {
                t[b] = t[b].min(self.depth[b]);
            }
        }
        for b in 0..n {
            let c = if t[b] > self.cut[b] { self.att } else { self.rel };
            let mut v = t[b] + c * (self.cut[b] - t[b]);
            if v < SNAP_DB {
                v = 0.0;
            }
            self.cut[b] = v;
        }
        self.any_move = false;
        let mut unity = true;
        for b in 0..n {
            // the last glide ends exactly on its target; the next one starts from there
            let from = self.eq_t[b];
            self.eq_c[b] = from;
            let v = self.cut[b];
            if v == 0.0 {
                self.glide(b, from, Coefs::UNITY);
                unity &= from == Coefs::UNITY;
                continue;
            }
            unity = false;
            // neighbours count in proportion to how much they cut, up to fully
            let mut f = 0.0;
            for d in 0..=2 * REACH {
                let j = b as isize + d as isize - REACH as isize;
                if j >= 0 && (j as usize) < n {
                    f += self.resp[b][d] * (self.cut[j as usize] / v).min(1.0);
                }
            }
            let w = (self.cut[b] / self.depth[b].max(1e-9)).min(1.0);
            let f = (f * (1.0 + (self.nonlin[b] - 1.0) * w)).max(1.0);
            let to = Coefs::peaking(self.alpha[b], self.cos[b], -v / f);
            self.glide(b, from, to);
        }
        // asleep: nothing cutting, nothing gliding, every filter and detector run out
        self.det_quiet = self.det_quiet || (0..n).all(|b| self.pow[b] == 0.0 && self.det_s[b][0].idle() && self.det_s[b][1].idle());
        self.flat = unity && (0..n).all(|b| self.eq_s[0][b].idle() && self.eq_s[1][b].idle());
    }

    #[inline]
    fn glide(&mut self, b: usize, from: Coefs, to: Coefs) {
        self.eq_t[b] = to;
        self.eq_move[b] = to != from;
        if self.eq_move[b] {
            self.eq_d[b] = from.step_to(&to, CTRL as f64);
            self.any_move = true;
        }
    }

    #[inline]
    fn chain(&mut self, ch: usize, mut x: f64) -> f64 {
        if self.flat {
            return x;
        }
        for b in 0..self.n {
            let s = &mut self.eq_s[ch][b];
            let c = &self.eq_c[b];
            if *c == Coefs::UNITY && s.idle() {
                continue;
            }
            x = s.run(c, x);
        }
        x
    }

    /// Process one stereo frame of the main signal with one stereo frame of key.
    pub fn process(&mut self, main: [f32; 2], key: [f32; 2]) -> [f32; 2] {
        let p = self.p;
        // a NaN or infinity from upstream must not get into the filter states, where it would stay for good
        let clean = |v: f32| if v.is_finite() { v as f64 } else { 0.0 };
        let (xl, xr) = (clean(main[0]), clean(main[1]));
        let k = if !p.self_key {
            0.5 * (clean(key[0]) + clean(key[1]))
        } else if p.target == Target::Side {
            0.5 * (xl - xr)
        } else {
            0.5 * (xl + xr)
        };

        if k != 0.0 {
            self.det_quiet = false;
        }
        if !self.det_quiet {
            for b in 0..self.n {
                let y = self.det_s[b][0].run(&self.det_c[b], k);
                let y = self.det_s[b][1].run(&self.det_c[b], y);
                self.pow[b] += (y * y - self.pow[b]) * self.pow_a[b];
                // a silent key decays towards zero for ever: stop before the numbers go denormal
                if self.pow[b] < FLUSH {
                    self.pow[b] = 0.0;
                }
            }
        }
        if self.ctrl == 0 && !(self.det_quiet && self.flat) {
            self.control();
        }
        self.ctrl = (self.ctrl + 1) % CTRL;

        // lookahead: the main signal is delayed, the detectors are not
        let (dl, dr) = {
            let len = self.delay[0].len();
            self.delay[0][self.dpos] = xl;
            self.delay[1][self.dpos] = xr;
            let rp = (self.dpos + len - self.dlen) % len;
            self.dpos = (self.dpos + 1) % len;
            if self.dlen == 0 { (xl, xr) } else { (self.delay[0][rp], self.delay[1][rp]) }
        };

        let (wl, wr) = match p.target {
            Target::Stereo => (self.chain(0, dl), self.chain(1, dr)),
            Target::Mid => {
                let (m, s) = (0.5 * (dl + dr), 0.5 * (dl - dr));
                let m = self.chain(0, m);
                (m + s, m - s)
            }
            Target::Side => {
                let (m, s) = (0.5 * (dl + dr), 0.5 * (dl - dr));
                let s = self.chain(0, s);
                (m + s, m - s)
            }
        };

        if self.any_move {
            for b in 0..self.n {
                if self.eq_move[b] {
                    let d = self.eq_d[b];
                    self.eq_c[b].advance(&d);
                }
            }
        }

        let (ol, or) = match p.monitor {
            Monitor::Output => {
                if p.mix >= 1.0 {
                    (wl, wr)
                } else {
                    (dl + (wl - dl) * p.mix, dr + (wr - dr) * p.mix)
                }
            }
            Monitor::Delta => (dl - wl, dr - wr),
            Monitor::Key => {
                let y = self.mon_s[0].run(&self.mon_c[0], k);
                let y = self.mon_s[1].run(&self.mon_c[1], y);
                (y, y)
            }
        };
        let g = self.out_gain;
        [(ol * g) as f32, (or * g) as f32]
    }

    pub fn bands(&self) -> usize {
        self.n
    }
    /// Deepest cut across the bands right now, dB (positive).
    pub fn deepest_cut(&self) -> f32 {
        self.cut[..self.n].iter().fold(0.0f64, |m, c| m.max(*c)) as f32
    }
    /// Current cut per band, dB (positive).
    pub fn band_cut(&self) -> [f32; MAX_BANDS] {
        std::array::from_fn(|b| self.cut[b] as f32)
    }
    /// Key level per band, dBFS (sine peak).
    pub fn band_key(&self) -> [f32; MAX_BANDS] {
        std::array::from_fn(|b| self.key_db[b] as f32)
    }
    pub fn band_frequencies(&self) -> [f32; MAX_BANDS] {
        std::array::from_fn(|b| self.freq[b] as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;

    fn noise(seed: &mut u32) -> f32 {
        *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        ((*seed >> 8) as f32 / (1u32 << 23) as f32 - 1.0) * 0.25
    }

    #[test]
    fn quiet_key_is_bit_transparent() {
        for target in [Target::Stereo, Target::Mid, Target::Side] {
            let mut e = Engine::new(48_000.0);
            e.set_params(&Params { depth_db: 24.0, target, ..Params::default() });
            let mut seed = 1;
            for _ in 0..48_000 {
                let x = [noise(&mut seed), noise(&mut seed)];
                let y = e.process(x, [0.0, 0.0]);
                if target == Target::Stereo {
                    assert_eq!(y, x);
                } else {
                    assert!((y[0] - x[0]).abs() <= f32::EPSILON * x[0].abs().max(1e-6) * 2.0);
                }
            }
        }
    }

    #[test]
    fn lookahead_delays_by_its_latency() {
        let mut e = Engine::new(48_000.0);
        e.set_params(&Params { lookahead_ms: 5.0, ..Params::default() });
        assert_eq!(e.latency(), 240);
        let mut out = Vec::new();
        for i in 0..1000 {
            let x = if i == 10 { 1.0 } else { 0.0 };
            out.push(e.process([x, x], [0.0, 0.0])[0]);
        }
        assert_eq!(out.iter().position(|v| *v == 1.0), Some(250));
    }

    /// Cut in dB of a tone at band b's centre, with the same tone (loud) as the key.
    fn tone_cut(p: Params, f: f64, key_amp: f64) -> f64 {
        let fs = 48_000.0;
        let mut e = Engine::new(fs as f32);
        e.set_params(&p);
        let (mut ei, mut eo) = (0.0, 0.0);
        for i in 0..(fs as usize * 2) {
            let x = (TAU * f * i as f64 / fs).sin() * 0.25;
            let k = (TAU * f * i as f64 / fs).sin() * key_amp;
            let y = e.process([x as f32, x as f32], [k as f32, k as f32]);
            if i > fs as usize {
                ei += x * x;
                eo += (y[0] as f64).powi(2);
            }
        }
        10.0 * (ei / eo).log10()
    }

    #[test]
    fn depth_is_the_deepest_cut() {
        let p = Params { depth_db: 12.0, ratio: 20.0, threshold_db: -50.0, spread: 1.0, ..Params::default() };
        let (f, _) = layout(p.low_hz, p.high_hz, p.bands, 48_000.0);
        for b in [4, 12, 20] {
            let c = tone_cut(p, f[b], 0.9);
            println!("band {b} {:.0} Hz: cut {c:.2} dB", f[b]);
            assert!(c > 9.0 && c < 12.1, "cut {c}");
        }
    }

    #[test]
    fn a_lone_band_cuts_what_the_dials_say() {
        // tone key 10 dB over threshold at 4:1 -> 7.5 dB, spread off so the neighbours only see leakage
        let p = Params { depth_db: 24.0, ratio: 4.0, threshold_db: -30.0, spread: 0.0, ..Params::default() };
        let (f, _) = layout(p.low_hz, p.high_hz, p.bands, 48_000.0);
        for (b, key_db) in [(12, -20.0), (20, -20.0), (20, -27.0)] {
            let fs = 48_000.0;
            let mut e = Engine::new(fs as f32);
            e.set_params(&p);
            let amp = 10f64.powf(key_db / 20.0);
            let (mut ei, mut eo) = (0.0, 0.0);
            for i in 0..(fs as usize * 2) {
                let ph = TAU * f[b] * i as f64 / fs;
                let x = ph.sin() * 0.25;
                let y = e.process([x as f32, x as f32], [(ph.sin() * amp) as f32; 2]);
                if i > fs as usize {
                    ei += x * x;
                    eo += (y[0] as f64).powi(2);
                }
            }
            let c = 10.0 * (ei / eo).log10();
            let want = gain_computer(key_db, -30.0, 4.0);
            println!("lone band {b} key {key_db} dBFS: cut {c:.2} dB, gain computer {want:.2} dB");
            assert!((c - want).abs() < 0.6, "{c} vs {want}");
        }
    }

    #[test]
    fn below_threshold_nothing_happens() {
        // key at -6 dBFS, threshold 0 dB: below the 6 dB knee, which starts at -3 dB
        let p = Params { threshold_db: 0.0, ..Params::default() };
        let c = tone_cut(p, 1000.0, 0.5);
        assert!(c.abs() < 1e-6, "cut {c}");
    }

    /// Every corner of the dials at every common sample rate: no panic, no NaN.
    #[test]
    fn extreme_settings_never_panic_or_go_nan() {
        for rate in [22_050.0f32, 32_000.0, 44_100.0, 48_000.0, 96_000.0, 192_000.0] {
            let mut e = Engine::new(rate);
            let mut seed = 7;
            for bands in BAND_CHOICES {
                for (low, high) in [(20.0, 20.0), (20.0, 20_000.0), (20_000.0, 20.0), (20_000.0, 20_000.0), (19_000.0, 19_500.0)] {
                    for (depth, ratio, look) in [(0.0, 1.0, 0.0), (24.0, 20.0, 10.0)] {
                        let p = Params { bands, low_hz: low, high_hz: high, depth_db: depth, ratio, lookahead_ms: look, threshold_db: -60.0, attack_ms: 0.5, release_ms: 5.0, tilt_db_oct: 3.0, spread: 1.0, ..Params::default() };
                        e.set_params(&p);
                        for _ in 0..256 {
                            let x = [noise(&mut seed), noise(&mut seed)];
                            let y = e.process(x, [x[1] * 3.0, x[0] * 3.0]);
                            assert!(y[0].is_finite() && y[1].is_finite(), "{rate} Hz, {bands} bands, {low}-{high} Hz");
                        }
                    }
                }
            }
        }
    }

    /// Low or High thrown between their extremes on every block (automation gone wild) never
    /// produces a NaN, and the output stays near the input level (stress test 2026-12-03 found NaN).
    #[test]
    fn band_edges_flipped_every_block_stay_finite() {
        for (flip_low, rate) in [(true, 48_000.0f32), (false, 48_000.0), (true, 44_100.0), (true, 96_000.0)] {
            let mut e = Engine::new(rate);
            let mut seed = 11;
            let mut worst = 0.0f32;
            for block in 0..(rate as usize * 6 / 512) {
                let edge = if block % 2 == 0 { 20.0 } else { 20_000.0 };
                let p = if flip_low { Params { low_hz: edge, ..Params::default() } } else { Params { high_hz: edge, ..Params::default() } };
                e.set_params(&Params { depth_db: 24.0, threshold_db: -60.0, ratio: 20.0, ..p });
                for _ in 0..512 {
                    let x = [noise(&mut seed) * 0.5, noise(&mut seed) * 0.5];
                    let y = e.process(x, [x[1] * 2.0, x[0] * 2.0]);
                    assert!(y[0].is_finite() && y[1].is_finite(), "{rate} Hz, flip low {flip_low}, block {block}");
                    worst = worst.max(y[0].abs()).max(y[1].abs());
                }
            }
            assert!(worst < 2.0, "{rate} Hz, flip low {flip_low}: peak {worst}");
        }
    }

    /// Low and High swept over their whole range block by block (glides, no restart) stay finite.
    #[test]
    fn band_edges_swept_stay_finite() {
        let rate = 48_000.0f32;
        let mut e = Engine::new(rate);
        let mut seed = 5;
        let blocks = rate as usize * 4 / 64;
        let mut worst = 0.0f32;
        for block in 0..blocks {
            let u = (block as f64 / blocks as f64 * 2.0 * std::f64::consts::PI).sin().abs();
            let low = 20.0 * 1000f64.powf(u);
            e.set_params(&Params { low_hz: low, high_hz: 20_000.0 - low * 0.5, depth_db: 24.0, threshold_db: -60.0, ratio: 20.0, ..Params::default() });
            for _ in 0..64 {
                let x = [noise(&mut seed) * 0.5, noise(&mut seed) * 0.5];
                let y = e.process(x, [x[1] * 2.0, x[0] * 2.0]);
                assert!(y[0].is_finite() && y[1].is_finite(), "block {block}, low {low:.0} Hz");
                worst = worst.max(y[0].abs()).max(y[1].abs());
            }
        }
        assert!(worst < 2.0, "peak {worst}");
    }

    /// A NaN or infinity on the input or the key passes as silence and leaves nothing behind.
    #[test]
    fn bad_samples_do_not_stick() {
        let mut e = Engine::new(48_000.0);
        e.set_params(&Params { depth_db: 12.0, threshold_db: -60.0, ..Params::default() });
        let mut seed = 3;
        for i in 0..4_800 {
            let x = if i == 100 { [f32::NAN, f32::INFINITY] } else { [noise(&mut seed), noise(&mut seed)] };
            let k = if i == 200 { [f32::NEG_INFINITY, f32::NAN] } else { [noise(&mut seed), noise(&mut seed)] };
            let y = e.process(x, k);
            assert!(y[0].is_finite() && y[1].is_finite(), "sample {i}");
        }
        assert!(e.cut.iter().all(|c| c.is_finite()) && e.pow.iter().all(|c| c.is_finite()));
    }

    /// Self key in Side mode listens to the side signal: out-of-phase content gets carved.
    #[test]
    fn self_key_follows_the_side_signal_in_side_mode() {
        let fs = 48_000.0;
        let mut e = Engine::new(fs as f32);
        e.set_params(&Params { self_key: true, target: Target::Side, depth_db: 12.0, threshold_db: -40.0, ratio: 20.0, ..Params::default() });
        for i in 0..(fs as usize) {
            let x = (TAU * 1000.0 * i as f64 / fs).sin() as f32 * 0.5;
            e.process([x, -x], [0.0, 0.0]);
        }
        assert!(e.deepest_cut() > 6.0, "deepest cut {}", e.deepest_cut());
    }

    /// Switching lookahead on mid-stream plays what just went in, not whatever the buffer held before.
    #[test]
    fn switching_lookahead_on_plays_recent_audio() {
        let mut e = Engine::new(48_000.0);
        e.set_params(&Params { lookahead_ms: 0.0, ..Params::default() });
        let mut hist = Vec::new();
        let mut seed = 11;
        for _ in 0..2_000 {
            let x = noise(&mut seed);
            hist.push(x);
            e.process([x, x], [0.0, 0.0]);
        }
        e.set_params(&Params { lookahead_ms: 5.0, ..Params::default() });
        let x = noise(&mut seed);
        hist.push(x);
        let y = e.process([x, x], [0.0, 0.0]);
        assert_eq!(y[0], hist[hist.len() - 1 - 240]);
    }

    #[test]
    fn gain_computer_shape() {
        assert_eq!(gain_computer(-40.0, -30.0, 4.0), 0.0);
        assert!((gain_computer(-10.0, -30.0, 4.0) - 15.0).abs() < 1e-9);
        assert!((gain_computer(-30.0, -30.0, 2.0) - 0.375).abs() < 1e-9);
    }

    #[test]
    fn attack_time_constant_is_the_dial() {
        // a key step far above threshold: the cut should reach 63 % of its target one attack time later
        let fs = 48_000.0;
        let p = Params { depth_db: 12.0, ratio: 20.0, threshold_db: -60.0, attack_ms: 50.0, spread: 0.0, ..Params::default() };
        let mut e = Engine::new(fs);
        e.set_params(&p);
        let (f, _) = layout(p.low_hz, p.high_hz, p.bands, fs as f64);
        let b = 20;
        let mut t63 = None;
        for i in 0..(fs as usize) {
            let k = (TAU * f[b] * i as f64 / fs as f64).sin() as f32;
            e.process([0.0, 0.0], [k, k]);
            if t63.is_none() && e.cut[b] >= 12.0 * (1.0 - (-1f64).exp()) {
                t63 = Some(i as f64 / fs as f64 * 1000.0);
            }
        }
        let t = t63.unwrap();
        println!("63 % after {t:.1} ms (dial 50 ms, band {:.0} Hz)", f[b]);
        assert!((t - 50.0).abs() < 6.0, "{t}");
    }

    /// A fast attack moves the filters smoothly: a pure tone under a pulsing key picks up no splatter far above it.
    #[test]
    fn a_fast_attack_does_not_step_the_filters() {
        let fs = 48_000.0;
        let mut e = Engine::new(fs as f32);
        e.set_params(&Params { depth_db: 12.0, threshold_db: -40.0, ratio: 2.5, attack_ms: 0.5, release_ms: 60.0, ..Params::default() });
        let hp = Coefs::highpass(12_000.0, fs);
        let mut st = [State::default(); 3];
        let (mut tone, mut high) = (0.0, 0.0);
        for i in 0..(fs as usize * 4) {
            let t = i as f64 / fs;
            let x = (TAU * 1000.0 * t).sin() * 0.5;
            let tk = t % 0.25;
            let k = (TAU * 1000.0 * tk).sin() * (-tk / 0.05).exp() * 0.9;
            let mut y = e.process([x as f32; 2], [k as f32; 2])[0] as f64;
            for s in st.iter_mut() {
                y = s.run(&hp, y);
            }
            // after the first second: the tone starting from nothing is a click of its own
            if i >= fs as usize {
                tone += x * x;
                high += y * y;
            }
        }
        let db = 10.0 * (high / tone).log10();
        println!("above 12 kHz: {db:.1} dB below the tone");
        assert!(db < -85.0, "{db}");
    }

    /// When the key stops, the engine goes to sleep (bit-exact pass-through) and wakes with the key.
    #[test]
    fn a_silent_key_puts_the_engine_to_sleep_and_a_key_wakes_it() {
        let fs = 48_000.0;
        let mut e = Engine::new(fs as f32);
        e.set_params(&Params { depth_db: 12.0, threshold_db: -40.0, release_ms: 30.0, ..Params::default() });
        let mut seed = 5;
        let key = |i: usize| ((TAU * 1000.0 * i as f64 / fs).sin() * 0.5) as f32;
        for i in 0..24_000 {
            e.process([noise(&mut seed); 2], [key(i); 2]);
        }
        assert!(e.deepest_cut() > 6.0 && !e.flat && !e.det_quiet);
        // ten seconds of silent key: everything runs out
        for _ in 0..480_000 {
            e.process([noise(&mut seed); 2], [0.0; 2]);
        }
        assert!(e.flat && e.det_quiet && e.deepest_cut() == 0.0, "flat {} quiet {} cut {}", e.flat, e.det_quiet, e.deepest_cut());
        for _ in 0..1000 {
            let x = [noise(&mut seed), noise(&mut seed)];
            assert_eq!(e.process(x, [0.0; 2]), x);
        }
        for i in 0..4_800 {
            e.process([noise(&mut seed); 2], [key(i); 2]);
        }
        assert!(e.deepest_cut() > 6.0, "cut after the key came back: {}", e.deepest_cut());
    }
}
