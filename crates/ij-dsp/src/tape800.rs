//! "Tape 800": 24-track tape machine (repro path, auto calibration on), voiced against reference renders
//! (port of ij_tape800.h). Input gain -> subsonic HPF -> record flux EQ -> 4x oversampled memoryless tape
//! curve (own 297-tap FIR) -> inverse flux EQ -> repro calibration EQ -> LF all-pass -> output gain.

use crate::common::{db_to_lin, kaiser_sinc, max, min, Biquad, OnePole, K_PI};
use crate::tables::tape800_curves as tc;
use crate::tables::tape800_eq as teq;
use crate::tables::tape800_voicing as tv;

/// 4x polyphase FIR oversampler for the tape curve (sharper than common::Oversampler4x).
/// Latency (K_TAPS - 1) / 4 = 74 base samples. Mirrored delay lines (contiguous reads).
#[derive(Clone, Debug)]
pub struct Tape800Os {
    pub h: [f64; Self::K_TAPS],
    xin: [f64; 2 * Self::K_PHASE_LEN],
    xpos: usize,
    win: [f64; 2 * Self::K_TAPS],
    wpos: usize,
}

impl Default for Tape800Os {
    fn default() -> Self {
        Self { h: [0.0; Self::K_TAPS], xin: [0.0; 2 * Self::K_PHASE_LEN], xpos: 0, win: [0.0; 2 * Self::K_TAPS], wpos: 0 }
    }
}

impl Tape800Os {
    pub const K_TAPS: usize = 297;
    pub const K_PHASE_LEN: usize = (Self::K_TAPS + 3) / 4;
    pub const fn latency() -> usize {
        (Self::K_TAPS - 1) / 4
    }
    pub fn prepare(&mut self) {
        kaiser_sinc(&mut self.h, 8.0, 40);
        self.reset();
    }
    pub fn reset(&mut self) {
        self.xin = [0.0; 2 * Self::K_PHASE_LEN];
        self.win = [0.0; 2 * Self::K_TAPS];
        self.xpos = 0;
        self.wpos = 0;
    }
    #[inline]
    pub fn up(&mut self, x: f64, o: &mut [f64; 4]) {
        const PL: usize = Tape800Os::K_PHASE_LEN;
        self.xpos = if self.xpos == 0 { PL - 1 } else { self.xpos - 1 };
        self.xin[self.xpos] = x;
        self.xin[self.xpos + PL] = x;
        let d = &self.xin[self.xpos..];
        for p in 0..4 {
            let mut acc = 0.0;
            let mut j = 0;
            while 4 * j + p < Self::K_TAPS {
                acc += self.h[4 * j + p] * d[j];
                j += 1;
            }
            o[p] = 4.0 * acc;
        }
    }
    #[inline]
    pub fn down(&mut self, inp: &[f64; 4]) -> f64 {
        const T: usize = Tape800Os::K_TAPS;
        for &x in inp.iter() {
            self.wpos = if self.wpos == 0 { T - 1 } else { self.wpos - 1 };
            self.win[self.wpos] = x;
            self.win[self.wpos + T] = x;
        }
        let d = &self.win[self.wpos..self.wpos + T];
        let mut acc = 0.0;
        for k in 0..T {
            acc += self.h[k] * d[k];
        }
        acc
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tape800Params {
    pub input_db: f64,
    pub output_db: f64,
    /// 7.5, 15, 30
    pub ips: f64,
    /// 250, 456, 900, 9 (GP9)
    pub tape: i32,
    /// 3, 6, 7.5, 9
    pub cal_db: f64,
    /// Emphasis EQ: false NAB, true CCIR (30 ips is always AES)
    pub ccir: bool,
}

impl Default for Tape800Params {
    fn default() -> Self {
        Self { input_db: 0.0, output_db: 0.0, ips: 15.0, tape: 456, cal_db: 6.0, ccir: false }
    }
}

/// Fit variables by index; names, bounds and defaults in `tables::tape800_voicing`
/// (layout: [speed: lfF lfG l2F l2G tN tC] x3, [speed x tape: r1F r1G r2F r2G drv e lT] x12, outTrim, apF, e2, hpF).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tape800Voicing {
    pub x: [f64; tv::K_VARS],
}

impl Default for Tape800Voicing {
    fn default() -> Self {
        Self { x: tv::VAR_DEF }
    }
}

const K_PER_SPEED: usize = 6;
const K_PER_COMBO: usize = 7;
const K_VARS: usize = tv::K_VARS;
const K_MAX_EQ: usize = 10;
const K_MAX_PRE: usize = 5;
const K_KNOTS: usize = tc::K_KNOTS;

#[derive(Clone, Debug, Default)]
struct Chan {
    os: Tape800Os,
    pre: [OnePole; K_MAX_PRE],
    post: [OnePole; K_MAX_PRE],
    ap: OnePole,
    hp: OnePole,
    eq: [Biquad; K_MAX_EQ],
}

#[derive(Clone, Debug)]
pub struct Tape800 {
    pub p: Tape800Params,
    pub v: Tape800Voicing,
    /// false = exact bypass and zero latency (C++ `Params::enabled`, knob "enabled")
    pub enabled: bool,
    /// analysis knob (set_knob "flateq"): skip the repro calibration EQ
    pub flat_eq: bool,
    sr: f64,
    ch: [Chan; 2],
    linked: bool,
    n_eq: usize,
    n_pre: usize,
    curve: usize,
    tan_: [f64; K_KNOTS],
    r0: f64,
    ln_r0: f64,
    inv_ds: f64,
    drive: f64,
    asym: f64,
    asym2: f64,
    g_in: f64,
    g_out: f64,
    eq_gain: f64,
}

impl Default for Tape800 {
    fn default() -> Self {
        Self {
            p: Tape800Params::default(),
            v: Tape800Voicing::default(),
            enabled: true,
            flat_eq: false,
            sr: 44100.0,
            ch: [Chan::default(), Chan::default()],
            linked: true,
            n_eq: 0,
            n_pre: 0,
            curve: 5,
            tan_: [0.0; K_KNOTS],
            r0: 0.01,
            ln_r0: 0.0,
            inv_ds: 1.0,
            drive: 1.0,
            asym: 0.0,
            asym2: 0.0,
            g_in: 1.0,
            g_out: 1.0,
            eq_gain: 1.0,
        }
    }
}

impl Tape800 {
    pub fn speed_idx(ips: f64) -> usize {
        if ips < 10.0 { 0 } else if ips < 22.0 { 1 } else { 2 }
    }
    pub fn tape_idx(t: i32) -> usize {
        if t == 250 { 0 } else if t == 900 { 2 } else if t == 9 || t == 99 { 3 } else { 1 }
    }

