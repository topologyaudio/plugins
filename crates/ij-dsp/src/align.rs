//! Time alignment: a delay line that moves by fractions of a sample and changes delay without a
//! click. Shared by Topology Align and Cohort's Alignment module.
//!
//! A whole-sample delay is the input, delayed, bit for bit. A fractional delay of seven samples or
//! more is read through a 16-point windowed sinc, flat to within 0.1 dB up to 16 kHz at 48 kHz; a
//! shorter one (there are not enough newer samples yet) through a 4-point Lagrange, which loses up
//! to 3 dB at 16 kHz at half a sample; under one sample it is linear. A new delay crossfades in
//! over 20 ms instead of gliding, so nothing is pitch-bent on the way.

/// Points of the long kernel, and how many samples of delay it needs before it can be used.
const SINC: usize = 16;
const SINC_MIN: usize = SINC / 2 - 1;
/// Kaiser window shape of the long kernel.
const BETA: f64 = 5.0;

/// How fractional delays are read.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Quality {
    /// 4-point Lagrange at every delay (what Cohort 1.7 and the first Topology Align did).
    Lagrange,
    /// 16-point windowed sinc from seven samples of delay up, 4-point Lagrange below.
    Sinc,
}

#[derive(Clone, Copy)]
enum Read {
    Exact,
    Linear,
    Lagrange,
    Sinc,
}

/// The read position and weights for one delay, worked out once when the delay is set.
#[derive(Clone, Copy)]
struct Kernel {
    whole: usize,
    read: Read,
    c: [f32; SINC],
}

fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term, mut k) = (1.0, 1.0, 1.0);
    while term > 1e-12 * sum {
        term *= (x / (2.0 * k)).powi(2);
        sum += term;
        k += 1.0;
    }
    sum
}

impl Kernel {
    fn new(d: f64, quality: Quality) -> Self {
        let whole = d.floor();
        let f = (d - whole) as f32;
        let whole = whole as usize;
        let mut c = [0.0f32; SINC];
        if f == 0.0 {
            return Self { whole, read: Read::Exact, c };
        }
        if whole < 1 {
            // under one sample of delay the newer neighbour does not exist yet
            c[1] = f;
            return Self { whole, read: Read::Linear, c };
        }
        if quality == Quality::Lagrange || whole < SINC_MIN {
            // through the samples at delays whole - 1 .. whole + 2
            c[0] = -f * (f - 1.0) * (f - 2.0) / 6.0;
            c[1] = (f + 1.0) * (f - 1.0) * (f - 2.0) / 2.0;
            c[2] = -(f + 1.0) * f * (f - 2.0) / 2.0;
            c[3] = (f + 1.0) * f * (f - 1.0) / 6.0;
            return Self { whole, read: Read::Lagrange, c };
        }
        // tap k reads the sample at delay whole - SINC_MIN + k, which sits t = k - SINC_MIN - f
        // samples from the point being read
        let half = (SINC / 2) as f64;
        let i0b = bessel_i0(BETA);
        let mut w = [0.0f64; SINC];
        let mut sum = 0.0;
        for (k, v) in w.iter_mut().enumerate() {
            let t = k as f64 - SINC_MIN as f64 - f as f64;
            let x = std::f64::consts::PI * t;
            let sinc = if x.abs() < 1e-9 { 1.0 } else { x.sin() / x };
            let u = (t / half).clamp(-1.0, 1.0);
            *v = sinc * bessel_i0(BETA * (1.0 - u * u).sqrt()) / i0b;
            sum += *v;
        }
        for (o, v) in c.iter_mut().zip(w.iter()) {
            *o = (*v / sum) as f32; // exactly unity at DC
        }
        Self { whole, read: Read::Sinc, c }
    }

    #[inline]
    fn tap(&self, ring: &[f32], pos: usize) -> f32 {
        let mask = ring.len() - 1;
        let i = pos.wrapping_sub(self.whole);
        let at = |k: usize| ring[i.wrapping_sub(k) & mask];
        match self.read {
            Read::Exact => at(0),
            Read::Linear => at(0) + (at(1) - at(0)) * self.c[1],
            Read::Lagrange => self.c[0] * ring[i.wrapping_add(1) & mask] + self.c[1] * at(0) + self.c[2] * at(1) + self.c[3] * at(2),
            Read::Sinc => {
                let first = i.wrapping_add(SINC_MIN);
                let mut y = 0.0f32;
                for (k, c) in self.c.iter().enumerate() {
                    y += c * ring[first.wrapping_sub(k) & mask];
                }
                y
            }
        }
    }
}

/// A stereo delay line that moves by fractions of a sample and crossfades to a new delay over
/// 20 ms instead of jumping.
pub struct Shifter {
    ring: [Vec<f32>; 2],
    pos: usize,
    delay: f64,
    from: f64,
    now_k: Kernel,
    from_k: Kernel,
    quality: Quality,
    fade: usize,
    fade_len: usize,
    /// a delay asked for while a fade was running: it starts when that fade ends
    pending: Option<f64>,
}

