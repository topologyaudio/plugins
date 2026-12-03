//! Topology Limiter: a transparent lookahead peak limiter.
//!
//! Signal path, per channel: input gain, then the audio is delayed by the lookahead (plus the
//! detector's own delay). The detector finds the gain each sample needs so that its peak stays at
//! the ceiling (with true peak on, the peak of the signal between this sample and the next as two
//! true-peak readings see it: the BS.1770 4x interpolation the Meter uses and an 8x windowed sinc,
//! whichever is higher; a converter reconstructs about the same). Each need is then spread to the
//! `SPREAD` samples on either side, so the gain is flat across the stretch of audio that shapes the
//! waveform between the samples of a peak: a gain that changes there would itself push the
//! reconstructed peak past the ceiling. That gain is held at its minimum over the lookahead window and
//! then averaged over the same window, so the gain is already down when the peak arrives and it gets
//! there along a smooth ramp, with no step. When the gain rises again it follows a release curve.
//! Below the ceiling the gain is exactly 1 and the output is the input, delayed, bit for bit.
//!
//! Nothing here allocates once `prepare` has run; `process` is safe on the audio thread.
use ij_dsp::common::{scrub, Oversampler4x};

/// Phases of the 8x true-peak interpolator.
const PHASES: usize = 8;
/// Half length of its windowed-sinc kernel, in base samples.
const HALF: usize = 16;
/// The detector's delay: that of the 4x interpolator (the BS.1770 one the Meter uses), which is the
/// longer of the two; the 8x reading is delayed to line up with it.
const DET_DELAY: usize = Oversampler4x::latency() / 2;
/// Samples on either side of a peak that get the peak's gain: the reach of the longer kernel
/// (see the module notes).
const SPREAD: usize = DET_DELAY;
/// Delay from the input to the point the gain path works on: the detector, then the spread.
const UP_DELAY: usize = DET_DELAY + SPREAD;

/// Peak of the signal between one sample and the next, from an 8x windowed-sinc interpolation
/// (Hann window, +-16 samples). Fixed storage; the newest 2 * HALF samples are kept twice so the
/// kernel always reads one contiguous run.
struct TruePeak {
    buf: [f64; 4 * HALF],
    pos: usize,
    table: [[f64; 2 * HALF]; PHASES],
}
impl TruePeak {
    fn new() -> Self {
        let mut table = [[0.0; 2 * HALF]; PHASES];
        for (k, row) in table.iter_mut().enumerate() {
            for (j, t) in row.iter_mut().enumerate() {
                // buffer slot j (oldest first) lies HALF - 1 - j samples before the centre; the point
                // read is k / PHASES after the centre
                let u = (HALF as f64 - 1.0 - j as f64) + k as f64 / PHASES as f64;
                let sinc = if u.abs() < 1e-12 { 1.0 } else { (std::f64::consts::PI * u).sin() / (std::f64::consts::PI * u) };
                let w = if u.abs() < HALF as f64 { 0.5 + 0.5 * (std::f64::consts::PI * u / HALF as f64).cos() } else { 0.0 };
                *t = sinc * w;
            }
        }
        Self { buf: [0.0; 4 * HALF], pos: 0, table }
    }
    fn reset(&mut self) {
        self.buf = [0.0; 4 * HALF];
        self.pos = 0;
    }
    /// Push one sample; returns the sample HALF steps back and the largest magnitude of the
    /// waveform from it up to (not including) the next sample.
    #[inline]
    fn push(&mut self, x: f64, interpolate: bool) -> (f64, f64) {
        let n = 2 * HALF;
        self.buf[self.pos] = x;
        self.buf[self.pos + n] = x;
        self.pos = (self.pos + 1) % n;
        // oldest .. newest, contiguous
        let w = &self.buf[self.pos..self.pos + n];
        let centre = w[HALF - 1];
        let mut peak = centre.abs();
        if interpolate {
            for row in &self.table[1..] {
                let mut acc = 0.0;
                for (a, b) in w.iter().zip(row.iter()) {
                    acc += a * b;
                }
                peak = peak.max(acc.abs());
            }
        }
        (centre, peak)
    }
}

