//! Generic analog-compressor core used by the FET-76 and 2500 models (port of ij_comp.h):
//! measured static law shifted by threshold, feed-forward or feedback topology (implicit zero-delay loop),
//! RC detector in the gain-reduction domain with optional second store, RMS pre-detector, sidechain filter,
//! colour stages and a flux-domain transformer term. No allocation in process().

use crate::analog::{JfetCell, PushPull, Triode};
use crate::common::{clamp, db_to_lin, lin_to_db, max, min, tau_coef, Biquad, OnePole, Oversampler4x, K_PI};

/// Catmull-Rom lookup in a deviation table (transfer(u) - u) over [-U, U].
#[inline]
pub fn clip_tab_lookup(t: &[f32], n: usize, uu: f64, u: f64) -> f64 {
    let x = (u + uu) / (2.0 * uu) * (n - 1) as f64;
    if x <= 0.0 {
        return t[0] as f64 - uu;
    }
    if x >= (n - 1) as f64 {
        return t[n - 1] as f64 + uu;
    }
    let j = x as i32 as usize;
    let f = x - j as f64;
    let p0 = t[if j > 0 { j - 1 } else { 0 }] as f64;
    let p1 = t[j] as f64;
    let p2 = t[j + 1] as f64;
    let p3 = t[if j + 2 < n { j + 2 } else { n - 1 }] as f64;
    u + p1 + 0.5 * f * (p2 - p0 + f * (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3 + f * (3.0 * (p1 - p2) + p3 - p0)))
}

/// soft saturator: level L (linear peak), even-order bias e; identity for small x
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SoftSat {
    /// L <= 0 disables
    pub l: f64,
    pub e: f64,
}

impl SoftSat {
    pub fn new(l: f64, e: f64) -> Self {
        Self { l, e }
    }
    #[inline]
    pub fn apply(&self, x: f64) -> f64 {
        if self.l <= 0.0 {
            return x + self.e * x * x;
        }
        let u = x + self.e * x * x;
        self.l * (u / self.l).tanh()
    }
}

/// transformer flux distortion with level-independent harmonic ratio
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FluxHyst {
    pub fc: f64,
    pub k2: f64,
    pub k3: f64,
    pub ke: f64,
    pub k4: f64,
    pub env_tau: f64,
    pub a: f64,
    pub ae: f64,
    pub a_dc: f64,
    pub phi: f64,
    pub env: f64,
    pub ev_lp: f64,
}

impl Default for FluxHyst {
    fn default() -> Self {
        Self { fc: 20.0, k2: 0.0, k3: 0.0, ke: 0.0, k4: 0.0, env_tau: 0.05, a: 0.0, ae: 0.0, a_dc: 0.0, phi: 0.0, env: 1e-9, ev_lp: 0.0 }
    }
}

impl FluxHyst {
    pub fn prepare(&mut self, sr: f64) {
        self.a = 1.0 - (-2.0 * K_PI * self.fc / sr).exp();
        self.ae = tau_coef(self.env_tau, sr);
        self.a_dc = 1.0 - (-2.0 * K_PI * 8.0 / sr).exp();
    }
    pub fn reset(&mut self) {
        self.phi = 0.0;
        self.env = 1e-9;
        self.ev_lp = 0.0;
    }
    #[inline]
    pub fn process(&mut self, x: f64) -> f64 {
        if self.k2 == 0.0 && self.k3 == 0.0 && self.ke == 0.0 && self.k4 == 0.0 {
            return x;
        }
        self.phi += self.a * (x - self.phi);
        let phi = self.phi;
        let ap = phi.abs();
        self.env += (if ap > self.env { 0.2 } else { self.ae }) * (ap - self.env);
        let e = max(self.env, 1e-6);
        let mut y = x - self.k3 * phi * phi * phi / (e * e) + self.k2 * phi * ap / e;
        if self.ke != 0.0 || self.k4 != 0.0 {
            let q = phi * phi / e;
            let ev = self.ke * q + self.k4 * q * q / e;
            self.ev_lp += self.a_dc * (ev - self.ev_lp);
            y += ev - self.ev_lp;
        }
        y
    }
}

const K_DLY: usize = 49;
const K_INV_MAX: usize = 1024;
const K_INV_STEP: f64 = 0.25;

