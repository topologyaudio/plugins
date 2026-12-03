//! "P-EQ 1A": passive tube program equalizer, voiced against reference renders (port of ij_peq1a.h).
//! 4x oversampling -> passive LCR network solved per sample by nodal analysis (trapezoidal companions) ->
//! make-up -> push-pull tube stage -> output transformer (flux distortion, HF/LF corners) -> output gain.

use crate::analog::PushPull;
use crate::comp::FluxHyst;
use crate::common::{db_to_lin, max, Oversampler4x, K_PI};
pub use crate::tables::peq1a_values::PEq1AValues;

/// The C++ calls the P-EQ's voicing struct `Values`; alias for symmetry with the other models.
pub type PEq1AVoicing = PEq1AValues;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PEq1AParams {
    /// 20, 30, 60, 100
    pub lf_hz: f64,
    /// 0..10
    pub lf_boost: f64,
    /// 0..10
    pub lf_atten: f64,
    /// 3, 4, 5, 8, 10, 12, 16
    pub hf_khz: f64,
    /// 0..10
    pub hf_boost: f64,
    /// 0 (sharp) .. 10 (broad)
    pub hf_bandwidth: f64,
    /// 5, 10, 20
    pub hf_atten_khz: f64,
    /// 0..10
    pub hf_atten: f64,
    /// -12..+12
    pub output_db: f64,
}

impl Default for PEq1AParams {
    fn default() -> Self {
        Self { lf_hz: 60.0, lf_boost: 0.0, lf_atten: 0.0, hf_khz: 8.0, hf_boost: 0.0, hf_bandwidth: 5.0, hf_atten_khz: 10.0, hf_atten: 0.0, output_db: 0.0 }
    }
}

const N: usize = 8; // unknown nodes: n1 r1 r2 nA nE nB nC nD
const N1: usize = 0;
const R1: usize = 1;
const R2: usize = 2;
const NA: usize = 3;
const NE: usize = 4;
const NB: usize = 5;
const NC: usize = 6;
const ND: usize = 7;
// reactive elements: 0 C(n1,r1)  1 L(r1,r2)  2 C(nE,nB)  3 C(nA,nC)  4 C(nB,gnd)
const RA: [usize; 5] = [N1, R1, NE, NA, NB];
const RB: [i32; 5] = [R1 as i32, R2 as i32, NB as i32, NC as i32, -1];

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct State {
    v: f64,
    i: f64,
}

#[derive(Clone, Debug, Default)]
struct Chan {
    os: Oversampler4x,
    st: [State; 5],
    lp: f64,
    hp: f64,
    hp_prev: f64,
    flux: f64,
    pp: PushPull,
    hy: FluxHyst,
}

#[derive(Clone, Debug)]
pub struct PEq1A {
    pub p: PEq1AParams,
    pub v: PEq1AValues,
    /// false = exact bypass (C++ `Params::enabled`)
    pub enabled: bool,
    ch: [Chan; 2],
    sr: f64,
    t: f64,
    yinv: [[f64; N]; N],
    g_in: f64,
    g_c: [f64; 5],
    g_l: f64,
    makeup: f64,
    out_gain: f64,
    lp_a: f64,
    hp_a: f64,
    flux_a: f64,
    cfg_key: [f64; 3],
}

impl Default for PEq1A {
    fn default() -> Self {
        Self {
            p: PEq1AParams::default(),
            v: PEq1AValues::default(),
            enabled: true,
            ch: [Chan::default(), Chan::default()],
            sr: 44100.0,
            t: 1.0 / (4.0 * 44100.0),
            yinv: [[0.0; N]; N],
            g_in: 0.0,
            g_c: [0.0; 5],
            g_l: 0.0,
            makeup: 1.0,
            out_gain: 1.0,
            lp_a: 0.0,
            hp_a: 0.0,
            flux_a: 0.0,
            cfg_key: [-1.0; 3],
        }
    }
}

fn taper(t: f64, k: f64) -> f64 {
    if k.abs() < 1e-6 { t } else { ((k * t).exp() - 1.0) / (k.exp() - 1.0) }
}
fn nearest(x: f64, opts: &[f64]) -> usize {
    let mut b = 0;
    for i in 1..opts.len() {
        if (x / opts[i]).ln().abs() < (x / opts[b]).ln().abs() {
            b = i;
        }
    }
    b
}

impl PEq1A {
    pub fn prepare(&mut self, sample_rate: f64) {
        self.sr = sample_rate;
        for c in self.ch.iter_mut() {
            c.os.prepare();
        }
        self.update();
        self.reset();
    }
    pub fn reset(&mut self) {
        for c in self.ch.iter_mut() {
            c.os.reset();
            c.st = [State::default(); 5];
            c.lp = 0.0;
            c.hp = 0.0;
            c.flux = 0.0;
            c.hp_prev = 0.0;
            c.pp.reset();
            c.hy.reset();
        }
    }
    pub fn set_params(&mut self, p: PEq1AParams) {
        self.p = p;
        self.update();
    }
    pub fn latency(&self) -> usize {
        Oversampler4x::latency()
    }
    /// An EQ has no gain reduction: always NaN.
    pub fn gr_db(&self) -> f32 {
        f32::NAN
    }