/// Longest lookahead, milliseconds.
pub const MAX_LOOKAHEAD_MS: f64 = 5.0;
/// Highest sample rate the buffers are sized for at `prepare`; higher rates still work, with the
/// lookahead capped to what the buffers hold.
const MAX_RATE: f64 = 384_000.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LimiterParams {
    /// gain before the limiter, dB (0..24)
    pub input_db: f64,
    /// the highest level that leaves the limiter, dBFS (sample peak) or dBTP (true peak)
    pub ceiling_db: f64,
    /// release time, ms
    pub release_ms: f64,
    /// lookahead, ms (also the attack: the gain reaches its target over this time)
    pub lookahead_ms: f64,
    /// 0 = each channel limited on its own, 1 = both channels share the gain
    pub link: f64,
    /// detect inter-sample (true) peaks with a 4x interpolator
    pub true_peak: bool,
    /// release slows down while the limiting is sustained, so dense material does not pump
    pub adaptive: bool,
}

impl Default for LimiterParams {
    fn default() -> Self {
        Self { input_db: 0.0, ceiling_db: -1.0, release_ms: 60.0, lookahead_ms: 1.5, link: 1.0, true_peak: true, adaptive: true }
    }
}

/// Sliding minimum over the last `w` values (monotonic queue on fixed storage).
struct MinWindow {
    vals: Vec<f64>,
    idx: Vec<u64>,
    head: usize,
    len: usize,
    t: u64,
}
impl MinWindow {
    fn new(cap: usize) -> Self {
        Self { vals: vec![1.0; cap], idx: vec![0; cap], head: 0, len: 0, t: 0 }
    }
    fn reset(&mut self) {
        self.head = 0;
        self.len = 0;
        self.t = 0;
    }
    #[inline]
    fn push(&mut self, v: f64, w: usize) -> f64 {
        let cap = self.vals.len();
        // drop larger values from the back: they can never be the minimum again
        while self.len > 0 {
            let back = (self.head + self.len - 1) % cap;
            if self.vals[back] >= v {
                self.len -= 1;
            } else {
                break;
            }
        }
        let at = (self.head + self.len) % cap;
        self.vals[at] = v;
        self.idx[at] = self.t;
        self.len += 1;
        // drop values that left the window from the front
        while self.idx[self.head] + (w as u64) <= self.t {
            self.head = (self.head + 1) % cap;
            self.len -= 1;
        }
        self.t += 1;
        self.vals[self.head]
    }
}

/// Moving average over the last `w` values. Kept as an exact sum of the window (recomputed now
/// and then) so rounding cannot drift the average above the values it averages.
struct Boxcar {
    ring: Vec<f64>,
    pos: usize,
    sum: f64,
    count: u32,
}
impl Boxcar {
    fn new(cap: usize) -> Self {
        Self { ring: vec![1.0; cap], pos: 0, sum: 0.0, count: 0 }
    }
    fn reset(&mut self, w: usize) {
        self.reset_to(w, 1.0);
    }
    fn reset_to(&mut self, w: usize, v: f64) {
        self.ring.iter_mut().for_each(|x| *x = v);
        self.pos = 0;
        self.sum = w as f64 * v;
        self.count = 0;
    }
    #[inline]
    fn push(&mut self, v: f64, w: usize) -> f64 {
        let cap = self.ring.len();
        let old = self.ring[(self.pos + cap - w) % cap];
        self.ring[self.pos] = v;
        self.pos = (self.pos + 1) % cap;
        self.sum += v - old;
        self.count += 1;
        if self.count >= 4096 {
            self.count = 0;
            self.sum = (0..w).map(|k| self.ring[(self.pos + cap - 1 - k) % cap]).sum();
        }
        self.sum / w as f64
    }
}