#[derive(Clone, Debug)]
pub struct CompCore {
    // ---- configuration (set by the device wrapper) ----
    pub table: Option<&'static [f64]>,
    pub table_len: usize,
    pub table_start: f64,
    pub table_step: f64,
    pub feedback: bool,
    pub invert_net: bool,
    pub rms: bool,
    pub det_pol: i32,
    pub rms_tau: f64,
    pub compress: bool,
    pub shift_db: f64,
    pub a_att: f64,
    pub a_rel: f64,
    pub two_cap: bool,
    pub a_t1: f64,
    pub a_t2: f64,
    pub cap_ratio: f64,
    pub slow_store: bool,
    pub slow_from_total: bool,
    pub slow_out: bool,
    pub slow_k: f64,
    pub a_slow_atk: f64,
    pub a_slow_rel: f64,
    pub clip_tab: Option<&'static [f32]>,
    pub clip_u: f64,
    pub clip_n: usize,
    pub pre_gain_db: f64,
    pub out_gain_db: f64,
    pub mix: f64,
    pub hp_hz: f64,
    pub hpf: [OnePole; 2],
    pub rip_k: f64,
    pub rip_lp: f64,
    pub a_rip: f64,
    pub cv_n: f64,
    pub cv_fc: f64,
    pub cv_lp: f64,
    pub a_cv: f64,
    pub cv_seed: u32,
    pub det_neg_w: f64,
    pub rip_amt: f64,
    pub rip_fc: f64,
    pub rip_v: f64,
    pub rip_hp: OnePole,
    pub rip_lp_f: OnePole,
    pub gr_max: f64,
    pub gr_knee: f64,
    pub pre_sat: SoftSat,
    pub post_sat: SoftSat,
    pub out_sat: SoftSat,
    pub hyst: [FluxHyst; 2],
    pub sc: [Biquad; 2],
    pub sc2: [Biquad; 2],
    pub gr_dist_even: f64,
    pub post_kind: i32,
    pub out_kind: i32,
    pub post_tri: Triode,
    pub out_tri: Triode,
    pub post_pp: PushPull,
    pub out_pp: PushPull,
    pub fet: JfetCell,
    pub use_fet: bool,
    pub oversample: bool,
    // ---- private state ----
    sr: f64,
    e1: f64,
    e2: f64,
    p2: f64,
    gain_at_zero: f64,
    pre_lin: f64,
    out_lin: f64,
    rms_a: f64,
    hyst_r: FluxHyst,
    ptri: [Triode; 2],
    otri: [Triode; 2],
    ppp: [PushPull; 2],
    opp: [PushPull; 2],
    os: [Oversampler4x; 2],
    os2: [Oversampler4x; 2],
    dly: [[f64; K_DLY]; 2],
    dpos: usize,
    inv: [f64; K_INV_MAX],
    inv_start: f64,
    inv_slope: f64,
    inv_len: usize,
}

impl Default for CompCore {
    fn default() -> Self {
        Self {
            table: None,
            table_len: 0,
            table_start: -70.0,
            table_step: 0.5,
            feedback: false,
            invert_net: false,
            rms: false,
            det_pol: 0,
            rms_tau: 0.005,
            compress: true,
            shift_db: 0.0,
            a_att: 1.0,
            a_rel: 1.0,
            two_cap: false,
            a_t1: 1.0,
            a_t2: 1.0,
            cap_ratio: 0.0,
            slow_store: false,
            slow_from_total: false,
            slow_out: false,
            slow_k: 0.0,
            a_slow_atk: 1.0,
            a_slow_rel: 1.0,
            clip_tab: None,
            clip_u: 1.0,
            clip_n: 0,
            pre_gain_db: 0.0,
            out_gain_db: 0.0,
            mix: 1.0,
            hp_hz: 0.0,
            hpf: [OnePole::default(); 2],
            rip_k: 0.0,
            rip_lp: 0.0,
            a_rip: 0.0,
            cv_n: 0.0,
            cv_fc: 2000.0,
            cv_lp: 0.0,
            a_cv: 1.0,
            cv_seed: 22222,
            det_neg_w: 1.0,
            rip_amt: 0.0,
            rip_fc: 30.0,
            rip_v: 0.0,
            rip_hp: OnePole::default(),
            rip_lp_f: OnePole::default(),
            gr_max: 0.0,
            gr_knee: 0.7,
            pre_sat: SoftSat::default(),
            post_sat: SoftSat::default(),
            out_sat: SoftSat::default(),
            hyst: [FluxHyst::default(); 2],
            sc: [Biquad::default(); 2],
            sc2: [Biquad::default(); 2],
            gr_dist_even: 0.0,
            post_kind: 0,
            out_kind: 0,
            post_tri: Triode::default(),
            out_tri: Triode::default(),
            post_pp: PushPull::default(),
            out_pp: PushPull::default(),
            fet: JfetCell::default(),
            use_fet: false,
            oversample: true,
            sr: 44100.0,
            e1: 0.0,
            e2: 0.0,
            p2: 0.0,
            gain_at_zero: 0.0,
            pre_lin: 1.0,
            out_lin: 1.0,
            rms_a: 1.0,
            hyst_r: FluxHyst::default(),
            ptri: [Triode::default(), Triode::default()],
            otri: [Triode::default(), Triode::default()],
            ppp: [PushPull::default(), PushPull::default()],
            opp: [PushPull::default(), PushPull::default()],
            os: [Oversampler4x::default(), Oversampler4x::default()],
            os2: [Oversampler4x::default(), Oversampler4x::default()],
            dly: [[0.0; K_DLY]; 2],
            dpos: 0,
            inv: [0.0; K_INV_MAX],
            inv_start: -100.0,
            inv_slope: 0.0,
            inv_len: 2,
        }
    }
}