    pub fn process(&mut self, l: &mut [f32], r: &mut [f32]) {
        if !self.enabled {
            return;
        }
        crate::common::scrub(l, r);
        let n = l.len().min(r.len());
        for c in 0..2 {
            let io: &mut [f32] = if c == 0 { &mut l[..n] } else { &mut r[..n] };
            for x in io.iter_mut() {
                let mut up = [0.0; 4];
                let mut dn = [0.0; 4];
                self.ch[c].os.up(*x as f64, &mut up);
                for k in 0..4 {
                    dn[k] = self.tick(c, up[k]);
                }
                *x = self.ch[c].os.down(&dn) as f32;
            }
        }
    }

    #[inline]
    fn tick(&mut self, c: usize, vin: f64) -> f64 {
        let mut ii = [0.0f64; N];
        ii[N1] += self.g_in * vin;
        let mut j = [0.0f64; 5];
        {
            let st = &self.ch[c].st;
            for e in 0..5 {
                if e == 1 {
                    j[e] = st[e].i + self.g_l * st[e].v;
                    ii[RA[e]] -= j[e];
                    ii[RB[e] as usize] += j[e];
                } else {
                    j[e] = self.g_c[e] * st[e].v + st[e].i;
                    ii[RA[e]] += j[e];
                    if RB[e] >= 0 {
                        ii[RB[e] as usize] -= j[e];
                    }
                }
            }
        }
        let mut vv = [0.0f64; N];
        for row in 0..N {
            let mut s = 0.0;
            for k in 0..N {
                s += self.yinv[row][k] * ii[k];
            }
            vv[row] = s;
        }
        let (g_l, g_c) = (self.g_l, self.g_c);
        let ch = &mut self.ch[c];
        for e in 0..5 {
            let vn = vv[RA[e]] - if RB[e] >= 0 { vv[RB[e] as usize] } else { 0.0 };
            ch.st[e].i = if e == 1 { g_l * vn + j[e] } else { g_c[e] * vn - j[e] };
            ch.st[e].v = vn;
        }
        let x = vv[ND] * self.makeup;
        let mut y = ch.pp.process(x);
        y = ch.hy.process(y);
        ch.lp += self.lp_a * (y - ch.lp);
        let hp_out = self.hp_a * (ch.hp + ch.lp - ch.hp_prev);
        ch.hp_prev = ch.lp;
        ch.hp = hp_out;
        hp_out * self.out_gain
    }

