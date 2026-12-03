//! "G-Bus": console stereo bus compressor, voiced against reference renders (port of ij_gbus.h).
//! Stereo-linked sidechain (optional HPF) -> rectifier -> RC detector -> measured static transfer per ratio ->
//! VCA -> make-up -> dry/wet. Detector mode 4 (the default) is the hardware's feedback topology.

use crate::common::{clamp, db_to_lin, lin_to_db, lround, max, min, tau_coef, Biquad};
use crate::tables::gbus as tab;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GBusParams {
    /// knob -15..+15
    pub thresh_db: f64,
    /// 0..15
    pub makeup_db: f64,
    /// 0.1, 0.3, 1, 3, 10, 30
    pub attack_ms: f64,
    /// 0.1, 0.3, 0.6, 1.2; 0 = Auto
    pub release_s: f64,
    /// 2, 4, 10
    pub ratio: f64,
    /// 0 = off, else 20..500
    pub sc_hpf_hz: f64,
    /// 0..1
    pub mix: f64,
}

impl Default for GBusParams {
    fn default() -> Self {
        Self { thresh_db: 0.0, makeup_db: 0.0, attack_ms: 1.0, release_s: 0.0, ratio: 2.0, sc_hpf_hz: 0.0, mix: 1.0 }
    }
}

/// Fitted voicing constants. `det_mode` defaults to 4 (feedback), which is also what the C++ plugin's
/// loadVoicing() sets, so the header default and the plugin agree.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GBusVoicing {
    pub det_mode: f64,
    pub thr_scale: f64,
    pub thr_offset: f64,
    pub log_floor: f64,
    pub att_scale: f64,
    pub rel_scale: f64,
    pub at0: f64,
    pub at1: f64,
    pub at2: f64,
    pub at3: f64,
    pub at4: f64,
    pub at5: f64,
    pub rl0: f64,
    pub rl1: f64,
    pub rl2: f64,
    pub rl3: f64,
    pub auto_fast: f64,
    pub auto_slow: f64,
    pub auto_charge: f64,
    pub out_trim: f64,
    pub fb_t1: f64,
    pub fb_t2: f64,
    pub fb_cap_ratio: f64,
}

impl Default for GBusVoicing {
    fn default() -> Self {
        Self {
            det_mode: 4.0,
            thr_scale: 1.32767,
            thr_offset: -0.008,
            log_floor: -90.0,
            att_scale: 1.0,
            rel_scale: 1.0,
            at0: 1.022649,
            at1: 2.121131,
            at2: 3.755027,
            at3: 12.808901,
            at4: 41.815415,
            at5: 113.498062,
            rl0: 0.082299,
            rl1: 0.125257,
            rl2: 0.319467,
            rl3: 0.420634,
            auto_fast: 0.1,
            auto_slow: 1.5,
            auto_charge: 0.5,
            out_trim: 0.0,
            fb_t1: 0.043087,
            fb_t2: 4.278469,
            fb_cap_ratio: 0.065466,
        }
    }
}

const K_FB_MAX: usize = 1024;
const K_FB_STEP: f64 = 0.25;

#[derive(Clone, Debug)]
pub struct GBus {
    pub p: GBusParams,
    pub v: GBusVoicing,
    /// false = exact bypass (C++ `Params::enabled`)
    pub enabled: bool,
    fb_gr: [f64; K_FB_MAX],
    fb_start: f64,
    fb_slope_end: f64,
    fb_len: usize,
    sr: f64,
    e1: f64,
    e2: f64,
    a_att: f64,
    a_rel: f64,
    a_fast: f64,
    a_slow: f64,
    a_charge: f64,
    shift: f64,
    out_db: f64,
    gain_at_zero: f64,
    mode: i32,
    ratio_idx: usize,
    auto_mode: bool,
    use_hpf: bool,
    hp_l: Biquad,
    hp_r: Biquad,
}