#[inline]
fn colour(kind: i32, s: &SoftSat, t: &mut Triode, pp: &mut PushPull, clip: Option<&[f32]>, clip_n: usize, clip_u: f64, x: f64) -> f64 {
    if kind == 1 {
        t.process(x)
    } else if kind == 2 {
        pp.process(x)
    } else if let (3, Some(tab)) = (kind, clip) {
        clip_tab_lookup(tab, clip_n, clip_u, x)
    } else {
        s.apply(x)
    }
}

impl CompCore {
    pub fn rate(&self) -> f64 {
        self.sr * if self.oversample { 4.0 } else { 1.0 }
    }
    pub fn latency(&self) -> usize {
        if self.oversample { Oversampler4x::latency() } else { 0 }
    }
    #[inline]
    pub fn gr_sat(&self, g: f64) -> f64 {
        if self.gr_max <= 0.0 {
            return g;
        }
        let x = (self.gr_max - g) / self.gr_knee;
        if x > 30.0 { g } else { self.gr_max - self.gr_knee * x.exp().ln_1p() }
    }
    /// Current gain reduction in dB (smoothed store, before ripple / noise), positive = reducing.
    pub fn gr_db(&self) -> f64 {
        if !(self.compress && self.table.is_some()) {
            return 0.0;
        }
        let gr = if self.two_cap || self.slow_store { self.e1 + self.e2 } else { self.e1 };
        max(0.0, self.gr_sat(gr))
    }

    pub fn prepare(&mut self, sample_rate: f64) {
        self.sr = sample_rate;
        let fs = self.rate();
        for h in self.hyst.iter_mut() {
            h.prepare(fs);
        }
        self.rms_a = tau_coef(self.rms_tau, fs);
        self.a_rip = 1.0 - (-2.0 * K_PI * 5.0 / fs).exp();
        self.a_cv = 1.0 - (-2.0 * K_PI * min(self.cv_fc, 0.45 * fs) / fs).exp();
        self.rip_hp.highpass(20.0, fs);
        self.rip_lp_f.lowpass(max(1.0, self.rip_fc), fs);
        for c in 0..2 {
            if self.post_kind == 1 {
                self.ptri[c].clone_from(&self.post_tri);
                self.ptri[c].configure(fs);
            }
            if self.post_kind == 2 {
                self.ppp[c].clone_from(&self.post_pp);
                self.ppp[c].configure(fs);
            }
            if self.out_kind == 1 {
                self.otri[c].clone_from(&self.out_tri);
                self.otri[c].configure(fs);
            }
            if self.out_kind == 2 {
                self.opp[c].clone_from(&self.out_pp);
                self.opp[c].configure(fs);
            }
            self.os[c].prepare();
            self.os2[c].prepare();
        }
        let (hp_hz, sr) = (self.hp_hz, self.sr);
        for h in self.hpf.iter_mut() {
            if hp_hz > 0.0 { h.highpass(hp_hz, sr) } else { *h = OnePole::default() }
        }
        self.rebuild();
        self.reset();
    }

