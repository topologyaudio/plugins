//! "2500": VCA stereo bus compressor with Thrust, voiced against reference renders (port of ij_api2500.h).
//! VCA design with an RMS detector on the shared CompCore. New = feed-forward, Old = feedback.
//! Measured gain-computer curves per ratio x knee; Thrust = sidechain tilt; output transformer.

use crate::comp::{CompCore, SoftSat};
use crate::common::{clamp, min, tau_coef};
use crate::tables::api2500 as tab;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Api2500Params {
    /// -20..+10 dB
    pub thresh: f64,
    /// 0.03 .. 30
    pub attack_ms: f64,
    /// 1.5, 2, 3, 4, 6, 10, 1000 (inf)
    pub ratio: f64,
    /// 0.05 .. 2; negative = Vari with |value| seconds
    pub release_s: f64,
    /// 0 soft, 1 medium, 2 hard
    pub knee: i32,
    /// 0 norm, 1 med, 2 loud
    pub thrust: i32,
    /// Type: Old (feedback)
    pub old_fb: bool,
    /// make-up 0..24
    pub gain_db: f64,
    pub mix: f64,
}

impl Default for Api2500Params {
    fn default() -> Self {
        Self { thresh: -10.0, attack_ms: 1.0, ratio: 4.0, release_s: 0.2, knee: 2, thrust: 0, old_fb: false, gain_db: 0.0, mix: 1.0 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Api2500Voicing {
    pub thr_scale: f64,
    pub at: [f64; 7],
    pub rl: [f64; 6],
    pub vari_scale: f64,
    pub rms_tau: f64,
    pub med_lo_g: f64,
    pub med_lo_f: f64,
    pub med_off: f64,
    pub loud_lo_g: f64,
    pub loud_lo_f: f64,
    pub loud_off: f64,
    pub hyst_fc: f64,
    pub hyst_k3: f64,
    pub hyst_k2: f64,
    pub hyst_ke: f64,
    pub hyst_k4: f64,
    pub hp_hz: f64,
    pub out_l: f64,
    pub out_e: f64,
    pub fb_makeup_in_loop: f64,
    pub base_db: f64,
    pub rel_fast: f64,
    pub slow_k: f64,
    pub slow_atk: f64,
    pub vari_rel: f64,
}

impl Default for Api2500Voicing {
    fn default() -> Self {
        Self {
            thr_scale: 0.841619,
            at: [0.000166, 0.000409, 0.001367, 0.004652, 0.009636, 0.010447, 0.015532],
            rl: [0.051082, 0.010213, 0.131685, 0.857304, 0.821133, 3.639817],
            vari_scale: 0.113978,
            rms_tau: 0.006341,
            med_lo_g: -3.089087,
            med_lo_f: 700.919821,
            med_off: 1.267652,
            loud_lo_g: -14.702762,
            loud_lo_f: 279.619406,
            loud_off: 8.837094,
            hyst_fc: 73.296958,
            hyst_k3: 0.014439,
            hyst_k2: 0.01927,
            hyst_ke: -0.00226,
            hyst_k4: 0.00164,
            hp_hz: 0.0,
            out_l: 3.903527,
            out_e: -0.001254,
            fb_makeup_in_loop: 0.0,
            base_db: 0.2,
            rel_fast: 0.126811,
            slow_k: 0.98,
            slow_atk: 0.892898,
            vari_rel: 3.579579,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Api2500 {
    pub p: Api2500Params,
    pub v: Api2500Voicing,
    pub core: CompCore,
    /// false = exact bypass (C++ `Params::enabled`)
    pub enabled: bool,
    sr: f64,
}

impl Default for Api2500 {
    fn default() -> Self {
        Self { p: Api2500Params::default(), v: Api2500Voicing::default(), core: CompCore::default(), enabled: true, sr: 44100.0 }
    }
}

fn nearest(x: f64, o: &[f64]) -> usize {
    let mut b = 0;
    for i in 1..o.len() {
        if (x / o[i]).ln().abs() < (x / o[b]).ln().abs() {
            b = i;
        }
    }
    b
}

static TABLES: [[&[f64; 153]; 3]; 7] = [
    [&tab::R1P5_K0, &tab::R1P5_K1, &tab::R1P5_K2],
    [&tab::R2_K0, &tab::R2_K1, &tab::R2_K2],
    [&tab::R3_K0, &tab::R3_K1, &tab::R3_K2],
    [&tab::R4_K0, &tab::R4_K1, &tab::R4_K2],
    [&tab::R6_K0, &tab::R6_K1, &tab::R6_K2],
    [&tab::R10_K0, &tab::R10_K1, &tab::R10_K2],
    [&tab::R1000_K0, &tab::R1000_K1, &tab::R1000_K2],
];

impl Api2500 {
    pub fn prepare(&mut self, sample_rate: f64) {
        self.sr = sample_rate;
        self.update();
        self.core.prepare(self.sr);
    }
    pub fn reset(&mut self) {
        self.core.reset();
    }
    pub fn set_params(&mut self, np: Api2500Params) {
        self.p = np;
        self.update();
        self.core.rebuild();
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

    fn update(&mut self) {
        let (p, v) = (self.p, self.v);
        let core = &mut self.core;
        let fs = self.sr * if core.oversample { 4.0 } else { 1.0 };
        const RK: [f64; 7] = [1.5, 2.0, 3.0, 4.0, 6.0, 10.0, 1000.0];
        let ri = nearest(p.ratio, &RK);
        core.table = Some(&TABLES[ri][p.knee.clamp(0, 2) as usize][..]);
        core.table_len = tab::K_LEN;
        core.table_start = tab::K_START;
        core.table_step = tab::K_STEP;
        core.feedback = p.old_fb;
        core.invert_net = false;
        const TK: [f64; 4] = [-20.0, -10.0, 0.0, 10.0];
        const TS: [f64; 4] = [0.0, 8.0, 18.0, 30.5];
        let tc = clamp(p.thresh, -20.0, 10.0);
        let ti = 2.min(((tc + 20.0) / 10.0) as i32) as usize;
        core.shift_db = TS[ti] + (tc - TK[ti]) / 10.0 * (TS[ti + 1] - TS[ti]) + if p.old_fb { v.fb_makeup_in_loop * -p.gain_db } else { 0.0 };
        const AK: [f64; 7] = [0.03, 0.1, 0.3, 1.0, 3.0, 10.0, 30.0];
        const RLK: [f64; 6] = [0.05, 0.1, 0.2, 0.5, 1.0, 2.0];
        core.a_att = tau_coef(v.at[nearest(p.attack_ms, &AK)], fs);
        let r_knob = if p.release_s < 0.0 {
            if v.slow_k > 0.0 { v.vari_rel * (-p.release_s) / 2.0 } else { -p.release_s * v.vari_scale }
        } else {
            v.rl[nearest(p.release_s, &RLK)]
        };
        core.slow_store = v.slow_k > 0.0;
        core.a_rel = tau_coef(if core.slow_store { min(r_knob, v.rel_fast) } else { r_knob }, fs);
        core.slow_from_total = true;
        core.slow_k = v.slow_k;
        core.a_slow_atk = tau_coef(v.slow_atk, fs);
        core.a_slow_rel = tau_coef(r_knob, fs);
        core.two_cap = false;
        core.rms = true;
        core.rms_tau = v.rms_tau;
        for b in core.sc.iter_mut() {
            b.set_identity();
        }
        for b in core.sc2.iter_mut() {
            b.set_identity();
        }
        if p.thrust == 1 {
            core.sc[0].low_shelf(30.703, 0.444, -11.271, fs);
            core.sc2[0].high_shelf(6399.07, 0.457, 11.214, fs);
            core.shift_db -= 0.008;
        }
        if p.thrust == 2 {
            core.sc[0].low_shelf(91.714, 0.448, -16.79, fs);
            core.sc2[0].high_shelf(11240.0, 0.227, 25.961, fs);
            core.shift_db -= 3.921;
        }
        core.sc[1] = core.sc[0];
        core.sc2[1] = core.sc2[0];
        core.pre_gain_db = 0.0;
        core.out_gain_db = p.gain_db + v.base_db;
        core.hyst[0].fc = v.hyst_fc;
        core.hyst[0].k3 = v.hyst_k3;
        core.hyst[0].k2 = v.hyst_k2;
        core.hyst[0].ke = v.hyst_ke;
        core.hyst[0].k4 = v.hyst_k4;
        core.out_sat = SoftSat::new(v.out_l, v.out_e);
        core.mix = p.mix;
        core.hp_hz = v.hp_hz;
    }

    /// Fit variable by its tools/models.h name (voicing files).
    pub fn set_var(&mut self, name: &str, x: f64) -> bool {
        let v = &mut self.v;
        let f: &mut f64 = match name {
            "thrScale" => &mut v.thr_scale,
            "at0" => &mut v.at[0],
            "at1" => &mut v.at[1],
            "at2" => &mut v.at[2],
            "at3" => &mut v.at[3],
            "at4" => &mut v.at[4],
            "at5" => &mut v.at[5],
            "at6" => &mut v.at[6],
            "rl0" => &mut v.rl[0],
            "rl1" => &mut v.rl[1],
            "rl2" => &mut v.rl[2],
            "rl3" => &mut v.rl[3],
            "rl4" => &mut v.rl[4],
            "rl5" => &mut v.rl[5],
            "variScale" => &mut v.vari_scale,
            "rmsTau" => &mut v.rms_tau,
            "medLoG" => &mut v.med_lo_g,
            "medLoF" => &mut v.med_lo_f,
            "medOff" => &mut v.med_off,
            "loudLoG" => &mut v.loud_lo_g,
            "loudLoF" => &mut v.loud_lo_f,
            "loudOff" => &mut v.loud_off,
            "hystFc" => &mut v.hyst_fc,
            "hpHz" => &mut v.hp_hz,
            "hystK3" => &mut v.hyst_k3,
            "hystK2" => &mut v.hyst_k2,
            "hystKe" => &mut v.hyst_ke,
            "hystK4" => &mut v.hyst_k4,
            "outL" => &mut v.out_l,
            "outE" => &mut v.out_e,
            "fbMakeupInLoop" => &mut v.fb_makeup_in_loop,
            "relFast" => &mut v.rel_fast,
            "slowK" => &mut v.slow_k,
            "slowAtk" => &mut v.slow_atk,
            "variRel" => &mut v.vari_rel,
            _ => return false,
        };
        *f = x;
        true
    }

    /// Spec knob by its tools/models.h name.
    pub fn set_knob(&mut self, name: &str, x: f64) -> bool {
        let p = &mut self.p;
        match name {
            "knee" => p.knee = x as i32,
            "thrust" => p.thrust = x as i32,
            "fb" => p.old_fb = x > 0.5,
            "thresh" => p.thresh = x,
            "attack" => p.attack_ms = x,
            "ratio" => p.ratio = x,
            "release" => p.release_s = x,
            "gain" => p.gain_db = x,
            "mix" => p.mix = x,
            _ => return false,
        }
        true
    }
}