    pub fn prepare(&mut self, sample_rate: f64) {
        self.sr = sample_rate;
        for c in self.ch.iter_mut() {
            c.os.prepare();
        }
        let p = self.p;
        self.set_params(p);
        self.reset();
    }
    pub fn reset(&mut self) {
        for c in self.ch.iter_mut() {
            c.os.reset();
        }
        self.reset_filters();
        self.linked = true;
    }
    /// The EQ and filter states only (the oversampler keeps running).
    fn reset_filters(&mut self) {
        for c in self.ch.iter_mut() {
            for f in c.pre.iter_mut() {
                f.reset();
            }
            for f in c.post.iter_mut() {
                f.reset();
            }
            for b in c.eq.iter_mut() {
                b.reset();
            }
            c.ap.reset();
            c.hp.reset();
        }
    }
    pub fn latency(&self) -> usize {
        if self.enabled { Tape800Os::latency() } else { 0 }
    }
    /// Tape has no gain reduction: always NaN.
    pub fn gr_db(&self) -> f32 {
        f32::NAN
    }

    pub fn set_params(&mut self, np: Tape800Params) {
        // A different machine setup (speed, tape, emphasis) has different record and repro EQs, and the
        // record EQ's exact inverse sits after the tape curve: states kept from the old setup no longer
        // match the new filters and the mismatch is amplified without bound (+43 dB from switching the
        // tape type alone, +77 dBFS in the stress test). Such a change starts the filters from silence.
        let old = self.p;
        let rewire = Self::speed_idx(old.ips) != Self::speed_idx(np.ips)
            || Self::tape_idx(old.tape) != Self::tape_idx(np.tape)
            || (old.ccir && Self::speed_idx(old.ips) < 2) != (np.ccir && Self::speed_idx(np.ips) < 2);
        self.p = np;
        let p = self.p;
        let sr = self.sr;
        let s = Self::speed_idx(p.ips);
        let t = Self::tape_idx(p.tape);
        let ccir = p.ccir && s < 2;
        let x = self.v.x;
        let sv = &x[s * K_PER_SPEED..];
        let cv = &x[3 * K_PER_SPEED + (s * 4 + t) * K_PER_COMBO..];
        self.g_in = db_to_lin(p.input_db);
        self.g_out = db_to_lin(p.output_db + x[K_VARS - 4]);
        self.asym2 = x[K_VARS - 2];
        for c in self.ch.iter_mut() {
            let z = c.hp.z;
            c.hp.highpass(x[K_VARS - 1], sr);
            c.hp.z = z;
        }
        {
            let a = 2.0 * K_PI * x[K_VARS - 3];
            for c in self.ch.iter_mut() {
                let z = c.ap.z;
                c.ap.set_analog(-a, 1.0, a, 1.0, sr, x[K_VARS - 3]);
                c.ap.z = z;
            }
        }
        self.drive = db_to_lin(p.cal_db - 6.0 + cv[4]);
        self.asym = cv[5];
        self.curve = s * 4 + t;
        let curve = &tc::K_L[self.curve];
        self.r0 = db_to_lin(tc::K_S0_DB);
        self.ln_r0 = self.r0.ln();
        self.inv_ds = 1.0 / (tc::K_DS_DB / 20.0 * 10.0f64.ln());
        let kk = K_KNOTS;
        let ds = tc::K_DS_DB / 20.0 * 10.0f64.ln();
        for k in 0..kk {
            self.tan_[k] = if k == 0 {
                curve[0]
            } else if k == kk - 1 {
                max(-1.0, (curve[kk - 1] - curve[kk - 2]) / ds)
            } else {
                (curve[k + 1] - curve[k - 1]) / (2.0 * ds)
            };
        }
        // record flux EQ (pre) and its exact inverse (post)
        self.n_pre = 0;
        let add_pre = |this: &mut Self, b0: f64, b1: f64, a0: f64, a1: f64, fw: f64| {
            let n = this.n_pre;
            for c in this.ch.iter_mut() {
                let z = c.pre[n].z;
                let zp = c.post[n].z;
                c.pre[n].set_analog(b0, b1, a0, a1, sr, fw);
                c.pre[n].z = z;
                c.post[n].set_analog(a0, a1, b0, b1, sr, fw);
                c.post[n].z = zp;
            }
            this.n_pre += 1;
        };
        if s < 2 && !ccir {
            for i in 0..2 {
                let f1 = sv[2 * i];
                let g = db_to_lin(sv[2 * i + 1] + if i != 0 { cv[6] } else { 0.0 });
                let w1 = 2.0 * K_PI * f1;
                add_pre(self, w1, 1.0, w1 / g, 1.0, f1);
            }
        }
        {
            let tau = if s == 2 { 17.5e-6 } else { 1e-6 * if ccir { sv[5] } else { sv[4] } };
            add_pre(self, 1.0, 0.0, 1.0, tau, min(1.0 / (2.0 * K_PI * tau), 0.45 * sr));
        }
        for i in 0..2 {
            let fc = min(cv[2 * i], 0.45 * sr);
            let g = db_to_lin(cv[2 * i + 1]);
            let wz = 2.0 * K_PI * fc / g.sqrt();
            let wp = 2.0 * K_PI * fc * g.sqrt();
            add_pre(self, 1.0, 1.0 / wz, 1.0, 1.0 / wp, fc);
        }
        // repro calibration EQ
        let combo = teq::combo_index(s as i32, t as i32, ccir);
        self.n_eq = 0;
        self.eq_gain = 1.0;
        if !self.flat_eq {
            let cs = &teq::K_COMBO[combo];
            let mut i = 0;
            while i < teq::K_SECTIONS && i < K_MAX_EQ {
                let q = cs.sec[i];
                i += 1;
                if q.ty == 0 {
                    continue;
                }
                let mut b = Biquad::default();
                let f = min(q.f, 0.45 * sr);
                match q.ty {
                    1 => b.peak(f, q.q, q.g, sr),
                    2 => b.highpass(f, q.q, sr),
                    3 => b.lowpass(f, q.q, sr),
                    4 => b.low_shelf(f, q.q, q.g, sr),
                    5 => b.high_shelf(f, q.q, q.g, sr),
                    _ => continue,
                }
                let ne = self.n_eq;
                for c in self.ch.iter_mut() {
                    b.z1 = c.eq[ne].z1;
                    b.z2 = c.eq[ne].z2;
                    c.eq[ne] = b;
                }
                self.n_eq += 1;
            }
            self.eq_gain = db_to_lin(cs.gain_db);
        }
        if rewire {
            self.reset_filters();
        }
    }