/// Plain delay line.
struct Delay {
    ring: Vec<f64>,
    pos: usize,
}
impl Delay {
    fn new(cap: usize) -> Self {
        Self { ring: vec![0.0; cap], pos: 0 }
    }
    fn reset(&mut self) {
        self.ring.iter_mut().for_each(|x| *x = 0.0);
        self.pos = 0;
    }
    #[inline]
    fn push(&mut self, v: f64, d: usize) -> f64 {
        let cap = self.ring.len();
        self.ring[self.pos] = v;
        let out = self.ring[(self.pos + cap - d) % cap];
        self.pos = (self.pos + 1) % cap;
        out
    }
}

struct Channel {
    up: Oversampler4x,
    tp: TruePeak,
    /// lines the 8x reading up with the 4x one
    tp_delay: Delay,
    /// each need spread to SPREAD samples on either side (a minimum over 2 * SPREAD + 1)
    spread: MinWindow,
    audio: Delay,
    min: MinWindow,
    avg: Boxcar,
    gain: f64,
}

pub struct Limiter {
    pub p: LimiterParams,
    sr: f64,
    ch: [Channel; 2],
    /// lookahead in samples (the window of the minimum and of the average)
    look: usize,
    in_gain: f64,
    ceiling: f64,
    release_coef: f64,
    /// slow follower of the gain reduction (dB), for the adaptive release
    sustained: f64,
    sustained_coef: f64,
    gr_max: f32,
    /// samples the last guard had to cut (should stay 0; the tests read it)
    pub guard_hits: u64,
}

fn channel(cap: usize) -> Channel {
    Channel {
        up: Oversampler4x::default(),
        tp: TruePeak::new(),
        tp_delay: Delay::new(DET_DELAY + 1),
        spread: MinWindow::new(2 * SPREAD + 3),
        audio: Delay::new(cap + UP_DELAY + 2),
        min: MinWindow::new(cap + 2),
        avg: Boxcar::new(cap + 2),
        gain: 1.0,
    }
}

impl Default for Limiter {
    fn default() -> Self {
        let cap = (MAX_LOOKAHEAD_MS * 1e-3 * MAX_RATE).ceil() as usize;
        let mut l = Self {
            p: LimiterParams::default(),
            sr: 48_000.0,
            ch: [channel(cap), channel(cap)],
            look: 1,
            in_gain: 1.0,
            ceiling: 1.0,
            release_coef: 0.0,
            sustained: 0.0,
            sustained_coef: 0.0,
            gr_max: 0.0,
            guard_hits: 0,
        };
        for c in l.ch.iter_mut() {
            c.up.prepare();
        }
        l.apply();
        l
    }
}

impl Limiter {
    pub fn prepare(&mut self, sample_rate: f64) {
        self.sr = sample_rate.max(8000.0);
        self.apply();
        self.reset();
    }

    pub fn reset(&mut self) {
        let w = self.look;
        for c in self.ch.iter_mut() {
            c.up.reset();
            c.tp.reset();
            c.tp_delay.reset();
            c.spread.reset();
            c.audio.reset();
            c.min.reset();
            c.avg.reset(w);
            c.gain = 1.0;
        }
        self.sustained = 0.0;
        self.gr_max = 0.0;
    }

    pub fn set_params(&mut self, p: LimiterParams) {
        let look_before = self.look;
        self.p = p;
        self.apply();
        if self.look != look_before {
            // A new window length (the latency changed too): restart the gain path from the gain in
            // effect now, never from 1, so nothing already in the delay line passes unlimited.
            let w = self.look;
            for c in self.ch.iter_mut() {
                let g = c.gain;
                c.min.reset();
                c.min.push(g, w + 1);
                c.avg.reset_to(w, g);
            }
        }
    }

    fn apply(&mut self) {
        let p = &self.p;
        let cap = self.ch[0].min.vals.len() - 2;
        self.look = ((p.lookahead_ms.clamp(0.1, MAX_LOOKAHEAD_MS) * 1e-3 * self.sr).round() as usize).clamp(1, cap);
        self.in_gain = 10f64.powf(p.input_db.clamp(-24.0, 36.0) / 20.0);
        self.ceiling = 10f64.powf(p.ceiling_db.clamp(-30.0, 0.0) / 20.0);
        self.release_coef = (-1.0 / (p.release_ms.clamp(0.1, 5000.0) * 1e-3 * self.sr)).exp();
        self.sustained_coef = (-1.0 / (0.4 * self.sr)).exp();
    }