    pub fn reset(&mut self) {
        self.e1 = 0.0;
        self.e2 = 0.0;
        self.p2 = 0.0;
        // the dry path's delay line (Mix below 100%): without this a reset kept the old audio
        self.dly = [[0.0; K_DLY]; 2];
        self.dpos = 0;
        self.rip_lp = 0.0;
        self.rip_v = 0.0;
        self.rip_hp.reset();
        self.rip_lp_f.reset();
        self.cv_lp = 0.0;
        self.cv_seed = 22222;
        for b in self.sc.iter_mut() {
            b.reset();
        }
        for b in self.sc2.iter_mut() {
            b.reset();
        }
        for h in self.hyst.iter_mut() {
            h.reset();
        }
        self.hyst_r = self.hyst[0];
        self.hyst_r.reset();
        for c in 0..2 {
            self.ptri[c].reset();
            self.ppp[c].reset();
            self.otri[c].reset();
            self.opp[c].reset();
            self.os[c].reset();
            self.os2[c].reset();
            self.hpf[c].reset();
        }
    }

    /// call after changing table / shift / feedback flags
    pub fn rebuild(&mut self) {
        self.gain_at_zero = if self.table.is_some() { self.lookup(-300.0) } else { 0.0 };
        if self.feedback && self.invert_net {
            self.build_inverse();
        }
        self.pre_lin = db_to_lin(self.pre_gain_db);
        self.out_lin = db_to_lin(self.out_gain_db);
        self.rms_a = tau_coef(self.rms_tau, self.rate());
    }

    /// stereo, in place
    pub fn process(&mut self, l: &mut [f32], r: &mut [f32]) {
        crate::common::scrub(l, r);
        let n = l.len().min(r.len());
        for i in 0..n {
            let dl = l[i] as f64;
            let dr = r[i] as f64;
            let mut yl;
            let mut yr;
            if self.oversample {
                let mut ul = [0.0; 4];
                let mut ur = [0.0; 4];
                let mut ol = [0.0; 4];
                let mut orr = [0.0; 4];
                self.os[0].up(dl, &mut ul);
                self.os[1].up(dr, &mut ur);
                for k in 0..4 {
                    ol[k] = ul[k];
                    orr[k] = ur[k];
                    let (a, b) = self.tick(ol[k], orr[k]);
                    ol[k] = a;
                    orr[k] = b;
                }
                yl = self.os2[0].down(&ol);
                yr = self.os2[1].down(&orr);
                if self.hp_hz > 0.0 {
                    yl = self.hpf[0].process(yl);
                    yr = self.hpf[1].process(yr);
                }
                if self.mix < 1.0 {
                    let dpos = self.dpos;
                    self.dly[0][dpos] = dl;
                    self.dly[1][dpos] = dr;
                    let rd = (dpos + 1) % K_DLY;
                    self.dpos = (dpos + 1) % K_DLY;
                    let mix = self.mix;
                    l[i] = (mix * yl + (1.0 - mix) * self.dly[0][rd]) as f32;
                    r[i] = (mix * yr + (1.0 - mix) * self.dly[1][rd]) as f32;
                    continue;
                }
            } else {
                let (a, b) = self.tick(dl, dr);
                yl = a;
                yr = b;
                if self.hp_hz > 0.0 {
                    yl = self.hpf[0].process(yl);
                    yr = self.hpf[1].process(yr);
                }
                if self.mix < 1.0 {
                    yl = self.mix * yl + (1.0 - self.mix) * dl;
                    yr = self.mix * yr + (1.0 - self.mix) * dr;
                }
            }
            l[i] = yl as f32;
            r[i] = yr as f32;
        }
    }

    /// the static/feedback target GR for detector level `lev` at current GR `grv`
    #[inline]
    fn target_at(&self, lev: f64, grv: f64) -> f64 {
        if !self.feedback {
            return max(0.0, self.gain_at_zero - self.lookup(lev));
        }
        let lo = lev + (self.gain_at_zero - self.gr_sat(grv));
        if self.invert_net { self.inv_law(lo) } else { max(0.0, self.gain_at_zero - self.lookup(lo)) }
    }

