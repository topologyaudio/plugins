//! The two halves of Topology Align: measuring how far one signal is offset in time (and in
//! polarity) from a reference (here), and shifting a signal by a fraction of a sample without a
//! click (the shared shifter in `ij_dsp::align`).

use rustfft::{num_complex::Complex, FftPlanner};

/// The measured relation between this track and the reference.
#[derive(Clone, Debug)]
pub struct Measure {
    /// How late this track is against the reference, in samples (negative: early). Sub-sample.
    pub lag: f64,
    /// The best match has this track upside down against the reference.
    pub inverted: bool,
    /// |normalised correlation| at the best lag, 0 .. 1.
    pub confidence: f32,
    /// The normalised cross-correlation, (lag in ms, -1 .. 1), thinned for drawing.
    pub curve: Vec<[f32; 2]>,
}

/// Cross-correlates `own` against `reference` (equal lengths, the same moments in time) over lags
/// up to `max_lag` samples either way. `None` when either is silent.
pub fn measure(reference: &[f32], own: &[f32], sr: f32, max_lag: usize) -> Option<Measure> {
    let n = reference.len().min(own.len());
    if n < 64 {
        return None;
    }
    let (er, eo): (f64, f64) = (reference[..n].iter().map(|v| (*v as f64).powi(2)).sum(), own[..n].iter().map(|v| (*v as f64).powi(2)).sum());
    if er < 1e-10 * n as f64 || eo < 1e-10 * n as f64 {
        return None;
    }
    let size = (2 * n).next_power_of_two();
    let mut planner = FftPlanner::<f64>::new();
    let fwd = planner.plan_fft_forward(size);
    let inv = planner.plan_fft_inverse(size);
    let mut a: Vec<Complex<f64>> = (0..size).map(|i| Complex::new(if i < n { reference[i] as f64 } else { 0.0 }, 0.0)).collect();
    let mut b: Vec<Complex<f64>> = (0..size).map(|i| Complex::new(if i < n { own[i] as f64 } else { 0.0 }, 0.0)).collect();
    fwd.process(&mut a);
    fwd.process(&mut b);
    for (x, y) in a.iter_mut().zip(b.iter()) {
        *x = x.conj() * y;
    }
    inv.process(&mut a);
    // r[k] = sum_n ref[n] * own[n + k], normalised; negative k wrap to the end
    let norm = 1.0 / (size as f64 * (er * eo).sqrt());
    let max_lag = max_lag.min(n - 1);
    let r = |k: i64| -> f64 { a[if k >= 0 { k as usize } else { (size as i64 + k) as usize }].re * norm };
    let (mut best, mut best_v) = (0i64, 0.0f64);
    for k in -(max_lag as i64)..=(max_lag as i64) {
        let v = r(k);
        if v.abs() > best_v.abs() {
            best = k;
            best_v = v;
        }
    }
    // a parabola through the peak and its neighbours for the fraction of a sample
    let mut lag = best as f64;
    if best.unsigned_abs() < max_lag as u64 {
        let (y0, y1, y2) = (r(best - 1).abs(), best_v.abs(), r(best + 1).abs());
        let den = y0 - 2.0 * y1 + y2;
        if den.abs() > 1e-12 {
            lag += (0.5 * (y0 - y2) / den).clamp(-0.5, 0.5);
        }
    }
    let points = 400usize;
    let step = ((2 * max_lag + 1) as f64 / points as f64).max(1.0);
    let mut curve = Vec::with_capacity(points + 2);
    let mut k = -(max_lag as f64);
    while k <= max_lag as f64 {
        // the strongest value in each drawing step, so a narrow peak is not thinned away
        let (k0, k1) = (k as i64, ((k + step) as i64).min(max_lag as i64));
        let v = (k0..=k1).map(r).fold(0.0f64, |m, v| if v.abs() > m.abs() { v } else { m });
        curve.push([(k0 as f64 / sr as f64 * 1000.0) as f32, v as f32]);
        k += step;
    }
    Some(Measure { lag, inverted: best_v < 0.0, confidence: best_v.abs().min(1.0) as f32, curve })
}

/// The shifter is shared with Cohort (`ij_dsp::align`): fractional delays of seven samples or more
/// are read through a 16-point windowed sinc, so a half-sample shift keeps the top end.
pub use ij_dsp::align::{Quality, Shifter};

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
    fn delayed(x: &[f32], d: usize) -> Vec<f32> {
        (0..x.len()).map(|i| if i >= d { x[i - d] } else { 0.0 }).collect()
    }

    #[test]
    fn finds_a_whole_sample_lag_and_its_sign() {
        let x = noise(32_768, 3);
        let late = delayed(&x, 37);
        let m = measure(&x, &late, 48_000.0, 480).unwrap();
        assert!((m.lag - 37.0).abs() < 0.05, "lag {}", m.lag);
        assert!(!m.inverted && m.confidence > 0.95);
        // this track early: the reference is the delayed one
        let m = measure(&late, &x, 48_000.0, 480).unwrap();
        assert!((m.lag + 37.0).abs() < 0.05, "lag {}", m.lag);
        let inv: Vec<f32> = late.iter().map(|v| -v * 0.5).collect();
        let m = measure(&x, &inv, 48_000.0, 480).unwrap();
        assert!(m.inverted && (m.lag - 37.0).abs() < 0.05);
    }

    #[test]
    fn finds_a_lag_in_low_band_material() {
        // a kick-like band: noise through a heavy one-pole low-pass, then 120 samples late
        let mut lp = 0.0f32;
        let x: Vec<f32> = noise(32_768, 9).iter().map(|v| { lp += 0.02 * (v - lp); lp }).collect();
        let m = measure(&x, &delayed(&x, 120), 48_000.0, 480).unwrap();
        assert!((m.lag - 120.0).abs() < 0.5, "lag {}", m.lag);
    }

    #[test]
    fn unrelated_signals_have_low_confidence_and_silence_none() {
        let m = measure(&noise(32_768, 1), &noise(32_768, 2), 48_000.0, 480).unwrap();
        assert!(m.confidence < 0.1, "confidence {}", m.confidence);
        assert!(measure(&vec![0.0; 4096], &noise(4096, 1), 48_000.0, 480).is_none());
    }
}
