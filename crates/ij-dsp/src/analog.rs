//! Component-level nonlinear stages, meant to run oversampled (port of ij_analog.h).
//!   Triode:   12AX7-family common-cathode stage (Koren equation, load line, grid conduction), tabulated.
//!   PushPull: two triodes driven in antiphase into a transformer.
//!   JfetCell: FET voltage-controlled resistor in a shunt divider (FET limiter), solved per sample.

use crate::common::{max, K_PI};

#[derive(Clone, Debug)]
pub struct Triode {
    // Koren 12AX7: mu 100, ex 1.4, kg1 1060, kp 600, kvb 300
    pub mu: f64,
    pub ex: f64,
    pub kg1: f64,
    pub kp: f64,
    pub kvb: f64,
    pub bplus: f64,
    pub rp: f64,
    pub rk: f64,
    /// volts at the grid for a full-scale (1.0) signal
    pub drive: f64,
    /// grid-conduction softness (V)
    pub grid_r: f64,
    pub tab: [f64; Triode::K_N],
    pub vmin: f64,
    pub vmax: f64,
    pub slope0: f64,
    pub vbias: f64,
    pub out0: f64,
    pub dcx: f64,
    pub dcy: f64,
    pub dc_a: f64,
}

impl Default for Triode {
    fn default() -> Self {
        Self {
            mu: 100.0,
            ex: 1.4,
            kg1: 1060.0,
            kp: 600.0,
            kvb: 300.0,
            bplus: 250.0,
            rp: 100e3,
            rk: 1500.0,
            drive: 1.0,
            grid_r: 0.3,
            tab: [0.0; Triode::K_N],
            vmin: -6.0,
            vmax: 2.0,
            slope0: 1.0,
            vbias: 0.0,
            out0: 0.0,
            dcx: 0.0,
            dcy: 0.0,
            dc_a: 0.9999,
        }
    }
}

impl Triode {
    pub const K_N: usize = 1024;

    pub fn plate_current(&self, vg: f64, vp: f64) -> f64 {
        let e1 = vp / self.kp * (self.kp * (1.0 / self.mu + vg / (self.kvb + vp * vp).sqrt())).exp().ln_1p();
        if e1 > 0.0 { e1.powf(self.ex) / self.kg1 } else { 0.0 }
    }
    /// plate voltage on the load line for grid voltage vg
    pub fn plate_voltage(&self, vg: f64) -> f64 {
        let mut lo = 0.0;
        let mut hi = self.bplus;
        for _ in 0..50 {
            let mid = 0.5 * (lo + hi);
            let f = mid - (self.bplus - self.plate_current(vg, mid) * self.rp);
            if f > 0.0 { hi = mid } else { lo = mid }
        }
        0.5 * (lo + hi)
    }
    pub fn configure(&mut self, sr: f64) {
        let mut vk = 1.0;
        for _ in 0..60 {
            let vp = self.plate_voltage(-vk);
            vk = 0.5 * vk + 0.5 * self.plate_current(-vk, vp) * self.rk;
        }
        self.vbias = -vk;
        let kn = Self::K_N;
        for i in 0..kn {
            let vg = self.vmin + (self.vmax - self.vmin) * i as f64 / (kn as f64 - 1.0);
            let g = if vg > 0.0 { self.grid_r * (vg / self.grid_r).tanh() } else { vg };
            self.tab[i] = self.plate_voltage(g);
        }
        self.out0 = self.lookup_v(self.vbias);
        let d = 1e-3;
        self.slope0 = (self.lookup_v(self.vbias + d) - self.lookup_v(self.vbias - d)) / (2.0 * d);
        if !(self.slope0.abs() > 1e-9) {
            self.slope0 = -1.0;
        }
        self.dc_a = (-2.0 * K_PI * 5.0 / sr).exp();
        self.dcx = 0.0;
        self.dcy = 0.0;
    }
    #[inline]
    pub fn lookup_v(&self, vg: f64) -> f64 {
        let kn = Self::K_N;
        let t = &self.tab;
        let x = (vg - self.vmin) / (self.vmax - self.vmin) * (kn - 1) as f64;
        // written so that NaN takes this branch too (it fails every comparison)
        if !(x > 0.0) {
            return t[0];
        }
        if x <= 1.0 {
            return t[0] + x * (t[1] - t[0]);
        }
        if x >= (kn - 2) as f64 {
            return t[kn - 1];
        }
        let k = x as i32 as usize;
        let tt = x - k as f64;
        let (p0, p1, p2, p3) = (t[k - 1], t[k], t[k + 1], t[k + 2]);
        p1 + 0.5 * tt * (p2 - p0 + tt * (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3 + tt * (3.0 * (p1 - p2) + p3 - p0)))
    }
    pub fn reset(&mut self) {
        self.dcx = 0.0;
        self.dcy = 0.0;
    }
    /// unity small-signal gain, non-inverting, AC coupled
    #[inline]
    pub fn process(&mut self, x: f64) -> f64 {
        let vg = self.vbias + x * self.drive;
        let y = (self.lookup_v(vg) - self.out0) / (self.slope0 * self.drive);
        let o = y - self.dcx + self.dc_a * self.dcy;
        self.dcx = y;
        self.dcy = o;
        o
    }
}

#[derive(Clone, Debug)]
pub struct PushPull {
    pub a: Triode,
    pub b: Triode,
    /// fraction of drive mismatch (even harmonics)
    pub imbalance: f64,
}

impl Default for PushPull {
    fn default() -> Self {
        Self { a: Triode::default(), b: Triode::default(), imbalance: 0.02 }
    }
}

impl PushPull {
    pub fn configure(&mut self, sr: f64) {
        self.a.configure(sr);
        self.b.clone_from(&self.a);
        self.b.drive = self.a.drive * (1.0 - self.imbalance);
        self.b.configure(sr);
    }
    pub fn reset(&mut self) {
        self.a.reset();
        self.b.reset();
    }
    #[inline]
    pub fn process(&mut self, x: f64) -> f64 {
        0.5 * (self.a.process(x) - self.b.process(-x))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct JfetCell {
    /// normalised Vds^2 coefficient (0 = ideal VCA)
    pub k: f64,
    /// extra coefficient per dB of gain reduction
    pub k_gr: f64,
}

impl JfetCell {
    /// y for input v at small-signal gain g (0 < g <= 1), with gr = -20log10(g)
    #[inline]
    pub fn process(&self, v: f64, g: f64, gr: f64) -> f64 {
        let kk = self.k + self.k_gr * gr;
        if kk.abs() < 1e-9 || g >= 0.999999 {
            return v * g;
        }
        let g1 = 1.0 / g;
        let mut disc = g1 * g1 - 4.0 * kk * v;
        if disc < 0.0 {
            disc = 0.0;
        }
        2.0 * v / (g1 + disc.sqrt())
    }
}

#[allow(dead_code)]
fn _unused() -> f64 {
    max(0.0, 0.0)
}