impl Default for GBus {
    fn default() -> Self {
        Self {
            p: GBusParams::default(),
            v: GBusVoicing::default(),
            enabled: true,
            fb_gr: [0.0; K_FB_MAX],
            fb_start: -100.0,
            fb_slope_end: 0.0,
            fb_len: 2,
            sr: 44100.0,
            e1: 0.0,
            e2: 0.0,
            a_att: 1.0,
            a_rel: 1.0,
            a_fast: 1.0,
            a_slow: 1.0,
            a_charge: 1.0,
            shift: 0.0,
            out_db: 0.0,
            gain_at_zero: 0.0,
            mode: 1,
            ratio_idx: 0,
            auto_mode: true,
            use_hpf: false,
            hp_l: Biquad::default(),
            hp_r: Biquad::default(),
        }
    }
}

impl GBus {
    pub fn prepare(&mut self, sample_rate: f64) {
        self.sr = sample_rate;
        self.update();
        self.reset();
    }
    pub fn reset(&mut self) {
        self.e1 = 0.0;
        self.e2 = 0.0;
        self.hp_l.reset();
        self.hp_r.reset();
    }
    pub fn set_params(&mut self, p: GBusParams) {
        self.p = p;
        self.update();
    }
    pub fn latency(&self) -> usize {
        0
    }
    /// Current gain reduction in dB (positive).
    pub fn gr_db(&self) -> f32 {
        let gr = match self.mode {
            4 => if self.auto_mode { self.e1 + self.e2 } else { self.e1 },
            3 => self.e1,
            m => {
                let env_db = if m == 0 { lin_to_db(self.e1) } else if m == 1 { self.e1 + self.v.log_floor } else { 0.5 * lin_to_db(self.e1) };
                self.gain_at_zero - self.static_gain(env_db)
            }
        };
        max(0.0, gr) as f32
    }

    pub fn process(&mut self, lb: &mut [f32], rb: &mut [f32]) {
        if !self.enabled {
            return;
        }
        crate::common::scrub(lb, rb);
        let n = lb.len().min(rb.len());
        let mix = self.p.mix;
        for i in 0..n {
            let l = lb[i] as f64;
            let r = rb[i] as f64;
            let mut sl = l;
            let mut sr_ = r;
            if self.use_hpf {
                sl = self.hp_l.process(sl);
                sr_ = self.hp_r.process(sr_);
            }
            let a = max(sl.abs(), sr_.abs());
            if self.mode == 4 {
                let gr_now = if self.auto_mode { self.e1 + self.e2 } else { self.e1 };
                let target = self.fb_law(lin_to_db(a) - gr_now);
                if self.auto_mode {
                    let d = target - gr_now;
                    if d > 0.0 {
                        self.e1 += self.a_att * d;
                        self.e2 += self.a_att * self.v.fb_cap_ratio * d;
                    }
                    self.e1 -= self.a_fast * self.e1;
                    self.e2 -= self.a_slow * self.e2;
                } else {
                    if target > self.e1 {
                        self.e1 += self.a_att * (target - self.e1);
                    }
                    self.e1 -= self.a_rel * self.e1;
                }
                let gr = if self.auto_mode { self.e1 + self.e2 } else { self.e1 };
                let g = db_to_lin(self.gain_at_zero - gr + self.out_db);
                let wl = l * g;
                let wr = r * g;
                lb[i] = (mix * wl + (1.0 - mix) * l) as f32;
                rb[i] = (mix * wr + (1.0 - mix) * r) as f32;
                continue;
            }
            if self.mode == 3 {
                let target = max(0.0, self.gain_at_zero - self.static_gain(lin_to_db(a)));
                if self.auto_mode {
                    if target > self.e1 {
                        self.e1 += self.a_att * (target - self.e1);
                    }
                    self.e1 -= self.a_fast * (self.e1 - min(self.e1, self.e2));
                    if self.e1 > self.e2 {
                        self.e2 += self.a_charge * (self.e1 - self.e2);
                    }
                    self.e2 -= self.a_slow * self.e2;
                } else {
                    if target > self.e1 {
                        self.e1 += self.a_att * (target - self.e1);
                    }
                    self.e1 -= self.a_rel * self.e1;
                }
                let g = db_to_lin(self.gain_at_zero - self.e1 + self.out_db);
                let wl = l * g;
                let wr = r * g;
                lb[i] = (mix * wl + (1.0 - mix) * l) as f32;
                rb[i] = (mix * wr + (1.0 - mix) * r) as f32;
                continue;
            }
            let u = if self.mode == 0 {
                a
            } else if self.mode == 1 {
                max(0.0, lin_to_db(a) - self.v.log_floor)
            } else {
                a * a
            };
            if self.auto_mode {
                if u > self.e1 {
                    self.e1 += self.a_att * (u - self.e1);
                } else {
                    self.e1 += self.a_fast * (max(self.e2, u) - self.e1);
                }
                if self.e1 > self.e2 {
                    self.e2 += self.a_charge * (self.e1 - self.e2);
                } else {
                    self.e2 -= self.a_slow * self.e2;
                }
            } else {
                self.e1 += (if u > self.e1 { self.a_att } else { self.a_rel }) * (u - self.e1);
            }
            let env_db = if self.mode == 0 {
                lin_to_db(self.e1)
            } else if self.mode == 1 {
                self.e1 + self.v.log_floor
            } else {
                0.5 * lin_to_db(self.e1)
            };
            let g = db_to_lin(self.static_gain(env_db) + self.out_db);
            let wl = l * g;
            let wr = r * g;
            lb[i] = (mix * wl + (1.0 - mix) * l) as f32;
            rb[i] = (mix * wr + (1.0 - mix) * r) as f32;
        }
    }