    /// Samples of delay the plugin reports: the lookahead, plus the detector's delay and the spread.
    /// Both are always included so switching true peak does not move the latency.
    pub fn latency(&self) -> usize {
        self.look + UP_DELAY
    }

    /// Largest gain reduction since the last call, dB (positive).
    pub fn gr_db(&mut self) -> f32 {
        let g = self.gr_max;
        self.gr_max = 0.0;
        g
    }

    pub fn process(&mut self, l: &mut [f32], r: &mut [f32]) {
        scrub(l, r);
        let n = l.len().min(r.len());
        let look = self.look;
        let (ceiling, in_gain, link) = (self.ceiling, self.in_gain, self.p.link.clamp(0.0, 1.0));
        let (true_peak, adaptive) = (self.p.true_peak, self.p.adaptive);
        let mut worst = 1.0f64;
        let mut guarded = 0u64;
        for i in 0..n {
            let x = [l[i] as f64 * in_gain, r[i] as f64 * in_gain];
            // peak each channel's detector sees, for the sample DET_DELAY steps back
            let mut pk = [0.0f64; 2];
            for c in 0..2 {
                let ch = &mut self.ch[c];
                let (centre, p8) = ch.tp.push(x[c], true_peak);
                // the 8x reading and the plain sample, DET_DELAY - HALF more steps back
                let p8 = ch.tp_delay.push(if true_peak { p8 } else { centre.abs() }, DET_DELAY - HALF);
                pk[c] = if true_peak {
                    let mut o = [0.0; 4];
                    ch.up.up(x[c], &mut o);
                    o.iter().fold(p8, |m, v| m.max(v.abs()))
                } else {
                    p8
                };
            }
            let shared = pk[0].max(pk[1]);
            // how slowly the gain may come back
            let rel = if adaptive {
                // up to four times slower while the limiter has been working hard for a while
                let slow = 1.0 + (self.sustained / 3.0).min(3.0);
                self.release_coef.powf(1.0 / slow)
            } else {
                self.release_coef
            };
            for c in 0..2 {
                let ch = &mut self.ch[c];
                let peak = link * shared + (1.0 - link) * pk[c];
                let need = if peak > ceiling { ceiling / peak } else { 1.0 };
                // the need of the sample SPREAD steps further back, spread to SPREAD samples each side
                let need = ch.spread.push(need, 2 * SPREAD + 1);
                // window of look + 1 so the average below already contains the peak's own need
                let held = ch.min.push(need, look + 1);
                let target = ch.avg.push(held, look);
                ch.gain = if target < ch.gain { target } else { target + (ch.gain - target) * rel };
                let y = ch.audio.push(x[c], look + UP_DELAY) * ch.gain;
                // A last guard for what averaging and rounding can leave: never past the ceiling.
                let yc = y.clamp(-ceiling, ceiling);
                if (y - yc).abs() > 1e-9 {
                    guarded += 1;
                }
                let y = yc;
                if c == 0 {
                    l[i] = y as f32;
                } else {
                    r[i] = y as f32;
                }
                worst = worst.min(ch.gain);
            }
            let gr_now = -20.0 * self.ch[0].gain.min(self.ch[1].gain).max(1e-9).log10();
            self.sustained = gr_now + (self.sustained - gr_now) * self.sustained_coef;
        }
        self.guard_hits += guarded;
        let gr = (-20.0 * worst.max(1e-9).log10()) as f32;
        if gr > self.gr_max {
            self.gr_max = gr;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// True peak of the output, dBTP, the way the stress test's ruler reads it (8x, +-16 samples,
    /// Hann-windowed sinc), written out independently of the detector.
    fn tp_dbfs(x: &[f32]) -> f64 {
        const RATE: usize = 8;
        const H: i64 = 16;
        let mut table = vec![0.0f64; RATE * 2 * H as usize];
        for k in 0..RATE {
            for m in -H..H {
                let u = m as f64 + k as f64 / RATE as f64;
                let s = if u.abs() < 1e-12 { 1.0 } else { (std::f64::consts::PI * u).sin() / (std::f64::consts::PI * u) };
                let w = if u.abs() < H as f64 { 0.5 + 0.5 * (std::f64::consts::PI * u / H as f64).cos() } else { 0.0 };
                table[k * 2 * H as usize + (m + H) as usize] = s * w;
            }
        }
        let mut mx = 0.0f64;
        for n in H as usize..x.len().saturating_sub(H as usize) {
            for k in 0..RATE {
                let tb = &table[k * 2 * H as usize..];
                let mut acc = 0.0;
                for m in -H..H {
                    acc += x[(n as i64 - m) as usize] as f64 * tb[(m + H) as usize];
                }
                mx = mx.max(acc.abs());
            }
        }
        20.0 * mx.max(1e-12).log10()
    }
    /// BS.1770-4 style 4x reading (the Meter plugin's interpolator), of everything after `skip`
    /// (the interpolator runs over the whole signal, so it does not ring on a cold start).
    fn tp4_dbfs(l: &[f32], skip: usize) -> f64 {
        let mut up = ij_dsp::common::Oversampler4x::default();
        up.prepare();
        let mut m = 0.0f64;
        for (i, &x) in l.iter().enumerate() {
            let mut o = [0.0; 4];
            up.up(x as f64, &mut o);
            if i >= skip + Oversampler4x::latency() / 2 {
                for v in o {
                    m = m.max(v.abs());
                }
            }
        }
        20.0 * m.max(1e-12).log10()
    }

    fn sp_dbfs(l: &[f32]) -> f64 {
        20.0 * (l.iter().fold(0.0f32, |m, x| m.max(x.abs())) as f64).max(1e-12).log10()
    }

    fn noise(n: usize, seed: u32, amp: f32) -> Vec<f32> {
        let mut s = seed;
        (0..n)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                (s as f32 / u32::MAX as f32 * 2.0 - 1.0) * amp
            })
            .collect()
    }

