//! "FET-76": FET limiting amplifier, voiced against reference renders (port of ij_fet76.h).
//! Feedback FET design on the shared CompCore: measured net curves per ratio button (inverted to the
//! feedback law), per-position attack / release, slow second store, measured knob gain tables.

use crate::comp::{CompCore, SoftSat};
use crate::common::{clamp, lround, max, min, tau_coef};
use crate::tables::{fet76 as tab, fet76_clip as clip};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fet76Params {
    /// knob 0..1 (reference label -inf..0)
    pub input: f64,
    /// knob 0..1
    pub output: f64,
    /// 1 (slow) .. 7 (fast)
    pub attack: f64,
    /// 1 (slow) .. 7 (fast)
    pub release: f64,
    /// 0 none, 4, 8, 12, 20, 420 (4+20 buttons)
    pub ratio: i32,
    pub mix: f64,
}

impl Default for Fet76Params {
    fn default() -> Self {
        Self { input: 0.5, output: 0.5, attack: 4.0, release: 4.0, ratio: 4, mix: 1.0 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fet76Voicing {
    pub at1: f64,
    pub at7: f64,
    pub rl1: f64,
    pub rl7: f64,
    pub slow_tau: f64,
    pub cap_ratio: f64,
    pub pre_l: f64,
    pub pre_e: f64,
    pub post_l: f64,
    pub post_e: f64,
    pub out_l: f64,
    pub out_e: f64,
    pub fet_even: f64,
    pub fet_k: f64,
    pub fet_k_gr: f64,
    pub post_kind: f64,
    pub out_kind: f64,
    pub post_drive: f64,
    pub post_imb: f64,
    pub out_drive: f64,
    pub out_imb: f64,
    pub hyst_fc: f64,
    pub hyst_k3: f64,
    pub hyst_k2: f64,
    pub hyst_ke: f64,
    pub hyst_k4: f64,
    pub hp_hz: f64,
    pub shift: f64,
    pub atk: [f64; 7],
    pub rel: [f64; 7],
    pub use_pos: f64,
    pub ab_drive: f64,
    pub ab_shift: f64,
    pub ab_atk: f64,
    pub ab_rip: f64,
    pub ab_det: f64,
    pub ab_rip_amt: f64,
    pub ab_rip_fc: f64,
    pub ab_neg_w: f64,
    pub ab_rel: f64,
    pub cv_n: f64,
    pub cv_fc: f64,
    pub os: f64,
    pub gr_max: f64,
    pub gr_knee: f64,
    pub slow_out: f64,
    pub slow_k: f64,
    pub slow_atk: f64,
    pub slow_rel: f64,
    pub ash: [f64; 7],
    pub rsh: [f64; 7],
    pub sh_p: f64,
    pub det_pol: f64,
}

impl Default for Fet76Voicing {
    fn default() -> Self {
        Self {
            at1: 0.005519,
            at7: 0.000464,
            rl1: 2.038655,
            rl7: 0.144095,
            slow_tau: 0.220125,
            cap_ratio: 0.0,
            pre_l: 0.0,
            pre_e: 0.0,
            post_l: 1.860158,
            post_e: -0.293697,
            out_l: 0.0,
            out_e: 0.0,
            fet_even: 0.0,
            fet_k: 0.051079,
            fet_k_gr: -0.013214,
            post_kind: 3.0,
            out_kind: 0.0,
            post_drive: 1.074022,
            post_imb: -0.225024,
            out_drive: 0.415978,
            out_imb: 0.1412,
            hyst_fc: 22.603279,
            hyst_k3: 0.000367,
            hyst_k2: 0.0,
            hyst_ke: 0.000099,
            hyst_k4: 0.0,
            hp_hz: 10.860276,
            shift: 10.85738,
            atk: [0.005843, 0.003584, 0.002749, 0.002193, 0.00204, 0.000987, 0.000324],
            rel: [1.607215, 1.494943, 1.256262, 0.826467, 0.625825, 0.13326, 0.133127],
            use_pos: 1.0,
            ab_drive: 2.198087,
            ab_shift: 0.566728,
            ab_atk: 5.675536,
            ab_rip: 0.0,
            ab_det: 0.0,
            ab_rip_amt: 0.015111,
            ab_rip_fc: 30.0,
            ab_neg_w: 0.931928,
            ab_rel: 0.158128,
            cv_n: 0.0,
            cv_fc: 2000.0,
            os: 1.0,
            gr_max: 40.039744,
            gr_knee: 3.996316,
            slow_out: 1.0,
            slow_k: 0.061796,
            slow_atk: 4.868382,
            slow_rel: 6.07966,
            ash: [-2.155306, -2.35228, -2.660648, -2.090117, -1.957653, -1.447394, 0.0],
            rsh: [0.0, -0.947386, 1.0, -1.02674, -1.347688, -2.098457, -1.916085],
            sh_p: 1.932585,
            det_pol: 1.0,
        }
    }
}

/// Knob labels (reference dB text) -> normalised knob (tools/models.h `fetKnob`)
pub fn fet_knob(label: f64) -> f64 {
    const LAB: [f64; 21] = [
        -90.0, -55.14, -50.29, -45.43, -40.57, -36.0, -33.6, -31.2, -28.8, -26.4, -24.0, -21.6, -19.2, -16.8, -14.4, -12.0, -9.6, -7.2, -4.8, -2.4, 0.0,
    ];
    if label <= LAB[0] {
        return 0.0;
    }
    for i in 0..20 {
        if label <= LAB[i + 1] {
            return 0.05 * (i as f64 + (label - LAB[i]) / (LAB[i + 1] - LAB[i]));
        }
    }
    1.0
}

#[derive(Clone, Debug)]
pub struct Fet76 {
    pub p: Fet76Params,
    pub v: Fet76Voicing,
    pub core: CompCore,
    /// false = exact bypass (C++ `Params::enabled`)
    pub enabled: bool,
    sr: f64,
}

impl Default for Fet76 {
    fn default() -> Self {
        Self { p: Fet76Params::default(), v: Fet76Voicing::default(), core: CompCore::default(), enabled: true, sr: 44100.0 }
    }
}

impl Fet76 {
    pub fn prepare(&mut self, sample_rate: f64) {
        self.sr = sample_rate;
        self.update();
        self.core.prepare(self.sr);
    }
    pub fn reset(&mut self) {
        self.core.reset();
    }
    /// Note: switching into / out of all-buttons (420) re-prepares the core (colour-stage tables), as in C++.
    pub fn set_params(&mut self, np: Fet76Params) {
        let ab_change = (np.ratio == 420) != (self.p.ratio == 420);
        self.p = np;
        self.update();
        if ab_change {
            self.core.prepare(self.sr);
        } else {
            self.core.rebuild();
        }
    }
    pub fn latency(&self) -> usize {
        self.core.latency()
    }
    pub fn gr_db(&self) -> f32 {
        self.core.gr_db() as f32
    }
    pub fn process(&mut self, l: &mut [f32], r: &mut [f32]) {
        if self.enabled {
            self.core.process(l, r);
        }
    }

    pub fn knob_gain(t: &[f64; 20], k: f64) -> f64 {
        let x = k / 0.05 - 1.0;
        if x <= 0.0 {
            return t[0] + x * 20.0;
        }
        if x >= 19.0 {
            return t[19];
        }
        let i = x as i32 as usize;
        let f = x - i as f64;
        t[i] + f * (t[i + 1] - t[i])
    }

    fn update(&mut self) {
        let (p, v) = (self.p, self.v);
        let core = &mut self.core;
        core.oversample = v.os > 0.5;
        let fs = self.sr * if core.oversample { 4.0 } else { 1.0 };
        core.compress = p.ratio != 0;
        core.table = Some(match p.ratio {
            8 => &tab::R8[..],
            12 => &tab::R12[..],
            20 => &tab::R20[..],
            420 => &tab::R420[..],
            _ => &tab::R4[..],
        });
        core.table_len = tab::K_LEN;
        core.table_start = tab::K_START;
        core.table_step = tab::K_STEP;
        core.feedback = true;
        core.invert_net = true;
        let gin = Self::knob_gain(&tab::IN_GAIN, p.input);
        let gout = Self::knob_gain(&tab::OUT_GAIN, p.output) - Self::knob_gain(&tab::OUT_GAIN, 0.5);
        core.pre_gain_db = gin;
        core.out_gain_db = gout;
        let lin7 = |t: &[f64; 7], k: f64| {
            let x = clamp(k - 1.0, 0.0, 6.0);
            let i = 5.min(x as i32) as usize;
            t[i] + (x - i as f64) * (t[i + 1] - t[i])
        };
        let sa = min(0.0, lin7(&v.ash, p.attack));
        let sr7 = min(0.0, lin7(&v.rsh, p.release));
        let pn = max(1.0, v.sh_p);
        let tsh = -((-sa).powf(pn) + (-sr7).powf(pn)).powf(1.0 / pn);
        core.shift_db = v.shift + tsh + if p.ratio == 420 { v.ab_shift } else { 0.0 };
        let lerp_log = |a: f64, b: f64, t: f64| (a.ln() + (b.ln() - a.ln()) * t).exp();
        let tabf = |t: &[f64; 7], k: f64| {
            let x = clamp(k - 1.0, 0.0, 6.0);
            let i = 5.min(x as i32) as usize;
            lerp_log(t[i], t[i + 1], x - i as f64)
        };
        let ab = p.ratio == 420;
        let mut ta = if v.use_pos > 0.5 { tabf(&v.atk, p.attack) } else { lerp_log(v.at1, v.at7, clamp((p.attack - 1.0) / 6.0, 0.0, 1.0)) };
        let mut tr = if v.use_pos > 0.5 { tabf(&v.rel, p.release) } else { lerp_log(v.rl1, v.rl7, clamp((p.release - 1.0) / 6.0, 0.0, 1.0)) };
        if ab {
            tr *= v.ab_rel;
        }
        if ab {
            ta *= v.ab_atk;
        }
        core.a_att = tau_coef(ta, fs);
        core.a_rel = tau_coef(tr, fs);
        core.slow_store = v.slow_k > 0.0;
        core.slow_out = v.slow_out > 0.5;
        core.slow_k = v.slow_k;
        core.a_slow_atk = tau_coef(v.slow_atk, fs);
        core.a_slow_rel = tau_coef(v.slow_rel, fs);
        core.two_cap = !core.slow_store && v.cap_ratio > 0.0;
        core.a_t1 = core.a_rel;
        core.a_t2 = tau_coef(v.slow_tau, fs);
        core.cap_ratio = v.cap_ratio;
        core.pre_sat = SoftSat::new(v.pre_l, v.pre_e);
        core.post_sat = SoftSat::new(v.post_l, v.post_e);
        core.out_sat = SoftSat::new(v.out_l, v.out_e);
        core.gr_dist_even = 0.0;
        core.use_fet = true;
        core.fet.k = v.fet_k;
        core.fet.k_gr = v.fet_k_gr;
        core.det_pol = lround(if ab && v.ab_det >= 0.0 { v.ab_det } else { v.det_pol }) as i32;
        core.rip_k = if ab { v.ab_rip } else { 0.0 };
        core.rip_amt = if ab { v.ab_rip_amt } else { 0.0 };
        core.rip_fc = v.ab_rip_fc;
        core.det_neg_w = if ab { v.ab_neg_w } else { 1.0 };
        core.cv_n = v.cv_n;
        core.cv_fc = v.cv_fc;
        core.gr_max = v.gr_max;
        core.gr_knee = v.gr_knee;
        core.post_kind = lround(v.post_kind) as i32;
        core.clip_tab = Some(&clip::K_TAB[..]);
        core.clip_n = clip::K_N;
        core.clip_u = clip::K_U / if p.ratio == 420 { v.ab_drive } else { 1.0 };
        core.out_kind = lround(v.out_kind) as i32;
        let abm = if p.ratio == 420 { v.ab_drive } else { 1.0 };
        core.post_tri.drive = v.post_drive * abm;
        core.post_pp.a.drive = v.post_drive * abm;
        core.post_pp.imbalance = v.post_imb;
        core.out_tri.drive = v.out_drive;
        core.out_pp.a.drive = v.out_drive;
        core.out_pp.imbalance = v.out_imb;
        core.hyst[0].fc = v.hyst_fc;
        core.hyst[0].k3 = v.hyst_k3;
        core.hyst[0].k2 = v.hyst_k2;
        core.hyst[0].ke = v.hyst_ke;
        core.hyst[0].k4 = v.hyst_k4;
        core.mix = p.mix;
        core.hp_hz = v.hp_hz;
    }

    /// Fit variable by its tools/models.h name (voicing files).
    pub fn set_var(&mut self, name: &str, x: f64) -> bool {
        let v = &mut self.v;
        let idx = |pre: &str| -> Option<usize> {
            let rest = name.strip_prefix(pre)?;
            if rest.len() == 1 { rest.parse::<usize>().ok() } else { None }
        };
        // per-position arrays: as0..as6, rs0..rs6, a1..a7, r1..r7
        if let Some(i) = idx("as").filter(|&i| i < 7) {
            v.ash[i] = x;
            return true;
        }
        if let Some(i) = idx("rs").filter(|&i| i < 7) {
            v.rsh[i] = x;
            return true;
        }
        let f: &mut f64 = match name {
            "at1" => &mut v.at1,
            "at7" => &mut v.at7,
            "rl1" => &mut v.rl1,
            "rl7" => &mut v.rl7,
            "slowTau" => &mut v.slow_tau,
            "capRatio" => &mut v.cap_ratio,
            "preL" => &mut v.pre_l,
            "preE" => &mut v.pre_e,
            "postL" => &mut v.post_l,
            "postE" => &mut v.post_e,
            "outL" => &mut v.out_l,
            "outE" => &mut v.out_e,
            "shift" => &mut v.shift,
            "fetK" => &mut v.fet_k,
            "fetKGr" => &mut v.fet_k_gr,
            "postKind" => &mut v.post_kind,
            "outKind" => &mut v.out_kind,
            "postDrive" => &mut v.post_drive,
            "postImb" => &mut v.post_imb,
            "outDrive" => &mut v.out_drive,
            "outImb" => &mut v.out_imb,
            "hystFc" => &mut v.hyst_fc,
            "hpHz" => &mut v.hp_hz,
            "hystK3" => &mut v.hyst_k3,
            "hystK2" => &mut v.hyst_k2,
            "hystKe" => &mut v.hyst_ke,
            "hystK4" => &mut v.hyst_k4,
            "abDrive" => &mut v.ab_drive,
            "abShift" => &mut v.ab_shift,
            "abAtk" => &mut v.ab_atk,
            "abRip" => &mut v.ab_rip,
            "abRipAmt" => &mut v.ab_rip_amt,
            "abRipFc" => &mut v.ab_rip_fc,
            "abNegW" => &mut v.ab_neg_w,
            "abRel" => &mut v.ab_rel,
            "cvN" => &mut v.cv_n,
            "os" => &mut v.os,
            "cvFc" => &mut v.cv_fc,
            "abDet" => &mut v.ab_det,
            "grMax" => &mut v.gr_max,
            "grKnee" => &mut v.gr_knee,
            "slowOut" => &mut v.slow_out,
            "slowK" => &mut v.slow_k,
            "slowAtk" => &mut v.slow_atk,
            "slowRel" => &mut v.slow_rel,
            "shP" => &mut v.sh_p,
            "detPol" => &mut v.det_pol,
            "a1" => &mut v.atk[0],
            "a2" => &mut v.atk[1],
            "a3" => &mut v.atk[2],
            "a4" => &mut v.atk[3],
            "a5" => &mut v.atk[4],
            "a6" => &mut v.atk[5],
            "a7" => &mut v.atk[6],
            "r1" => &mut v.rel[0],
            "r2" => &mut v.rel[1],
            "r3" => &mut v.rel[2],
            "r4" => &mut v.rel[3],
            "r5" => &mut v.rel[4],
            "r6" => &mut v.rel[5],
            "r7" => &mut v.rel[6],
            _ => return false,
        };
        *f = x;
        true
    }

    /// Spec knob by its tools/models.h name. `input` / `output` take the reference dB label (fetKnob mapping).
    pub fn set_knob(&mut self, name: &str, x: f64) -> bool {
        let p = &mut self.p;
        match name {
            "input" => p.input = fet_knob(x),
            "output" => p.output = fet_knob(x),
            "ratio" => p.ratio = x as i32,
            "attack" => p.attack = x,
            "release" => p.release = x,
            "mix" => p.mix = x,
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The same audio after a reset gives the same output, also with the dry path mixed in
    /// (stress test 2026-12-03: with Mix below 100% the dry delay line kept the old audio).
    #[test]
    fn a_reset_forgets_everything_including_the_dry_path() {
        let mut d = Fet76::default();
        d.prepare(48_000.0);
        d.set_params(Fet76Params { input: 0.8, mix: 0.5, ..Default::default() });
        let mut seed = 1u32;
        let src: Vec<f32> = (0..4800)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5
            })
            .collect();
        let run = |d: &mut Fet76| {
            let (mut l, mut r) = (src.clone(), src.clone());
            d.process(&mut l, &mut r);
            l
        };
        let first = run(&mut d);
        d.reset();
        let second = run(&mut d);
        assert!(first.iter().zip(&second).all(|(a, b)| a.to_bits() == b.to_bits()), "output differs after reset");
    }
}