    /// static transfer: gain (dB) for a detector level (dBFS)
    pub fn static_gain(&self, env_db: f64) -> f64 {
        let t = &tab::GAIN[self.ratio_idx];
        let k_len = tab::K_LEN;
        let x = (env_db - self.shift - tab::K_START) / tab::K_STEP;
        if x <= 0.0 {
            return t[0];
        }
        if x >= (k_len - 1) as f64 {
            return t[k_len - 1] + (x - (k_len - 1) as f64) * (t[k_len - 1] - t[k_len - 5]) / 4.0;
        }
        let k = x as i32 as usize;
        let f = x - k as f64;
        t[k] + f * (t[k + 1] - t[k])
    }

    /// feedback law: gain reduction (dB) for a sidechain level measured after the gain cell
    pub fn fb_law(&self, lsc: f64) -> f64 {
        let x = (lsc - self.fb_start) / K_FB_STEP;
        if x <= 0.0 {
            return self.fb_gr[0];
        }
        let n = self.fb_len;
        if x >= (n - 1) as f64 {
            return self.fb_gr[n - 1] + (x - (n - 1) as f64) * self.fb_slope_end * K_FB_STEP;
        }
        let k = x as i32 as usize;
        let f = x - k as f64;
        self.fb_gr[k] + f * (self.fb_gr[k + 1] - self.fb_gr[k])
    }

    fn build_feedback_law(&mut self) {
        const KL: usize = tab::K_LEN;
        let t = &tab::GAIN[self.ratio_idx];
        let mut lin = [0.0f64; KL];
        let mut lout = [0.0f64; KL];
        let mut gr = [0.0f64; KL];
        for k in 0..KL {
            lin[k] = tab::K_START + k as f64 * tab::K_STEP + self.shift;
            gr[k] = max(0.0, self.gain_at_zero - t[k]);
            lout[k] = lin[k] - gr[k];
        }
        for k in 1..KL {
            lout[k] = max(lout[k], lout[k - 1] + 1e-6);
        }
        self.fb_start = lout[0];
        self.fb_len = (K_FB_MAX as i32).min(((lout[KL - 1] - self.fb_start) / K_FB_STEP) as i32 + 1) as usize;
        let mut j = 0usize;
        for k in 0..self.fb_len {
            let x = self.fb_start + k as f64 * K_FB_STEP;
            while j + 2 < KL && lout[j + 1] < x {
                j += 1;
            }
            let f = (x - lout[j]) / (lout[j + 1] - lout[j]);
            self.fb_gr[k] = gr[j] + clamp(f, 0.0, 1.0) * (gr[j + 1] - gr[j]);
        }
        let dl = lout[KL - 1] - lout[KL - 5];
        self.fb_slope_end = if dl > 1e-9 { (gr[KL - 1] - gr[KL - 5]) / dl } else { 0.0 };
    }

