//! Turning a key into a control value, the same way in every plugin: an optional band limit and
//! an attack/release follower. Everything here is safe on the audio thread.

/// Peak follower with separate attack and release times.
#[derive(Debug, Clone)]
pub struct Envelope {
    sample_rate: f32,
    attack: f32,
    release: f32,
    value: f32,
}
impl Envelope {
    pub fn new(sample_rate: f32) -> Self {
        let mut e = Self { sample_rate: sample_rate.max(1.0), attack: 0.0, release: 0.0, value: 0.0 };
        e.set_times(5.0, 120.0);
        e
    }
    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        let (a, r) = (self.attack_ms(), self.release_ms());
        self.sample_rate = sample_rate.max(1.0);
        self.set_times(a, r);
    }
    /// Time to cover about 63% of a step, in milliseconds (0 = instant).
    pub fn set_times(&mut self, attack_ms: f32, release_ms: f32) {
        self.attack = coefficient(attack_ms, self.sample_rate);
        self.release = coefficient(release_ms, self.sample_rate);
    }
    fn attack_ms(&self) -> f32 {
        milliseconds(self.attack, self.sample_rate)
    }
    fn release_ms(&self) -> f32 {
        milliseconds(self.release, self.sample_rate)
    }
    pub fn reset(&mut self) {
        self.value = 0.0;
    }
    pub fn value(&self) -> f32 {
        self.value
    }
    /// One sample. A NaN or infinity in the key counts as silence.
    #[inline]
    pub fn next(&mut self, key: f32) -> f32 {
        let level = if key.is_finite() { key.abs() } else { 0.0 };
        let coefficient = if level > self.value { self.attack } else { self.release };
        self.value = level + coefficient * (self.value - level);
        if self.value < 1e-9 {
            self.value = 0.0; // no denormals on the way down
        }
        self.value
    }
    /// A block, one envelope value per sample.
    pub fn process(&mut self, key: &[f32], out: &mut [f32]) {
        for (k, o) in key.iter().zip(out.iter_mut()) {
            *o = self.next(*k);
        }
    }
    /// A block, for a control that moves once per block: the value after the last sample.
    pub fn block(&mut self, key: &[f32]) -> f32 {
        for k in key {
            self.next(*k);
        }
        self.value
    }
}

fn coefficient(ms: f32, sample_rate: f32) -> f32 {
    if ms <= 0.0 {
        0.0
    } else {
        (-1.0 / (ms * 0.001 * sample_rate)).exp()
    }
}
fn milliseconds(coefficient: f32, sample_rate: f32) -> f32 {
    if coefficient <= 0.0 {
        0.0
    } else {
        -1000.0 / (coefficient.ln() * sample_rate)
    }
}

/// Limits a key to a frequency band before it is followed: a 12 dB/octave high-pass and a
/// 12 dB/octave low-pass (Butterworth).
#[derive(Debug, Clone)]
pub struct Band {
    high_pass: Option<Biquad>,
    low_pass: Option<Biquad>,
}
impl Band {
    /// `low_hz` and `high_hz` are the band edges; `None` leaves that side open.
    pub fn new(sample_rate: f32, low_hz: Option<f32>, high_hz: Option<f32>) -> Self {
        Self {
            high_pass: low_hz.map(|f| Biquad::design(sample_rate, f, true)),
            low_pass: high_hz.map(|f| Biquad::design(sample_rate, f, false)),
        }
    }
    pub fn reset(&mut self) {
        for filter in [&mut self.high_pass, &mut self.low_pass].into_iter().flatten() {
            filter.z1 = 0.0;
            filter.z2 = 0.0;
        }
    }
    /// Filters the key in place.
    pub fn process(&mut self, key: &mut [f32]) {
        for filter in [&mut self.high_pass, &mut self.low_pass].into_iter().flatten() {
            for sample in key.iter_mut() {
                *sample = filter.next(*sample);
            }
        }
    }
}

#[derive(Debug, Clone)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
}
impl Biquad {
    fn design(sample_rate: f32, hz: f32, high_pass: bool) -> Self {
        let sample_rate = sample_rate.max(1.0) as f64;
        let hz = (hz as f64).clamp(1.0, sample_rate * 0.49);
        let w = 2.0 * std::f64::consts::PI * hz / sample_rate;
        let (sin, cos) = w.sin_cos();
        let alpha = sin / std::f64::consts::SQRT_2; // Q = 1/sqrt(2)
        let a0 = 1.0 + alpha;
        let (b0, b1, b2) = if high_pass {
            ((1.0 + cos) / 2.0, -(1.0 + cos), (1.0 + cos) / 2.0)
        } else {
            ((1.0 - cos) / 2.0, 1.0 - cos, (1.0 - cos) / 2.0)
        };
        Self { b0: b0 / a0, b1: b1 / a0, b2: b2 / a0, a1: -2.0 * cos / a0, a2: (1.0 - alpha) / a0, z1: 0.0, z2: 0.0 }
    }
    #[inline]
    fn next(&mut self, x: f32) -> f32 {
        let x = if x.is_finite() { x as f64 } else { 0.0 };
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        if self.z1.abs() < 1e-30 {
            self.z1 = 0.0;
        }
        if self.z2.abs() < 1e-30 {
            self.z2 = 0.0;
        }
        y as f32
    }
}