    pub fn process(&mut self, l: &mut [f32], r: &mut [f32]) {
        if !self.enabled {
            return;
        }
        crate::common::scrub(l, r);
        let n = l.len().min(r.len());
        let (l, r) = (&mut l[..n], &mut r[..n]);
        if self.linked {
            // identical channels share one state until they first differ (exact, saves half the work)
            if l.iter().zip(r.iter()).any(|(a, b)| a != b) {
                self.linked = false;
                let (a, b) = self.ch.split_at_mut(1);
                b[0].clone_from(&a[0]);
            }
        }
        self.process_channel(0, l);
        if self.linked {
            r.copy_from_slice(l);
        } else {
            self.process_channel(1, r);
        }
    }

    /// tape transfer curve; u in flux units (1 = the curve's 0 dB point at Cal +6)
    #[inline]
    pub fn tape_curve(&self, u: f64) -> f64 {
        let curve = &tc::K_L[self.curve];
        let vv = u * self.drive;
        let w = vv + self.asym * vv * vv / (1.0 + vv * vv * (1.0 / 16.0));
        let r = w.abs();
        let lg;
        if r < self.r0 {
            lg = curve[0] * r / self.r0;
        } else {
            let kk = K_KNOTS;
            let s = (r.ln() - self.ln_r0) * self.inv_ds;
            if s >= (kk - 1) as f64 {
                lg = curve[kk - 1] + self.tan_[kk - 1] * (s - (kk - 1) as f64) / self.inv_ds;
            } else {
                let k = s as i32 as usize;
                let x = s - k as f64;
                let x2 = x * x;
                let x3 = x2 * x;
                let ds = 1.0 / self.inv_ds;
                lg = (2.0 * x3 - 3.0 * x2 + 1.0) * curve[k] + (x3 - 2.0 * x2 + x) * ds * self.tan_[k] + (-2.0 * x3 + 3.0 * x2) * curve[k + 1]
                    + (x3 - x2) * ds * self.tan_[k + 1];
            }
        }
        let y = w * lg.exp();
        (y + self.asym2 * y * y) / self.drive
    }