    fn update(&mut self) {
        let (p, v, sr) = (self.p, self.v, self.sr);
        self.mode = lround(v.det_mode) as i32;
        self.a_att = tau_coef(p.attack_ms * 1e-3 * v.att_scale, sr);
        self.auto_mode = p.release_s <= 0.0;
        self.a_rel = tau_coef(p.release_s * v.rel_scale, sr);
        if self.mode >= 3 {
            let at = [v.at0, v.at1, v.at2, v.at3, v.at4, v.at5];
            let ak = [0.1, 0.3, 1.0, 3.0, 10.0, 30.0];
            let rt = [v.rl0, v.rl1, v.rl2, v.rl3];
            let rk = [0.1, 0.3, 0.6, 1.2];
            let mut ia = 0;
            let mut ir = 0;
            for k in 0..6 {
                if (p.attack_ms / ak[k]).ln().abs() < (p.attack_ms / ak[ia]).ln().abs() {
                    ia = k;
                }
            }
            for k in 0..4 {
                if (max(p.release_s, 1e-3) / rk[k]).ln().abs() < (max(p.release_s, 1e-3) / rk[ir]).ln().abs() {
                    ir = k;
                }
            }
            self.a_att = tau_coef(at[ia] * 1e-3, sr);
            self.a_rel = tau_coef(rt[ir], sr);
        }
        self.a_fast = tau_coef(v.auto_fast, sr);
        self.a_slow = tau_coef(v.auto_slow, sr);
        self.a_charge = tau_coef(v.auto_charge, sr);
        self.ratio_idx = if p.ratio < 3.0 { 0 } else if p.ratio < 7.0 { 1 } else { 2 };
        self.shift = v.thr_scale * (p.thresh_db + 15.0) + v.thr_offset;
        self.out_db = p.makeup_db + v.out_trim;
        self.gain_at_zero = self.static_gain(-200.0);
        if self.mode == 4 {
            self.build_feedback_law();
            self.a_fast = tau_coef(v.fb_t1, sr);
            self.a_slow = tau_coef(v.fb_t2, sr);
        }
        self.use_hpf = p.sc_hpf_hz > 0.0;
        if self.use_hpf {
            self.hp_l.highpass(p.sc_hpf_hz, 0.707, sr);
            self.hp_r.highpass(p.sc_hpf_hz, 0.707, sr);
        }
    }

    /// Fit variable by its tools/models.h name (voicing files).
    pub fn set_var(&mut self, name: &str, x: f64) -> bool {
        let v = &mut self.v;
        let f: &mut f64 = match name {
            "detMode" => &mut v.det_mode,
            "thrScale" => &mut v.thr_scale,
            "thrOffset" => &mut v.thr_offset,
            "logFloor" => &mut v.log_floor,
            "attScale" => &mut v.att_scale,
            "relScale" => &mut v.rel_scale,
            "autoFast" => &mut v.auto_fast,
            "autoSlow" => &mut v.auto_slow,
            "autoCharge" => &mut v.auto_charge,
            "outTrim" => &mut v.out_trim,
            "at0" => &mut v.at0,
            "at1" => &mut v.at1,
            "at2" => &mut v.at2,
            "at3" => &mut v.at3,
            "at4" => &mut v.at4,
            "at5" => &mut v.at5,
            "rl0" => &mut v.rl0,
            "rl1" => &mut v.rl1,
            "rl2" => &mut v.rl2,
            "rl3" => &mut v.rl3,
            "fbT1" => &mut v.fb_t1,
            "fbT2" => &mut v.fb_t2,
            "fbCapRatio" => &mut v.fb_cap_ratio,
            _ => return false,
        };
        *f = x;
        true
    }

    /// Spec knob by its tools/models.h name (writes `p`; call set_params / prepare afterwards).
    pub fn set_knob(&mut self, name: &str, x: f64) -> bool {
        let p = &mut self.p;
        match name {
            "thresh" => p.thresh_db = x,
            "makeup" => p.makeup_db = x,
            "attack" => p.attack_ms = x,
            "release" => p.release_s = x,
            "ratio" => p.ratio = x,
            "schpf" => p.sc_hpf_hz = x,
            "mix" => p.mix = x,
            _ => return false,
        }
        true
    }
}