    fn run(p: LimiterParams, l: &[f32], r: &[f32]) -> (Vec<f32>, Vec<f32>, usize) {
        let mut lim = Limiter::default();
        lim.prepare(48_000.0);
        lim.set_params(p);
        lim.reset();
        let (mut a, mut b) = (l.to_vec(), r.to_vec());
        for (ca, cb) in a.chunks_mut(512).zip(b.chunks_mut(512)) {
            lim.process(ca, cb);
        }
        (a, b, lim.latency())
    }

    /// The signals of the stress test's ceiling check: music-like (tones, a kick and noise), white
    /// noise at +24 dBFS, a 50 Hz square, a sine at fs/4 whose samples sit 3 dB under its peak, impulses.
    fn ceiling_signal(kind: usize, sr: f64, n: usize, seed: u32) -> Vec<f32> {
        let hot = noise(n, seed, 1.0);
        (0..n)
            .map(|i| {
                let t = i as f64 / sr;
                let tau = std::f64::consts::TAU;
                match kind {
                    0 => {
                        let kick = (-((t % 0.5) * 30.0)).exp() * (tau * 55.0 * t).sin();
                        let tones = 0.3 * (tau * 220.0 * t).sin() + 0.2 * (tau * 1661.0 * t).sin() + 0.15 * (tau * 7040.0 * t).sin() + 0.1 * (tau * (sr * 0.23) * t).sin();
                        (0.6 * kick + tones + 0.15 * hot[i] as f64) as f32
                    }
                    1 => hot[i] * 15.8,
                    2 => if (t * 50.0) % 1.0 < 0.5 { 1.0 } else { -1.0 },
                    3 => (tau * (sr * 0.25 * 1.0003) * t + std::f64::consts::FRAC_PI_4).sin() as f32,
                    _ => if i % 4800 == 1000 { 1.0 } else { 0.0 },
                }
            })
            .collect()
    }