    fn update(&mut self) {
        let (p, v) = (self.p, self.v);
        self.t = 1.0 / (4.0 * self.sr);
        let t = self.t;
        const LFO: [f64; 4] = [20.0, 30.0, 60.0, 100.0];
        const HFO: [f64; 7] = [3.0, 4.0, 5.0, 8.0, 10.0, 12.0, 16.0];
        const HAO: [f64; 3] = [5.0, 10.0, 20.0];
        let li = nearest(p.lf_hz, &LFO);
        let hi = nearest(p.hf_khz, &HFO);
        let ai = nearest(p.hf_atten_khz, &HAO);
        let tiny = 1e-3;
        let b = taper(p.hf_boost / 10.0, v.k_b);
        let c = taper(p.hf_atten / 10.0, v.k_c);
        let z0 = v.z0[hi];
        let f0 = v.f0[hi];
        let lr = z0 / (2.0 * K_PI * f0);
        let cr = 1.0 / (2.0 * K_PI * f0 * z0);
        let r_in = max((1.0 - b) * v.rhf, tiny);
        let r_hb = max(b * v.rhf, tiny);
        let r_arm = v.rq * taper(p.hf_bandwidth / 10.0, v.k_q) + v.rqfix + v.dcr;
        let r_ch1 = max((1.0 - c) * v.rcuthi, tiny);
        let r_ch2 = max(c * v.rcuthi, tiny);
        let r_cl = max(v.rcutlo * taper(p.lf_atten / 10.0, v.k_lc), tiny);
        let r_bl = max(v.rboostlo * taper(p.lf_boost / 10.0, v.k_lb), tiny);
        self.g_in = 1.0 / r_in;
        self.g_c[0] = 2.0 * cr / t;
        self.g_l = t / (2.0 * lr);
        self.g_c[2] = 2.0 * v.chc[ai] / t;
        self.g_c[3] = 2.0 * v.c1[li] / t;
        self.g_c[4] = 2.0 * v.c2[li] / t;
        let mut y = [[0.0f64; N]; N];
        let mut stamp = |a: i32, bb: i32, g: f64| {
            if a >= 0 {
                y[a as usize][a as usize] += g;
            }
            if bb >= 0 {
                y[bb as usize][bb as usize] += g;
            }
            if a >= 0 && bb >= 0 {
                y[a as usize][bb as usize] -= g;
                y[bb as usize][a as usize] -= g;
            }
        };
        let (gc0, gl, gc2, gc3, gc4) = (self.g_c[0], self.g_l, self.g_c[2], self.g_c[3], self.g_c[4]);
        let n = |x: usize| x as i32;
        stamp(n(N1), -1, self.g_in);
        stamp(n(N1), n(NA), 1.0 / r_hb);
        stamp(n(N1), n(R1), gc0);
        stamp(n(R1), n(R2), gl);
        stamp(n(R2), n(NA), 1.0 / r_arm);
        stamp(n(NA), n(NE), 1.0 / r_ch1);
        stamp(n(NE), n(NB), 1.0 / r_ch2);
        stamp(n(NE), n(NB), gc2);
        stamp(n(NA), n(NC), 1.0 / r_cl);
        stamp(n(NA), n(NC), gc3);
        stamp(n(NC), n(ND), 1.0 / v.r2);
        stamp(n(ND), n(NB), 1.0 / v.r3);
        stamp(n(NB), -1, 1.0 / r_bl);
        stamp(n(NB), -1, gc4);
        self.invert(&y);
        self.makeup = db_to_lin(v.makeup_db);
        self.out_gain = db_to_lin(p.output_db);
        let fs4 = 4.0 * self.sr;
        self.lp_a = 1.0 - (-2.0 * K_PI * v.lp_hz / fs4).exp();
        self.hp_a = 1.0 / (1.0 + 2.0 * K_PI * v.hp_hz / fs4);
        self.flux_a = 1.0 - (-2.0 * K_PI * v.flux_hz / fs4).exp();
        let re_tube = self.cfg_key[0] != v.pp_drive || self.cfg_key[1] != v.pp_imb || self.cfg_key[2] != fs4;
        self.cfg_key = [v.pp_drive, v.pp_imb, fs4];
        for c in self.ch.iter_mut() {
            if re_tube {
                c.pp.a.drive = v.pp_drive;
                c.pp.imbalance = v.pp_imb;
                c.pp.configure(fs4);
            }
            c.hy.fc = v.flux_hz;
            c.hy.k3 = v.xf3;
            c.hy.k2 = v.xf2;
            c.hy.ke = v.xfe;
            c.hy.k4 = v.xf4;
            c.hy.prepare(fs4);
        }
    }

    fn invert(&mut self, a: &[[f64; N]; N]) {
        let mut m = [[0.0f64; 2 * N]; N];
        for r in 0..N {
            for k in 0..N {
                m[r][k] = a[r][k];
                m[r][N + k] = if r == k { 1.0 } else { 0.0 };
            }
        }
        for col in 0..N {
            let mut piv = col;
            for r in col + 1..N {
                if m[r][col].abs() > m[piv][col].abs() {
                    piv = r;
                }
            }
            m.swap(col, piv);
            let d = m[col][col];
            for k in 0..2 * N {
                m[col][k] /= d;
            }
            for r in 0..N {
                if r != col {
                    let f = m[r][col];
                    for k in 0..2 * N {
                        m[r][k] -= f * m[col][k];
                    }
                }
            }
        }
        for r in 0..N {
            for k in 0..N {
                self.yinv[r][k] = m[r][N + k];
            }
        }
    }

    /// Fit variable by its tools/models.h name (voicing files).
    pub fn set_var(&mut self, name: &str, x: f64) -> bool {
        let v = &mut self.v;
        let f: &mut f64 = match name {
            "ppDrive" => &mut v.pp_drive,
            "ppImb" => &mut v.pp_imb,
            "xf2" => &mut v.xf2,
            "xf3" => &mut v.xf3,
            "xfe" => &mut v.xfe,
            "xf4" => &mut v.xf4,
            "hpHz" => &mut v.hp_hz,
            "fluxHz" => &mut v.flux_hz,
            "makeupDb" => &mut v.makeup_db,
            "lpHz" => &mut v.lp_hz,
            _ => return false,
        };
        *f = x;
        true
    }

    /// Spec knob by its tools/models.h name.
    pub fn set_knob(&mut self, name: &str, x: f64) -> bool {
        let p = &mut self.p;
        match name {
            "lf" => p.lf_hz = x,
            "lfboost" => p.lf_boost = x,
            "lfatten" => p.lf_atten = x,
            "hf" => p.hf_khz = x,
            "hfboost" => p.hf_boost = x,
            "hfq" => p.hf_bandwidth = x,
            "hfattenf" => p.hf_atten_khz = x,
            "hfatten" => p.hf_atten = x,
            "output" => p.output_db = x,
            _ => return false,
        }
        true
    }
}