    #[inline]
    fn tick(&mut self, lin: f64, rin: f64) -> (f64, f64) {
        let l = self.pre_sat.apply(lin * self.pre_lin);
        let r = self.pre_sat.apply(rin * self.pre_lin);
        let mut gr = if self.two_cap || self.slow_store { self.e1 + self.e2 } else { self.e1 };
        if self.rip_k != 0.0 {
            gr = max(0.0, gr + self.rip_k * (self.e1 - self.rip_lp));
        }
        let gr_base = gr;
        if self.rip_amt != 0.0 {
            gr = max(0.0, gr + self.rip_amt * self.rip_v);
        }
        gr = self.gr_sat(gr);
        if self.cv_n > 0.0 {
            self.cv_seed = self.cv_seed.wrapping_mul(1664525).wrapping_add(1013904223);
            self.cv_lp += self.a_cv * ((self.cv_seed >> 8) as f64 * (2.0 / 16777216.0) - 1.0 - self.cv_lp);
            gr *= 1.0 + self.cv_n * self.cv_lp;
        }
        let g = db_to_lin(self.gain_at_zero - gr);
        let (cl, cr);
        if self.use_fet {
            let gg = min(g, 1.0);
            let extra = g / max(gg, 1e-12);
            cl = self.fet.process(l, gg, gr) * extra;
            cr = self.fet.process(r, gg, gr) * extra;
        } else {
            cl = l * g + self.gr_dist_even * gr * (l * g) * (l * g);
            cr = r * g + self.gr_dist_even * gr * (r * g) * (r * g);
        }
        let mut yl = colour(self.post_kind, &self.post_sat, &mut self.ptri[0], &mut self.ppp[0], self.clip_tab, self.clip_n, self.clip_u, cl);
        let mut yr = colour(self.post_kind, &self.post_sat, &mut self.ptri[1], &mut self.ppp[1], self.clip_tab, self.clip_n, self.clip_u, cr);
        if self.compress && self.table.is_some() {
            let sl = self.sc2[0].process(self.sc[0].process(l));
            let srr = self.sc2[1].process(self.sc[1].process(r));
            let a;
            if self.rms {
                self.p2 += self.rms_a * (0.5 * (sl * sl + srr * srr) - self.p2);
                a = max(self.p2, 0.0).sqrt();
            } else {
                a = if self.det_pol == 0 {
                    if self.det_neg_w >= 1.0 {
                        max(sl.abs(), srr.abs())
                    } else {
                        max(max(sl, -self.det_neg_w * sl), max(srr, -self.det_neg_w * srr))
                    }
                } else {
                    let dp = self.det_pol as f64;
                    max(0.0, max(dp * sl, dp * srr))
                };
            }
            let lev = lin_to_db(a);
            let a_att = self.a_att;
            if self.two_cap {
                let g0 = self.e1 + self.e2;
                let mut d = 0.0;
                let t0 = self.target_at(lev, g0);
                if t0 > g0 {
                    let mut lo = 0.0;
                    let mut hi = (t0 - g0) * a_att + 1e-12;
                    for _ in 0..18 {
                        let mid = 0.5 * (lo + hi);
                        let f = mid - a_att * (self.target_at(lev, g0 + mid * (1.0 + self.cap_ratio)) - g0);
                        if f > 0.0 { hi = mid } else { lo = mid }
                    }
                    d = 0.5 * (lo + hi) / a_att;
                }
                self.e1 += a_att * d;
                self.e2 += a_att * self.cap_ratio * d;
                self.e1 -= self.a_t1 * self.e1;
                self.e2 -= self.a_t2 * self.e2;
            } else if self.slow_store {
                let e2in = if self.slow_out { 0.0 } else { self.e2 };
                let g0 = self.e1 + e2in;
                let t0 = self.target_at(lev, g0);
                if t0 > g0 {
                    let mut lo = self.e1;
                    let mut hi = self.e1 + (t0 - g0);
                    if !self.feedback {
                        self.e1 = self.e1 + a_att * (t0 - g0);
                    } else {
                        let e1 = self.e1;
                        for _ in 0..18 {
                            let mid = 0.5 * (lo + hi);
                            let f = mid - e1 - a_att * (self.target_at(lev, mid + e2in) - mid - e2in);
                            if f > 0.0 { hi = mid } else { lo = mid }
                        }
                        self.e1 = 0.5 * (lo + hi);
                    }
                }
                self.e1 -= self.a_rel * self.e1;
                let st = self.slow_k * if self.slow_from_total { self.e1 + self.e2 } else { self.e1 };
                if st > self.e2 {
                    self.e2 += self.a_slow_atk * (st - self.e2);
                }
                self.e2 -= self.a_slow_rel * self.e2;
            } else {
                let g0 = self.e1;
                let t0 = self.target_at(lev, g0);
                if t0 > g0 {
                    let mut lo = g0;
                    let mut hi = t0;
                    if !self.feedback {
                        self.e1 = g0 + a_att * (t0 - g0);
                    } else {
                        for _ in 0..18 {
                            let mid = 0.5 * (lo + hi);
                            let f = mid - g0 - a_att * (self.target_at(lev, mid) - mid);
                            if f > 0.0 { hi = mid } else { lo = mid }
                        }
                        self.e1 = 0.5 * (lo + hi);
                    }
                }
                self.e1 -= self.a_rel * self.e1;
            }
            if self.gr_max > 0.0 {
                self.e1 = min(self.e1, self.gr_max + 12.0);
                self.e2 = min(self.e2, self.gr_max + 12.0);
            }
            if self.rip_amt != 0.0 {
                let t = self.target_at(lev, gr_base);
                self.rip_v = self.rip_lp_f.process(self.rip_hp.process(t));
            }
            self.rip_lp += self.a_rip * (self.e1 - self.rip_lp);
        }
        let hl = self.hyst[0].process(yl) * self.out_lin;
        yl = colour(self.out_kind, &self.out_sat, &mut self.otri[0], &mut self.opp[0], self.clip_tab, self.clip_n, self.clip_u, hl);
        let hr = self.hyst_r.process(yr) * self.out_lin;
        yr = colour(self.out_kind, &self.out_sat, &mut self.otri[1], &mut self.opp[1], self.clip_tab, self.clip_n, self.clip_u, hr);
        (yl, yr)
    }