    /// The ceiling holds between the samples too, at every rate the stress test uses and at extreme
    /// drive: at most 0.01 dB over by an independent 16x ruler and by the BS.1770 4x reading.
    #[test]
    fn true_peaks_stay_under_the_ceiling_at_every_rate_and_drive() {
        // (input dB, ceiling dB, lookahead ms, release ms, adaptive)
        let variants = [(24.0, -1.0, 1.5, 60.0, true), (24.0, -1.0, 0.5, 1.0, true), (24.0, -12.0, 1.5, 60.0, false), (12.0, 0.0, 1.5, 60.0, true), (6.0, -1.0, 1.5, 60.0, true), (3.0, -1.0, 1.5, 60.0, true)];
        let mut worst: (f64, String) = (-99.0, String::new());
        for sr in [44_100.0, 48_000.0, 96_000.0, 192_000.0] {
            for (v, &(input, ceiling, look, rel, adaptive)) in variants.iter().enumerate() {
                for kind in 0..5 {
                    let n = (sr * 0.25) as usize;
                    let (l, r) = (ceiling_signal(kind, sr, n, 3 + kind as u32), ceiling_signal(kind, sr, n, 17 + kind as u32));
                    let mut lim = Limiter::default();
                    lim.prepare(sr);
                    lim.set_params(LimiterParams { input_db: input, ceiling_db: ceiling, lookahead_ms: look, release_ms: rel, adaptive, ..Default::default() });
                    lim.reset();
                    let (mut a, mut b) = (l.clone(), r.clone());
                    for (ca, cb) in a.chunks_mut(512).zip(b.chunks_mut(512)) {
                        lim.process(ca, cb);
                    }
                    let skip = lim.latency() + 64;
                    for (ch, y) in [&a, &b].into_iter().enumerate() {
                        let over = tp_dbfs(&y[skip..]).max(tp4_dbfs(y, skip)) - ceiling;
                        if over > worst.0 {
                            worst = (over, format!("{sr} Hz, variant {v}, signal {kind}, channel {ch}"));
                        }
                    }
                }
            }
        }
        println!("worst: {:.4} dB over the ceiling ({})", worst.0, worst.1);
        assert!(worst.0 <= 0.01, "{:.4} dB over the ceiling at {}", worst.0, worst.1);
    }

    /// Diagnostic table (cargo test -p ij-limiter --release -- --ignored --nocapture ceiling_table)
    #[test]
    #[ignore]
    fn ceiling_table() {
        let variants = [(24.0, -1.0, 1.5, 60.0, true), (24.0, -1.0, 0.5, 1.0, true), (24.0, -12.0, 1.5, 60.0, false), (12.0, 0.0, 1.5, 60.0, true), (6.0, -1.0, 1.5, 60.0, true), (3.0, -1.0, 1.5, 60.0, true)];
        let rates: Vec<f64> = std::env::var("LIM_RATES").ok().map(|s| s.split(',').map(|x| x.parse().unwrap()).collect()).unwrap_or(vec![44_100.0]);
        for sr in rates {
            for (v, &(input, ceiling, look, rel, adaptive)) in variants.iter().enumerate() {
                let mut row = format!("{sr} v{v}:");
                for kind in 0..5 {
                    let n = (sr * 0.3) as usize;
                    let (l, r) = (ceiling_signal(kind, sr, n, 3 + kind as u32), ceiling_signal(kind, sr, n, 17 + kind as u32));
                    let mut lim = Limiter::default();
                    lim.prepare(sr);
                    lim.set_params(LimiterParams { input_db: input, ceiling_db: ceiling, lookahead_ms: look, release_ms: rel, adaptive, ..Default::default() });
                    lim.reset();
                    let (mut a, mut b) = (l.clone(), r.clone());
                    for (ca, cb) in a.chunks_mut(512).zip(b.chunks_mut(512)) {
                        lim.process(ca, cb);
                    }
                    let skip = lim.latency() + 64;
                    let o16 = tp_dbfs(&a[skip..]).max(tp_dbfs(&b[skip..])) - ceiling;
                    let o4 = tp4_dbfs(&a, skip).max(tp4_dbfs(&b, skip)) - ceiling;
                    row += &format!("  s{kind} {o16:+.3}/{o4:+.3} g{}", lim.guard_hits);
                }
                println!("{row}");
            }
        }
    }