impl Shifter {
    /// Allocates: call outside the audio thread.
    pub fn new(max_delay: usize, sr: f32) -> Self {
        let cap = (max_delay + SINC).next_power_of_two();
        let k = Kernel::new(0.0, Quality::Sinc);
        Self { ring: [vec![0.0; cap], vec![0.0; cap]], pos: 0, delay: 0.0, from: 0.0, now_k: k, from_k: k, quality: Quality::Sinc, fade: 0, fade_len: ((sr * 0.02) as usize).max(16), pending: None }
    }
    pub fn max_delay(&self) -> usize {
        self.ring[0].len() - SINC
    }
    /// Takes effect at the next delay change.
    pub fn set_quality(&mut self, q: Quality) {
        if q != self.quality {
            self.quality = q;
            self.now_k = Kernel::new(self.delay, q);
        }
    }
    /// The delay being moved to (or held), in samples.
    pub fn delay(&self) -> f64 {
        self.pending.unwrap_or(self.delay)
    }
    /// The delay is where it was asked to be: no crossfade running or waiting.
    pub fn settled(&self) -> bool {
        self.fade == 0 && self.pending.is_none()
    }
    pub fn reset(&mut self) {
        self.ring.iter_mut().for_each(|r| r.iter_mut().for_each(|x| *x = 0.0));
        self.pos = 0;
        self.fade = 0;
        if let Some(d) = self.pending.take() {
            self.delay = d;
            self.now_k = Kernel::new(d, self.quality);
        }
        self.from = self.delay;
        self.from_k = self.now_k;
    }
    /// Move to a new delay (samples); the change happens over the next 20 ms.
    pub fn set_delay(&mut self, d: f64) {
        let d = d.clamp(0.0, self.max_delay() as f64);
        if self.fade > 0 {
            // A blend of two delays is not any single delay, so a fade cannot start from the
            // middle of another without a step: the new delay waits for this fade to end.
            self.pending = if (d - self.delay).abs() < 1e-9 { None } else { Some(d) };
            return;
        }
        if (d - self.delay).abs() < 1e-9 {
            return;
        }
        self.from = self.delay;
        self.from_k = self.now_k;
        self.delay = d;
        self.now_k = Kernel::new(d, self.quality);
        self.fade = self.fade_len;
    }
    /// Jump to a delay with no fade (when the plugin starts).
    pub fn snap(&mut self, d: f64) {
        self.delay = d.clamp(0.0, self.max_delay() as f64);
        self.now_k = Kernel::new(self.delay, self.quality);
        self.from = self.delay;
        self.from_k = self.now_k;
        self.fade = 0;
        self.pending = None;
    }
    pub fn process(&mut self, l: &mut [f32], r: &mut [f32], invert: bool) {
        let sign = if invert { -1.0 } else { 1.0 };
        let mask = self.ring[0].len() - 1;
        for i in 0..l.len().min(r.len()) {
            self.pos = (self.pos + 1) & mask;
            self.ring[0][self.pos] = l[i];
            self.ring[1][self.pos] = r[i];
            for (c, x) in [&mut l[i], &mut r[i]].into_iter().enumerate() {
                let now = self.now_k.tap(&self.ring[c], self.pos);
                let y = if self.fade > 0 {
                    let t = self.fade as f32 / self.fade_len as f32;
                    let old = self.from_k.tap(&self.ring[c], self.pos);
                    old * t + now * (1.0 - t)
                } else {
                    now
                };
                *x = y * sign;
            }
            if self.fade > 0 {
                self.fade -= 1;
                if self.fade == 0 {
                    if let Some(d) = self.pending.take() {
                        self.set_delay(d);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(n: usize, seed: u32) -> Vec<f32> {
        let mut s = seed;
        (0..n)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                s as f32 / u32::MAX as f32 * 2.0 - 1.0
            })
            .collect()
    }

    #[test]
    fn a_whole_sample_shift_is_bit_exact_and_a_shift_lines_signals_up() {
        let x = noise(8192, 5);
        let mut s = Shifter::new(960, 48_000.0);
        s.snap(0.0);
        let (mut a, mut b) = (x.clone(), x.clone());
        s.process(&mut a, &mut b, false);
        assert_eq!(a, x);
        let mut s = Shifter::new(960, 48_000.0);
        s.snap(25.0);
        let (mut a, mut b) = (x.clone(), x.clone());
        s.process(&mut a, &mut b, true);
        for i in 25..x.len() {
            assert_eq!(a[i], -x[i - 25]);
        }
        // half a sample: a smooth signal comes out between its neighbours
        let sine: Vec<f32> = (0..4096).map(|i| (i as f32 * 0.01).sin()).collect();
        for d in [3.5, 10.5] {
            let mut s = Shifter::new(960, 48_000.0);
            s.snap(d);
            let (mut a, mut b) = (sine.clone(), sine.clone());
            s.process(&mut a, &mut b, false);
            for i in 100..4000 {
                let want = ((i as f32 - d as f32) * 0.01).sin();
                assert!((a[i] - want).abs() < 1e-4, "{d} {i}: {} vs {want}", a[i]);
            }
        }
    }

    /// Level of a tone after a shift, relative to the tone going in, dB.
    fn tone_level(hz: f64, d: f64, q: Quality) -> f64 {
        let x: Vec<f32> = (0..9600).map(|i| (std::f64::consts::TAU * hz * i as f64 / 48_000.0).sin() as f32).collect();
        let mut s = Shifter::new(960, 48_000.0);
        s.set_quality(q);
        s.snap(d);
        let (mut a, mut b) = (x.clone(), x.clone());
        s.process(&mut a, &mut b, false);
        let e = |v: &[f32]| v[4800..].iter().map(|s| (*s as f64).powi(2)).sum::<f64>();
        10.0 * (e(&a) / e(&x)).log10()
    }

    #[test]
    fn a_fractional_shift_keeps_the_top_end() {
        for f in [0.25, 0.5, 0.75] {
            for (hz, most) in [(1_000.0, 0.01), (10_000.0, 0.05), (16_000.0, 0.1)] {
                let lost = tone_level(hz, 40.0 + f, Quality::Sinc);
                assert!(lost.abs() < most, "{hz} Hz at +{f}: {lost:.3} dB");
            }
        }
        // the short kernel, for comparison: over 3 dB down at 16 kHz and half a sample
        assert!(tone_level(16_000.0, 40.5, Quality::Lagrange) < -3.0);
        // below seven samples of delay the long kernel has no room: the short one is used
        assert!((tone_level(16_000.0, 3.5, Quality::Sinc) - tone_level(16_000.0, 3.5, Quality::Lagrange)).abs() < 1e-9);
    }

    #[test]
    fn the_long_kernel_puts_a_tone_where_it_belongs() {
        // 10 kHz, 40.5 samples late: compare with the same tone computed at that delay
        let (hz, d) = (10_000.0f64, 40.5f64);
        let x: Vec<f32> = (0..4800).map(|i| (std::f64::consts::TAU * hz * i as f64 / 48_000.0).sin() as f32).collect();
        let mut s = Shifter::new(960, 48_000.0);
        s.snap(d);
        let (mut a, mut b) = (x.clone(), x.clone());
        s.process(&mut a, &mut b, false);
        for i in 200..4800 {
            let want = (std::f64::consts::TAU * hz * (i as f64 - d) / 48_000.0).sin() as f32;
            assert!((a[i] - want).abs() < 0.01, "{i}: {} vs {want}", a[i]);
        }
    }

    #[test]
    fn under_one_sample_of_delay_reads_no_old_audio() {
        // a burst, then silence for longer than the ring: a 0.3-sample shift of the silence must be silent
        let mut s = Shifter::new(64, 48_000.0);
        s.snap(0.3);
        let mut x: Vec<f32> = vec![1.0; 50];
        x.extend(vec![0.0; 400]);
        let (mut a, mut b) = (x.clone(), x.clone());
        s.process(&mut a, &mut b, false);
        assert!(a[60..].iter().all(|v| *v == 0.0), "old audio leaked into the shifted silence");
    }

    #[test]
    fn a_change_during_a_fade_does_not_step() {
        let sine: Vec<f32> = (0..9600).map(|i| (i as f32 * 0.05).sin() * 0.5).collect();
        let mut s = Shifter::new(960, 48_000.0);
        s.snap(0.0);
        let (mut a, mut b) = (sine.clone(), sine.clone());
        s.process(&mut a[..4800], &mut b[..4800], false);
        s.set_delay(400.0);
        s.process(&mut a[4800..5100], &mut b[4800..5100], false);
        s.set_delay(100.0); // halfway through the first fade
        assert!(!s.settled() && s.delay() == 100.0);
        s.process(&mut a[5100..], &mut b[5100..], false);
        assert!(s.settled());
        let step = a.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max);
        assert!(step < 0.06, "largest step {step}");
    }

    #[test]
    fn a_new_delay_fades_in_without_a_jump() {
        let sine: Vec<f32> = (0..9600).map(|i| (i as f32 * 0.05).sin() * 0.5).collect();
        let mut s = Shifter::new(960, 48_000.0);
        s.snap(0.0);
        let (mut a, mut b) = (sine.clone(), sine.clone());
        s.process(&mut a[..4800], &mut b[..4800], false);
        s.set_delay(300.5);
        s.process(&mut a[4800..], &mut b[4800..], false);
        let step = a.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max);
        assert!(step < 0.06, "largest step {step}");
    }
}