    pub fn lookup(&self, lev: f64) -> f64 {
        let t = self.table.unwrap_or(&[0.0]);
        let len = self.table_len;
        let x = (lev - self.shift_db - self.table_start) / self.table_step;
        if x <= 0.0 {
            return t[0];
        }
        if x >= (len - 1) as f64 {
            return t[len - 1] + (x - (len - 1) as f64) * (t[len - 1] - t[len - 5]) / 4.0;
        }
        let k = x as i32 as usize;
        let f = x - k as f64;
        t[k] + f * (t[k + 1] - t[k])
    }

    fn inv_law(&self, lsc: f64) -> f64 {
        let x = (lsc - self.inv_start) / K_INV_STEP;
        if x <= 0.0 {
            return self.inv[0];
        }
        let n = self.inv_len;
        if x >= (n - 1) as f64 {
            return self.inv[n - 1] + (x - (n - 1) as f64) * self.inv_slope * K_INV_STEP;
        }
        let k = x as i32 as usize;
        let f = x - k as f64;
        self.inv[k] + f * (self.inv[k + 1] - self.inv[k])
    }

    fn build_inverse(&mut self) {
        let table = match self.table {
            Some(t) => t,
            None => return,
        };
        let nn = self.table_len.min(512);
        let mut lout = [0.0f64; 512];
        let mut grv = [0.0f64; 512];
        for k in 0..nn {
            let lin = self.table_start + k as f64 * self.table_step + self.shift_db;
            grv[k] = max(0.0, self.gain_at_zero - table[k]);
            lout[k] = lin - grv[k];
            if k > 0 {
                lout[k] = max(lout[k], lout[k - 1] + 1e-6);
            }
        }
        self.inv_start = lout[0];
        self.inv_len = (K_INV_MAX as i32).min(((lout[nn - 1] - self.inv_start) / K_INV_STEP) as i32 + 1) as usize;
        let mut j = 0usize;
        for k in 0..self.inv_len {
            let x = self.inv_start + k as f64 * K_INV_STEP;
            while j + 2 < nn && lout[j + 1] < x {
                j += 1;
            }
            let f = clamp((x - lout[j]) / (lout[j + 1] - lout[j]), 0.0, 1.0);
            self.inv[k] = grv[j] + f * (grv[j + 1] - grv[j]);
        }
        let dl = lout[nn - 1] - lout[nn - 5];
        self.inv_slope = if dl > 1e-9 { (grv[nn - 1] - grv[nn - 5]) / dl } else { 0.0 };
    }
}