    #[test]
    fn below_the_ceiling_the_output_is_the_delayed_input_bit_for_bit() {
        let x = noise(48_000, 7, 0.5); // peaks about -6 dBFS, ceiling -1
        let (y, _, lat) = run(LimiterParams { true_peak: false, ..Default::default() }, &x, &x);
        for i in lat..x.len() {
            assert_eq!(y[i], x[i - lat], "sample {i}");
        }
    }

    #[test]
    fn sample_peaks_never_pass_the_ceiling() {
        let x = noise(96_000, 3, 1.0);
        let y = x.iter().map(|v| v * 4.0).collect::<Vec<_>>(); // +12 dB hot
        for ceiling in [-0.1, -1.0, -6.0] {
            let (a, b, _) = run(LimiterParams { ceiling_db: ceiling, true_peak: false, ..Default::default() }, &y, &y);
            assert!(sp_dbfs(&a) <= ceiling + 1e-6 && sp_dbfs(&b) <= ceiling + 1e-6, "ceiling {ceiling}: {}", sp_dbfs(&a));
        }
    }

    #[test]
    fn true_peak_mode_holds_inter_sample_peaks_close_to_the_ceiling() {
        // a sine at fs/4 with a 45 degree phase: its samples sit 3 dB below its true peak
        let n = 96_000;
        let x: Vec<f32> = (0..n).map(|i| (1.8 * (std::f64::consts::FRAC_PI_2 * i as f64 + std::f64::consts::FRAC_PI_4).sin()) as f32).collect();
        let (on, _, _) = run(LimiterParams { ceiling_db: -1.0, true_peak: true, ..Default::default() }, &x, &x);
        let (off, _, _) = run(LimiterParams { ceiling_db: -1.0, true_peak: false, ..Default::default() }, &x, &x);
        let settle = 4800;
        let (tp_on, tp_off) = (tp_dbfs(&on[settle..]), tp_dbfs(&off[settle..]));
        assert!(tp_on <= -1.0 + 0.01, "true peak with TP on: {tp_on:.3} dBTP");
        assert!(tp_off > -1.0 + 2.0, "sample-peak mode should let the inter-sample peak through: {tp_off:.2} dBTP");
    }

