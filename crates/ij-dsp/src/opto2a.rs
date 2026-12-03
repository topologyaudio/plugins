//! "Opto-2A": optical tube leveling amplifier, voiced against reference renders (port of ij_opto2a.h).
//! T4 optical attenuator -> tube make-up amp -> output transformer; sidechain from the output (Voicing::fb)
//! -> emphasis shelf -> photocell model in the gain-reduction domain (fast + slow state with memory).

use crate::analog::{PushPull, Triode};
use crate::comp::{clip_tab_lookup, FluxHyst, SoftSat};
use crate::common::{clamp, db_to_lin, lin_to_db, lround, max, min, tau_coef, Biquad, Oversampler4x, K_PI};
use crate::tables::{opto2a as tab, opto2a_clip as clip};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Opto2AParams {
    /// 0..100 (reference label)
    pub peak_reduction: f64,
    /// 0..100 (reference label)
    pub gain: f64,
    pub limit: bool,
    /// 0..100 (reference label)
    pub emphasis: f64,
    pub mix: f64,
}

impl Default for Opto2AParams {
    fn default() -> Self {
        Self { peak_reduction: 40.0, gain: 40.0, limit: false, emphasis: 0.0, mix: 1.0 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Opto2AVoicing {
    pub sh: [f64; 6],
    pub lim_off: f64,
    pub t_a: f64,
    pub t_r1: f64,
    pub t_c: f64,
    pub t_min: f64,
    pub t_max: f64,
    pub t_m: f64,
    pub m_ref: f64,
    pub emph_k: f64,
    pub emph_f: f64,
    pub sc_base: f64,
    pub emph_hs: f64,
    pub emph_b: f64,
    pub emph_p: f64,
    pub knee_k: f64,
    pub knee_x: f64,
    pub knee_w: f64,
    pub knee_g: f64,
    pub sc_ls_db: f64,
    pub sc_ls_f: f64,
    pub sc_max: f64,
    pub sc_kn: f64,
    pub lim_ff: f64,
    pub fb: f64,
    pub post_l: f64,
    pub post_e: f64,
    pub out_l: f64,
    pub out_e: f64,
    pub hyst_fc: f64,
    pub hyst_k3: f64,
    pub hyst_k2: f64,
    pub hyst_ke: f64,
    pub hyst_k4: f64,
    pub tri_drive: f64,
    pub out_kind: f64,
    pub out_drive: f64,
    pub out_imb: f64,
    pub clip_mode: f64,
    pub clip_drive: f64,
    pub c2e: f64,
    pub c2o: f64,
    pub clip_pos: f64,
}

impl Default for Opto2AVoicing {
    fn default() -> Self {
        Self {
            sh: [38.492212, 20.704953, 8.098462, -0.421242, -13.529011, -21.393841],
            lim_off: 1.364481,
            t_a: 0.01008,
            t_r1: 0.134573,
            t_c: 1.843596,
            t_min: 0.897504,
            t_max: 1.678702,
            t_m: 49.770671,
            m_ref: 19.593922,
            emph_k: 8.192397,
            emph_f: 100.0,
            sc_base: 0.588495,
            emph_hs: 1.0,
            emph_b: 1.414712,
            emph_p: 0.20008,
            knee_k: -0.002205,
            knee_x: 0.051983,
            knee_w: 0.009116,
            knee_g: 1.294419,
            sc_ls_db: 0.459127,
            sc_ls_f: 211.151575,
            sc_max: -17.703725,
            sc_kn: 1.264459,
            lim_ff: 0.0,
            fb: 1.0,
            post_l: 1.5,
            post_e: 0.02,
            out_l: 0.0,
            out_e: 0.0,
            hyst_fc: 30.0,
            hyst_k3: 0.0,
            hyst_k2: 0.0,
            hyst_ke: 0.0,
            hyst_k4: 0.0,
            tri_drive: 0.3,
            out_kind: 1.0,
            out_drive: 0.3,
            out_imb: 0.02,
            clip_mode: 1.0,
            clip_drive: 1.018927,
            c2e: -0.009464,
            c2o: 0.000091,
            clip_pos: 1.0,
        }
    }
}

#[derive(Clone, Debug, Default)]
struct Col {
    up: Oversampler4x,
    dn: Oversampler4x,
    t1: Triode,
    t2: Triode,
    pp: PushPull,
    hy: FluxHyst,
}

const K_DLY: usize = 49;
const K_INV_MAX: usize = 512;
const K_INV_STEP: f64 = 0.25;

#[derive(Clone, Debug)]
pub struct Opto2A {
    pub p: Opto2AParams,
    pub v: Opto2AVoicing,
    /// false = exact bypass (C++ `Params::enabled`)
    pub enabled: bool,
    col: [Col; 2],
    dly: [[f64; K_DLY]; 2],
    dpos: usize,
    cfg_key: [f64; 4],
    k_dc: [f64; 2],
    a_kdc: f64,
    sr: f64,
    f: f64,
    s: f64,
    mm: f64,
    a_a: f64,
    a_r1: f64,
    a_c: f64,
    a_m: f64,
    gain_lin: f64,
    shift: f64,
    clip_scale: f64,
    fb_mode: bool,
    table: &'static [f64; 29],
    post_sat: SoftSat,
    out_sat: SoftSat,
    sh_l: Biquad,
    sh_r: Biquad,
    ls_l: Biquad,
    ls_r: Biquad,
    inv: [f64; K_INV_MAX],
    inv_start: f64,
    inv_slope: f64,
    inv_len: usize,
}

impl Default for Opto2A {
    fn default() -> Self {
        Self {
            p: Opto2AParams::default(),
            v: Opto2AVoicing::default(),
            enabled: true,
            col: [Col::default(), Col::default()],
            dly: [[0.0; K_DLY]; 2],
            dpos: 0,
            cfg_key: [-1.0; 4],
            k_dc: [0.0; 2],
            a_kdc: 0.0,
            sr: 44100.0,
            f: 0.0,
            s: 0.0,
            mm: 0.0,
            a_a: 1.0,
            a_r1: 1.0,
            a_c: 1.0,
            a_m: 1.0,
            gain_lin: 1.0,
            shift: 0.0,
            clip_scale: 1.0,
            fb_mode: false,
            table: &tab::COMP60,
            post_sat: SoftSat::default(),
            out_sat: SoftSat::default(),
            sh_l: Biquad::default(),
            sh_r: Biquad::default(),
            ls_l: Biquad::default(),
            ls_r: Biquad::default(),
            inv: [0.0; K_INV_MAX],
            inv_start: -100.0,
            inv_slope: 0.0,
            inv_len: 2,
        }
    }
}

/// Reference label (0..100) -> normalised knob
pub fn label_to_knob(label: f64) -> f64 {
    const LAB: [f64; 11] = [0.0, 5.0, 16.0, 28.0, 39.0, 50.0, 61.0, 72.0, 84.0, 95.0, 100.0];
    if label <= 0.0 {
        return 0.0;
    }
    for i in 0..10 {
        if label <= LAB[i + 1] {
            return 0.1 * (i as f64 + (label - LAB[i]) / (LAB[i + 1] - LAB[i]));
        }
    }
    1.0
}

fn gain_db_of(label: f64) -> f64 {
    let gt = &tab::GAIN_TAB;
    let kn = label_to_knob(label) / 0.05 - 1.0;
    if kn <= 0.0 {
        return gt[0] + kn * 20.0;
    }
    if kn >= 19.0 {
        return gt[19];
    }
    let i = kn as i32 as usize;
    gt[i] + (kn - i as f64) * (gt[i + 1] - gt[i])
}

impl Opto2A {
    pub fn prepare(&mut self, sample_rate: f64) {
        self.sr = sample_rate;
        self.update();
        self.reset();
    }
    pub fn reset(&mut self) {
        self.f = 0.0;
        self.s = 0.0;
        self.mm = 0.0;
        self.k_dc = [0.0; 2];
        self.sh_l.reset();
        self.sh_r.reset();
        self.ls_l.reset();
        self.ls_r.reset();
        for c in self.col.iter_mut() {
            c.up.reset();
            c.dn.reset();
            c.t1.reset();
            c.t2.reset();
            c.pp.reset();
            c.hy.reset();
        }
        self.dly = [[0.0; K_DLY]; 2];
    }
    pub fn set_params(&mut self, p: Opto2AParams) {
        self.p = p;
        self.update();
    }
    pub fn latency(&self) -> usize {
        Oversampler4x::latency()
    }
    /// Current gain reduction in dB (positive): max of the fast and slow photocell states.
    pub fn gr_db(&self) -> f32 {
        max(self.f, self.s) as f32
    }

    pub fn process(&mut self, lb: &mut [f32], rb: &mut [f32]) {
        if !self.enabled {
            return;
        }
        crate::common::scrub(lb, rb);
        let n = lb.len().min(rb.len());
        let v = self.v;
        for i in 0..n {
            let mut dl = lb[i] as f64;
            let mut dr = rb[i] as f64;
            if v.knee_k != 0.0 {
                let sp = |z: f64| {
                    let t = z / v.knee_w;
                    if t > 30.0 { z } else { v.knee_w * t.exp().ln_1p() }
                };
                let s0 = sp(-v.knee_x);
                let kk = v.knee_k * max(0.0, 1.0 + v.knee_g * max(self.f, self.s) / 10.0);
                let al = kk * (sp(dl - v.knee_x) - s0);
                let ar = kk * (sp(dr - v.knee_x) - s0);
                self.k_dc[0] += self.a_kdc * (al - self.k_dc[0]);
                self.k_dc[1] += self.a_kdc * (ar - self.k_dc[1]);
                dl += al - self.k_dc[0];
                dr += ar - self.k_dc[1];
            }
            let gr = max(self.f, self.s);
            let gpre = db_to_lin(-gr);
            let g = gpre * self.gain_lin;
            let cm = v.clip_mode > 0.5;
            let mut yl = dl * if cm { gpre } else { g };
            let mut yr = dr * if cm { gpre } else { g };
            // sidechain
            let mut sl = if self.fb_mode { if cm { yl } else { yl / self.gain_lin } } else { dl };
            let mut srr = if self.fb_mode { if cm { yr } else { yr / self.gain_lin } } else { dr };
            sl = self.ls_l.process(self.sh_l.process(sl));
            srr = self.ls_r.process(self.sh_r.process(srr));
            let mut lev = lin_to_db(max(sl.abs(), srr.abs()));
            if v.sc_max != 0.0 {
                let z = (v.sc_max - (lev - self.shift)) / v.sc_kn;
                if z < 30.0 {
                    lev = self.shift + v.sc_max - v.sc_kn * z.exp().ln_1p();
                }
            }
            let target = if self.fb_mode { self.inv_law(lev) } else { max(0.0, -self.lookup(lev)) };
            if target > self.f {
                self.f += self.a_a * (target - self.f);
            }
            self.f -= self.a_r1 * self.f;
            if self.f > self.s {
                self.s += self.a_c * (self.f - self.s);
            }
            let tr2 = v.t_min + (v.t_max - v.t_min) * self.mm;
            self.s -= tau_coef(tr2, self.sr) * self.s;
            self.mm += self.a_m * (min(1.0, self.s / v.m_ref) - self.mm);
            yl = self.colour4x(0, yl);
            yr = self.colour4x(1, yr);
            let dpos = self.dpos;
            self.dly[0][dpos] = dl;
            self.dly[1][dpos] = dr;
            let rd = (dpos + 1) % K_DLY;
            self.dpos = rd;
            let mix = self.p.mix;
            lb[i] = (mix * yl + (1.0 - mix) * self.dly[0][rd]) as f32;
            rb[i] = (mix * yr + (1.0 - mix) * self.dly[1][rd]) as f32;
        }
    }

    #[inline]
    fn colour4x(&mut self, c: usize, x: f64) -> f64 {
        let v = &self.v;
        let (gain_lin, clip_scale, out_sat) = (self.gain_lin, self.clip_scale, self.out_sat);
        let cc = &mut self.col[c];
        let mut u = [0.0; 4];
        cc.up.up(x, &mut u);
        if v.clip_mode > 0.5 {
            for k in 0..4 {
                let d = v.clip_drive * clip_scale;
                let mut y = clip_tab_lookup(&clip::K_TAB, clip::K_N, clip::K_U, u[k] * d) / d * gain_lin;
                y = y + v.c2e * y * y + v.c2o * y * y * y;
                u[k] = cc.hy.process(y);
            }
            return cc.dn.down(&u);
        }
        let ok = lround(v.out_kind);
        for k in 0..4 {
            let mut y = cc.t1.process(u[k]);
            y = if ok == 2 { cc.pp.process(y) } else if ok == 1 { cc.t2.process(y) } else { out_sat.apply(y) };
            u[k] = cc.hy.process(y);
        }
        cc.dn.down(&u)
    }

    fn lookup(&self, lev: f64) -> f64 {
        let t = self.table;
        let kl = tab::K_LEN;
        let x = (lev - self.shift - tab::K_START) / tab::K_STEP;
        if x <= 0.0 {
            return t[0];
        }
        if x >= (kl - 1) as f64 {
            return t[kl - 1] + (x - (kl - 1) as f64) * (t[kl - 1] - t[kl - 3]) / 2.0;
        }
        let k = x as i32 as usize;
        let fr = x - k as f64;
        t[k] + fr * (t[k + 1] - t[k])
    }
    fn inv_law(&self, lo: f64) -> f64 {
        let x = (lo - self.inv_start) / K_INV_STEP;
        if x <= 0.0 {
            return self.inv[0];
        }
        let n = self.inv_len;
        if x >= (n - 1) as f64 {
            return self.inv[n - 1] + (x - (n - 1) as f64) * self.inv_slope * K_INV_STEP;
        }
        let k = x as i32 as usize;
        let fr = x - k as f64;
        self.inv[k] + fr * (self.inv[k + 1] - self.inv[k])
    }
    fn build_inverse(&mut self) {
        const KL: usize = tab::K_LEN;
        let t = self.table;
        let mut lout = [0.0f64; KL];
        let mut grv = [0.0f64; KL];
        for k in 0..KL {
            let lin = tab::K_START + k as f64 * tab::K_STEP + self.shift;
            grv[k] = max(0.0, -t[k]);
            lout[k] = lin - grv[k];
            if k > 0 {
                lout[k] = max(lout[k], lout[k - 1] + 1e-6);
            }
        }
        self.inv_start = lout[0];
        self.inv_len = (K_INV_MAX as i32).min(((lout[KL - 1] - self.inv_start) / K_INV_STEP) as i32 + 1) as usize;
        let mut j = 0usize;
        for k in 0..self.inv_len {
            let x = self.inv_start + k as f64 * K_INV_STEP;
            while j + 2 < KL && lout[j + 1] < x {
                j += 1;
            }
            let fr = clamp((x - lout[j]) / (lout[j + 1] - lout[j]), 0.0, 1.0);
            self.inv[k] = grv[j] + fr * (grv[j + 1] - grv[j]);
        }
        let dl = lout[KL - 1] - lout[KL - 3];
        self.inv_slope = if dl > 1e-9 { (grv[KL - 1] - grv[KL - 3]) / dl } else { 0.0 };
    }

    fn update(&mut self) {
        let (p, v, sr) = (self.p, self.v, self.sr);
        self.table = if p.limit { &tab::LIM80 } else { &tab::COMP60 };
        let pr = clamp(p.peak_reduction, 0.0, 100.0) / 20.0;
        let k = 4.min(pr as i32) as usize;
        let base = v.sh[k] + (pr - k as f64) * (v.sh[k + 1] - v.sh[k]);
        let rf = if p.limit { v.sh[4] } else { v.sh[3] };
        self.shift = base - rf + (if p.limit { v.lim_off } else { 0.0 }) + v.emph_b * clamp(p.emphasis, 0.0, 100.0) / 100.0;
        self.fb_mode = v.fb > 0.5 && !(p.limit && v.lim_ff > 0.5);
        if self.fb_mode {
            self.build_inverse();
        }
        self.a_a = tau_coef(v.t_a, sr);
        self.a_r1 = tau_coef(v.t_r1, sr);
        self.a_c = tau_coef(v.t_c, sr);
        self.a_m = tau_coef(v.t_m, sr);
        let gdb = gain_db_of(p.gain);
        self.gain_lin = db_to_lin(gdb);
        self.a_kdc = 1.0 - (-2.0 * K_PI * 5.0 / sr).exp();
        self.clip_scale = db_to_lin(v.clip_pos * (gdb - gain_db_of(50.0)));
        self.post_sat = SoftSat::new(v.post_l, v.post_e);
        self.out_sat = SoftSat::new(v.out_l, v.out_e);
        let key = [v.tri_drive, v.out_drive, v.out_imb, sr];
        let mut re_tube = false;
        for i in 0..4 {
            re_tube |= self.cfg_key[i] != key[i];
            self.cfg_key[i] = key[i];
        }
        if re_tube {
            for c in self.col.iter_mut() {
                c.up.prepare();
                c.dn.prepare();
                c.t1.drive = v.tri_drive;
                c.t1.configure(4.0 * sr);
                c.t2.drive = v.out_drive;
                c.t2.bplus = 300.0;
                c.t2.rp = 22e3;
                c.t2.rk = 1000.0;
                c.t2.mu = 21.5;
                c.t2.kg1 = 1180.0;
                c.t2.kp = 84.0;
                c.t2.kvb = 300.0;
                c.t2.ex = 1.3;
                c.t2.configure(4.0 * sr); // Koren 12AU7 (12BH7-like)
                c.pp.a.clone_from(&c.t2);
                c.pp.imbalance = v.out_imb;
                c.pp.configure(4.0 * sr);
                c.hy.fc = v.hyst_fc;
                c.hy.k3 = v.hyst_k3;
                c.hy.k2 = v.hyst_k2;
                c.hy.ke = v.hyst_ke;
                c.hy.k4 = v.hyst_k4;
                c.hy.prepare(4.0 * sr);
            }
        }
        for c in self.col.iter_mut() {
            c.hy.fc = v.hyst_fc;
            c.hy.k3 = v.hyst_k3;
            c.hy.k2 = v.hyst_k2;
            c.hy.ke = v.hyst_ke;
            c.hy.k4 = v.hyst_k4;
            c.hy.prepare(4.0 * sr);
        }
        let eg = v.sc_base - v.emph_k * (clamp(p.emphasis, 0.0, 100.0) / 100.0).powf(v.emph_p);
        if v.sc_ls_db.abs() > 1e-6 {
            self.ls_l.low_shelf(v.sc_ls_f, 0.5, v.sc_ls_db, sr);
            self.ls_r = self.ls_l;
        } else {
            self.ls_l.set_identity();
            self.ls_r.set_identity();
        }
        if eg.abs() > 1e-6 {
            if v.emph_hs > 0.5 { self.sh_l.high_shelf(v.emph_f, 0.5, eg, sr) } else { self.sh_l.low_shelf(v.emph_f, 0.5, eg, sr) }
            self.sh_r = self.sh_l;
        } else {
            self.sh_l.set_identity();
            self.sh_r.set_identity();
        }
    }

    /// Fit variable by its tools/models.h name (voicing files).
    pub fn set_var(&mut self, name: &str, x: f64) -> bool {
        let v = &mut self.v;
        let f: &mut f64 = match name {
            "sh0" => &mut v.sh[0],
            "sh1" => &mut v.sh[1],
            "sh2" => &mut v.sh[2],
            "sh3" => &mut v.sh[3],
            "sh4" => &mut v.sh[4],
            "sh5" => &mut v.sh[5],
            "limOff" => &mut v.lim_off,
            "tA" => &mut v.t_a,
            "tR1" => &mut v.t_r1,
            "tC" => &mut v.t_c,
            "tMin" => &mut v.t_min,
            "tMax" => &mut v.t_max,
            "tM" => &mut v.t_m,
            "mRef" => &mut v.m_ref,
            "emphK" => &mut v.emph_k,
            "scBase" => &mut v.sc_base,
            "emphHs" => &mut v.emph_hs,
            "emphB" => &mut v.emph_b,
            "emphP" => &mut v.emph_p,
            "kneeK" => &mut v.knee_k,
            "kneeX" => &mut v.knee_x,
            "kneeW" => &mut v.knee_w,
            "kneeG" => &mut v.knee_g,
            "scLsDb" => &mut v.sc_ls_db,
            "scLsF" => &mut v.sc_ls_f,
            "scMax" => &mut v.sc_max,
            "scKn" => &mut v.sc_kn,
            "limFf" => &mut v.lim_ff,
            "emphF" => &mut v.emph_f,
            "fb" => &mut v.fb,
            "postL" => &mut v.post_l,
            "postE" => &mut v.post_e,
            "outL" => &mut v.out_l,
            "outE" => &mut v.out_e,
            "clipMode" => &mut v.clip_mode,
            "clipDrive" => &mut v.clip_drive,
            "clipPos" => &mut v.clip_pos,
            "c2e" => &mut v.c2e,
            "c2o" => &mut v.c2o,
            "hystFc" => &mut v.hyst_fc,
            "hystK3" => &mut v.hyst_k3,
            "hystK2" => &mut v.hyst_k2,
            "hystKe" => &mut v.hyst_ke,
            "hystK4" => &mut v.hyst_k4,
            "triDrive" => &mut v.tri_drive,
            "outKind" => &mut v.out_kind,
            "outDrive" => &mut v.out_drive,
            "outImb" => &mut v.out_imb,
            _ => return false,
        };
        *f = x;
        true
    }

    /// Spec knob by its tools/models.h name.
    pub fn set_knob(&mut self, name: &str, x: f64) -> bool {
        let p = &mut self.p;
        match name {
            "limit" => p.limit = x > 0.5,
            "pr" => p.peak_reduction = x,
            "gain" => p.gain = x,
            "emphasis" => p.emphasis = x,
            "mix" => p.mix = x,
            _ => return false,
        }
        true
    }
}