    fn process_channel(&mut self, ci: usize, x: &mut [f32]) {
        let mut up = [0.0; 4];
        let (n_pre, n_eq, g_in) = (self.n_pre, self.n_eq, self.g_in);
        let (eq_gain, g_out) = (self.eq_gain, self.g_out);
        for xi in x.iter_mut() {
            let mut s = self.ch[ci].hp.process(*xi as f64 * g_in);
            for k in 0..n_pre {
                s = self.ch[ci].pre[k].process(s);
            }
            self.ch[ci].os.up(s, &mut up);
            for u in up.iter_mut() {
                *u = self.tape_curve(*u);
            }
            let c = &mut self.ch[ci];
            s = c.os.down(&up);
            for k in (0..n_pre).rev() {
                s = c.post[k].process(s);
            }
            for k in 0..n_eq {
                s = c.eq[k].process(s);
            }
            s = c.ap.process(s);
            *xi = (s * eq_gain * g_out) as f32;
        }
    }

    // ---- tool interface (models.h): knobs by name, fit variables by name / index ----
    pub fn set_knob(&mut self, k: &str, val: f64) -> bool {
        match k {
            "input" => self.p.input_db = val,
            "output" => self.p.output_db = val,
            "ips" => self.p.ips = val,
            "tape" => self.p.tape = val as i32,
            "cal" => self.p.cal_db = val,
            "ccir" => self.p.ccir = val > 0.5,
            "enabled" => self.enabled = val > 0.5,
            "flateq" => self.flat_eq = val > 0.5,
            _ => return false,
        }
        true
    }
    pub fn set_var(&mut self, name: &str, x: f64) -> bool {
        match tv::VAR_NAME.iter().position(|&n| n == name) {
            Some(i) => {
                self.v.x[i] = x;
                true
            }
            None => false,
        }
    }
    pub fn fit_var_count() -> usize {
        K_VARS
    }
    pub fn fit_var_name(i: usize) -> &'static str {
        tv::VAR_NAME[i]
    }
    pub fn fit_var_lo(i: usize) -> f64 {
        tv::VAR_LO[i]
    }
    pub fn fit_var_hi(i: usize) -> f64 {
        tv::VAR_HI[i]
    }
}