    #[test]
    fn the_gain_is_down_before_a_transient_arrives_along_a_smooth_ramp() {
        // a steady level, then a short full-scale burst: the gain must already be at the ceiling's
        // need when the burst arrives (lookahead, not the last guard), and get there without a step
        let mut x = vec![0.25f32; 4800];
        x.extend(std::iter::repeat(1.0f32).take(64));
        x.extend(std::iter::repeat(0.25f32).take(4800));
        let (y, _, lat) = run(LimiterParams { ceiling_db: -6.0, true_peak: false, release_ms: 50.0, ..Default::default() }, &x, &x);
        let ceiling = 10f64.powf(-6.0 / 20.0) as f32;
        let first = y[4800 + lat];
        assert!((first - ceiling).abs() < 1e-4, "first sample of the burst {first}, ceiling {ceiling}");
        // the ramp on the steady part before it: largest change between two samples
        let max_step = y[lat + 100..4800 + lat].windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max);
        assert!(max_step < 0.005, "step on the steady part before the burst {max_step}");
        // and the level is untouched well before the lookahead window
        assert_eq!(y[4000 + lat], 0.25);
    }

    #[test]
    fn the_shortest_lookahead_still_holds_true_peaks_without_the_last_guard() {
        // 0.5 ms at 44.1 kHz is 22 samples, shorter than the interpolator's delay: the detector must
        // still line up with the audio, so the guard (a clip) is not what keeps the ceiling
        let n = 88_200;
        let x: Vec<f32> = (0..n).map(|i| (1.8 * (std::f64::consts::FRAC_PI_2 * i as f64 + std::f64::consts::FRAC_PI_4).sin()) as f32).collect();
        let mut lim = Limiter::default();
        lim.prepare(44_100.0);
        lim.set_params(LimiterParams { ceiling_db: -1.0, true_peak: true, lookahead_ms: 0.5, ..Default::default() });
        lim.reset();
        let (mut a, mut b) = (x.clone(), x.clone());
        for (ca, cb) in a.chunks_mut(512).zip(b.chunks_mut(512)) {
            lim.process(ca, cb);
        }
        let tp = tp_dbfs(&a[4410..]);
        assert!(tp <= -1.0 + 0.01, "true peak {tp:.3} dBTP");
        // the lookahead did the work, not the last guard
        assert_eq!(lim.guard_hits, 0, "samples held by the last guard");
    }

    #[test]
    fn a_new_lookahead_does_not_let_peaks_through() {
        let hot: Vec<f32> = noise(96_000, 13, 1.0).iter().map(|v| v * 4.0).collect();
        let mut lim = Limiter::default();
        lim.prepare(48_000.0);
        lim.set_params(LimiterParams { ceiling_db: -6.0, true_peak: false, lookahead_ms: 1.0, ..Default::default() });
        lim.reset();
        let (mut a, mut b) = (hot.clone(), hot.clone());
        for (k, (ca, cb)) in a.chunks_mut(512).zip(b.chunks_mut(512)).enumerate() {
            if k == 40 {
                lim.set_params(LimiterParams { ceiling_db: -6.0, true_peak: false, lookahead_ms: 4.0, ..Default::default() });
            }
            lim.process(ca, cb);
        }
        assert!(sp_dbfs(&a) <= -6.0 + 1e-6);
        assert_eq!(lim.guard_hits, 0, "samples needed the last guard around the change");
    }

    #[test]
    fn unlinked_channels_limit_on_their_own() {
        let hot = noise(48_000, 5, 1.0).iter().map(|v| v * 4.0).collect::<Vec<_>>();
        let quiet = noise(48_000, 9, 0.25);
        let (_, b, lat) = run(LimiterParams { link: 0.0, true_peak: false, ..Default::default() }, &hot, &quiet);
        for i in lat..quiet.len() {
            assert_eq!(b[i], quiet[i - lat], "quiet channel touched at {i}");
        }
        let (_, b2, _) = run(LimiterParams { link: 1.0, true_peak: false, ..Default::default() }, &hot, &quiet);
        assert!(b2.iter().zip(b.iter()).any(|(p, q)| p != q), "linked: the quiet channel follows the hot one");
    }

    #[test]
    fn latency_follows_the_lookahead_only() {
        let mut lim = Limiter::default();
        lim.prepare(48_000.0);
        // the 4x detector (24 samples) and the spread of a peak's gain (24 samples)
        let base = UP_DELAY;
        assert_eq!(base, 48);
        lim.set_params(LimiterParams { lookahead_ms: 1.0, true_peak: false, ..Default::default() });
        assert_eq!(lim.latency(), 48 + base);
        lim.set_params(LimiterParams { lookahead_ms: 1.0, true_peak: true, ..Default::default() });
        assert_eq!(lim.latency(), 48 + base);
        lim.set_params(LimiterParams { lookahead_ms: 5.0, ..Default::default() });
        assert_eq!(lim.latency(), 240 + base);
    }

    #[test]
    fn nan_and_infinite_input_cannot_stick() {
        let mut x = noise(4800, 11, 0.5);
        x[100] = f32::NAN;
        x[200] = f32::INFINITY;
        let (y, _, _) = run(LimiterParams::default(), &x, &x);
        assert!(y.iter().all(|v| v.is_finite()));
        assert!(y[3000..].iter().any(|v| *v != 0.0));
    }
}
