//! Bench: the Topology Audio window layout (topology-brand/ui/BENCH.md). Header, one display well
//! split into panes, one ruled control strip, a status line. Plugins name their panes and put
//! controls in the strip; everything is drawn here so every window looks the same.
//!
//! What the panes show is measured, never decorative: [`probe`] runs a copy of the model on a
//! worker thread (never the audio thread) whenever the settings change.
use crate::theme::*;
use crate::widgets::{mark, spaced};
use nih_plug_egui::egui::{self, pos2, vec2, Align2, Color32, CornerRadius, FontId, Mesh, Pos2, Rect, Shape, Stroke, Ui};
use std::collections::VecDeque;
use std::sync::mpsc;

pub const HEADER_H: f32 = 52.0;
pub const STATUS_H: f32 = 28.0;
pub const MARGIN: f32 = 20.0;
/// Default height of the display well.
pub const DISPLAY_H: f32 = 268.0;
/// Seconds of gain-reduction history shown.
pub const HISTORY_S: f64 = 5.0;

/// Curves measured from a copy of the model with the current settings.
#[derive(Clone, Default, Debug)]
pub struct Analysis {
    /// static transfer curve: (input dBFS, output dBFS), ascending input
    pub transfer: Vec<[f32; 2]>,
    /// frequency response: (Hz, dB)
    pub response: Vec<[f32; 2]>,
    /// parts of the response drawn dashed under it (for example LF boost alone)
    pub components: Vec<Vec<[f32; 2]>>,
    /// harmonics 2.. of a probe tone, dB relative to the fundamental
    pub harmonics: Vec<f32>,
}

/// A frequency the response pane marks with a dashed line and a label.
#[derive(Clone, Debug)]
pub struct Marker {
    pub hz: f32,
    pub label: String,
    /// inactive markers are drawn faint (a band whose gain is at zero)
    pub active: bool,
}

/// One pane of the display well, left to right.
#[derive(Clone, Debug)]
pub enum Pane {
    /// Transfer curve with the operating point. `tag` is shown top right (the ratio).
    Transfer { tag: String },
    /// Gain reduction over the last five seconds with the current value and the peak.
    GrHistory,
    /// Frequency response, 20 Hz to 20 kHz, plus or minus `range_db`.
    Response { markers: Vec<Marker>, range_db: f32, legend: Option<String> },
    /// Harmonic spectrum of a 1 kHz probe tone.
    Harmonics { caption: String },
    /// Input and output level meters.
    Levels,
}

/// Live values for one editor frame.
pub struct Frame<'a> {
    pub inp: f32,
    pub out: f32,
    /// current gain reduction, dB (positive), NaN without dynamics
    pub gr: f32,
    pub history: &'a VecDeque<(f64, f32)>,
    pub now: f64,
    pub analysis: &'a Analysis,
}

// ---------- measurement worker ----------

/// Runs `analyze` on a worker thread whenever the settings change; the editor reads the newest result.
pub struct Prober<D: Send + 'static> {
    tx: mpsc::Sender<(D, f32)>,
    rx: std::sync::Mutex<mpsc::Receiver<Analysis>>,
    last: Option<(D, f32)>,
    pub analysis: Analysis,
}

impl<D: Copy + PartialEq + Send + 'static> Prober<D> {
    pub fn new(analyze: fn(&D, f32) -> Analysis) -> Self {
        let (tx, jobs) = mpsc::channel::<(D, f32)>();
        let (done, rx) = mpsc::channel();
        // the worker ends when the last sender is dropped, but nobody waits for it
        ij_link::pin_module();
        let _ = std::thread::Builder::new().name("topology-probe".into()).spawn(move || {
            while let Ok(mut job) = jobs.recv() {
                // a knob being dragged queues a job per frame: only the newest matters
                while let Ok(newer) = jobs.try_recv() {
                    job = newer;
                }
                if done.send(analyze(&job.0, job.1)).is_err() {
                    break;
                }
            }
        });
        Self { tx, rx: std::sync::Mutex::new(rx), last: None, analysis: Analysis::default() }
    }

    /// Call every frame with the settings in effect.
    pub fn update(&mut self, settings: D, sample_rate: f32) {
        if self.last != Some((settings, sample_rate)) {
            self.last = Some((settings, sample_rate));
            let _ = self.tx.send((settings, sample_rate));
        }
        if let Ok(rx) = self.rx.lock() {
            while let Ok(a) = rx.try_recv() {
                self.analysis = a;
            }
        }
    }
}

/// Measurements of a model, given a closure that runs it over a stereo block. Used from
/// `analyze` functions, which run on the probe thread.
pub mod probe {
    use std::f32::consts::TAU;

    fn goertzel(x: &[f32], w: f32) -> f32 {
        let c = 2.0 * w.cos();
        let (mut s1, mut s2) = (0.0f64, 0.0f64);
        for &v in x {
            let s0 = v as f64 + c as f64 * s1 - s2;
            s2 = s1;
            s1 = s0;
        }
        ((s1 * s1 + s2 * s2 - c as f64 * s1 * s2).max(0.0)).sqrt() as f32
    }

    /// Static transfer curve: a 1 kHz sine stepped from -60 to 0 dBFS in 3 dB steps. Each step
    /// runs `settle_s` seconds and its last 20 ms are measured. Levels are sine peaks in dBFS.
    pub fn transfer(sr: f32, settle_s: f32, mut run: impl FnMut(&mut [f32], &mut [f32])) -> Vec<[f32; 2]> {
        let step = ((sr * settle_s) as usize).max(64);
        let tail = ((sr * 0.02) as usize).clamp(16, step);
        let (mut l, mut r) = (vec![0f32; step], vec![0f32; step]);
        let w = TAU * 1000.0 / sr;
        let mut ph = 0f32;
        let mut out = Vec::with_capacity(21);
        for k in 0..=20 {
            let db = -60.0 + 3.0 * k as f32;
            let a = 10f32.powf(db / 20.0);
            for i in 0..step {
                let s = a * ph.sin();
                ph += w;
                if ph > TAU {
                    ph -= TAU;
                }
                l[i] = s;
                r[i] = s;
            }
            run(&mut l, &mut r);
            let ms = l[step - tail..].iter().map(|x| x * x).sum::<f32>() / tail as f32;
            out.push([db, if ms > 1e-13 { 10.0 * (2.0 * ms).log10() } else { -130.0 }]);
        }
        out
    }

    /// Small-signal frequency response from an impulse, at `points` log-spaced frequencies
    /// between 20 Hz and 20 kHz (or just under Nyquist).
    pub fn response(sr: f32, points: usize, mut run: impl FnMut(&mut [f32], &mut [f32])) -> Vec<[f32; 2]> {
        // a second of response: long enough for low resonances (a tape head bump) to settle
        let n = (sr as usize).max(8192);
        let amp = 0.05f32;
        let (mut l, mut r) = (vec![0f32; n], vec![0f32; n]);
        // let the model reach rest first (DC servos, bias), then the impulse
        run(&mut l, &mut r);
        l.iter_mut().chain(r.iter_mut()).for_each(|x| *x = 0.0);
        l[0] = amp;
        r[0] = amp;
        run(&mut l, &mut r);
        let top = 20_000f32.min(sr * 0.49);
        (0..points)
            .map(|i| {
                let hz = 20.0 * (top / 20.0).powf(i as f32 / (points - 1).max(1) as f32);
                let m = goertzel(&l, TAU * hz / sr) / amp;
                [hz, if m > 1e-7 { 20.0 * m.log10() } else { -140.0 }]
            })
            .collect()
    }

    /// Harmonics 2..=`upto` of a 1 kHz sine at `level_db` dBFS, in dB relative to the fundamental.
    pub fn harmonics(sr: f32, level_db: f32, upto: usize, mut run: impl FnMut(&mut [f32], &mut [f32])) -> Vec<f32> {
        let n = (sr * 0.4) as usize;
        let win = ((sr * 0.1) as usize).min(n);
        let a = 10f32.powf(level_db / 20.0);
        let w = TAU * 1000.0 / sr;
        let mut l: Vec<f32> = (0..n).map(|i| a * (w * i as f32).sin()).collect();
        let mut r = l.clone();
        run(&mut l, &mut r);
        let x = &l[n - win..];
        let f1 = goertzel(x, w).max(1e-12);
        (2..=upto)
            .map(|k| {
                let wk = w * k as f32;
                if wk >= std::f32::consts::PI {
                    return -160.0;
                }
                let m = goertzel(x, wk) / f1;
                if m > 1e-8 { 20.0 * m.log10() } else { -160.0 }
            })
            .collect()
    }
}

// ---------- painting helpers ----------

fn alpha(c: Color32, a: u8) -> Color32 {
    tint(c, a)
}

fn ax_font() -> FontId {
    num_font(9.0)
}

fn label(ui: &Ui, pos: Pos2, s: &str) {
    let g = spaced(ui, &s.to_uppercase(), label_font(), MUTED, 0.1);
    ui.painter().galley(pos, g, MUTED);
}

fn dashed(p: &egui::Painter, a: Pos2, b: Pos2, col: Color32, w: f32, dash: f32, gap: f32) {
    p.extend(Shape::dashed_line(&[a, b], Stroke::new(w, col), dash, gap));
}

/// Flat fill between a curve and a horizontal base line.
fn fill(p: &egui::Painter, pts: &[Pos2], base_y: f32, col: Color32) {
    if pts.len() < 2 {
        return;
    }
    let mut m = Mesh::default();
    for q in pts {
        m.colored_vertex(*q, col);
        m.colored_vertex(pos2(q.x, base_y), col);
    }
    for i in 0..pts.len() as u32 - 1 {
        let k = i * 2;
        m.add_triangle(k, k + 1, k + 2);
        m.add_triangle(k + 1, k + 3, k + 2);
    }
    p.add(Shape::mesh(m));
}

fn db_text(v: f32) -> String {
    minus(&format!("{v:.1}"))
}

/// Linear mapping of a plot.
struct Plot {
    r: Rect,
    x: (f32, f32),
    y: (f32, f32),
    logx: bool,
}
impl Plot {
    fn px(&self, v: f32) -> f32 {
        let t = if self.logx { (v.max(1e-3) / self.x.0).ln() / (self.x.1 / self.x.0).ln() } else { (v - self.x.0) / (self.x.1 - self.x.0) };
        self.r.left() + t * self.r.width()
    }
    fn py(&self, v: f32) -> f32 {
        self.r.bottom() - (v - self.y.0) / (self.y.1 - self.y.0) * self.r.height()
    }
    fn pt(&self, q: [f32; 2]) -> Pos2 {
        pos2(self.px(q[0]), self.py(q[1]).clamp(self.r.top(), self.r.bottom()))
    }
    fn frame(&self, p: &egui::Painter) {
        p.rect_stroke(self.r, CornerRadius::ZERO, Stroke::new(1.0_f32, EDGE), egui::StrokeKind::Inside);
    }
}

// ---------- panes ----------

const PAD_X: f32 = 14.0;
const PAD_Y: f32 = 12.0;

fn pane_transfer(ui: &Ui, r: Rect, f: &Frame, tag: &str, acc: Color32) {
    let p = ui.painter_at(r);
    label(ui, pos2(r.left() + PAD_X, r.top() + PAD_Y + 2.0), "Transfer · in / out dB");
    p.text(pos2(r.right() - PAD_X, r.top() + PAD_Y + 8.0), Align2::RIGHT_CENTER, tag, num_font(11.0), TEXT);
    let side = (r.width() - 2.0 * PAD_X - 34.0).min(r.height() - 2.0 * PAD_Y - 22.0 - 18.0);
    let pr = Rect::from_min_size(pos2(r.left() + PAD_X + 30.0, r.top() + PAD_Y + 26.0), vec2(side, side));
    let pl = Plot { r: pr, x: (-60.0, 0.0), y: (-60.0, 0.0), logx: false };
    for db in [-40.0, -20.0] {
        p.vline(pl.px(db), pr.y_range(), Stroke::new(1.0_f32, GRID));
        p.hline(pr.x_range(), pl.py(db), Stroke::new(1.0_f32, GRID));
    }
    pl.frame(&p);
    dashed(&p, pr.left_bottom(), pr.right_top(), FAINT, 1.0, 3.0, 4.0);
    for db in [0.0, -20.0, -40.0, -60.0] {
        let t = minus(&format!("{db:.0}"));
        p.text(pos2(pr.left() - 5.0, pl.py(db)), Align2::RIGHT_CENTER, &t, ax_font(), MUTED);
        let al = if db == 0.0 { Align2::RIGHT_TOP } else if db == -60.0 { Align2::LEFT_TOP } else { Align2::CENTER_TOP };
        p.text(pos2(pl.px(db), pr.bottom() + 5.0), al, &t, ax_font(), MUTED);
    }
    let curve = &f.analysis.transfer;
    if curve.len() >= 2 {
        let pts: Vec<Pos2> = curve.iter().map(|q| pl.pt(*q)).collect();
        p.add(Shape::line(pts, Stroke::new(2.0_f32, acc)));
        // operating point: the input level now, on the measured curve
        if f.inp > -60.0 {
            let x = f.inp.min(0.0);
            let i = curve.iter().position(|q| q[0] >= x).unwrap_or(curve.len() - 1).max(1);
            let (a, b) = (curve[i - 1], curve[i]);
            let t = ((x - a[0]) / (b[0] - a[0]).max(1e-6)).clamp(0.0, 1.0);
            let y = a[1] + (b[1] - a[1]) * t;
            let q = pl.pt([x, y]);
            dashed(&p, pos2(q.x, pr.bottom()), q, ANALYSIS, 1.0, 2.0, 3.0);
            dashed(&p, pos2(pr.left(), q.y), q, ANALYSIS, 1.0, 2.0, 3.0);
            p.circle_filled(q, 4.0, BG);
            p.circle_stroke(q, 4.0, Stroke::new(1.5_f32, TEXT));
            let t = format!("{} \u{2192} {}", db_text(x), db_text(y));
            p.text(pos2(pr.right() - 5.0, pr.bottom() - 6.0), Align2::RIGHT_BOTTOM, t, ax_font(), TEXT);
        }
    }
}

fn pane_history(ui: &Ui, r: Rect, f: &Frame, acc: Color32) {
    let p = ui.painter_at(r);
    label(ui, pos2(r.left() + PAD_X, r.top() + PAD_Y + 14.0), "Gain reduction");
    p.text(pos2(r.left() + PAD_X + 122.0, r.top() + PAD_Y + 20.5), Align2::LEFT_CENTER, "5 s", num_font(10.0), MUTED);
    let peak = f.history.iter().map(|h| h.1).fold(0.0f32, f32::max);
    let now = if f.gr.is_nan() { 0.0 } else { f.gr };
    let big = p.text(pos2(r.right() - PAD_X - 20.0, r.top() + PAD_Y + 28.0), Align2::RIGHT_BOTTOM, db_text(-now.abs()).replace("\u{2212}0.0", "0.0"), FontId::new(24.0, mono_medium()), TEXT);
    p.text(pos2(r.right() - PAD_X, r.top() + PAD_Y + 25.0), Align2::RIGHT_BOTTOM, "dB", num_font(12.0), MUTED);
    p.text(pos2(big.left() - 14.0, r.top() + PAD_Y + 25.0), Align2::RIGHT_BOTTOM, format!("PEAK {}", db_text(-peak).replace("\u{2212}0.0", "0.0")), num_font(11.0), MUTED);

    let pr = Rect::from_min_max(pos2(r.left() + PAD_X + 36.0, r.top() + PAD_Y + 44.0), pos2(r.right() - PAD_X - 6.0, r.bottom() - PAD_Y - 18.0));
    let pl = Plot { r: pr, x: (-HISTORY_S as f32, 0.0), y: (-20.0, 0.0), logx: false };
    for db in [-5.0, -10.0, -15.0] {
        p.hline(pr.x_range(), pl.py(db), Stroke::new(1.0_f32, GRID));
    }
    for s in [-4.0, -3.0, -2.0, -1.0] {
        p.vline(pl.px(s), pr.y_range(), Stroke::new(1.0_f32, GRID));
    }
    pl.frame(&p);
    for db in [0.0, -5.0, -10.0, -15.0, -20.0] {
        p.text(pos2(pr.left() - 6.0, pl.py(db)), Align2::RIGHT_CENTER, minus(&format!("{db:.0}")), ax_font(), MUTED);
    }
    for s in 0..=5 {
        let v = -(s as f32);
        let (t, al) = match s {
            0 => ("0".to_string(), Align2::RIGHT_TOP),
            5 => ("\u{2212}5 s".to_string(), Align2::LEFT_TOP),
            _ => (minus(&format!("{v:.0}")), Align2::CENTER_TOP),
        };
        p.text(pos2(pl.px(v), pr.bottom() + 5.0), al, t, ax_font(), MUTED);
    }
    let pts: Vec<Pos2> = f.history.iter().map(|(t, g)| pl.pt([(*t - f.now) as f32, -g.min(20.0)])).filter(|q| q.x >= pr.left()).collect();
    if pts.len() >= 2 {
        fill(&p, &pts, pr.top(), alpha(acc, 33));
        p.add(Shape::line(pts.clone(), Stroke::new(1.5_f32, acc)));
        if peak > 0.05 {
            let y = pl.py(-peak.min(20.0));
            dashed(&p, pos2(pr.left(), y), pos2(pr.right(), y), WARNING, 1.0, 2.0, 4.0);
        }
        p.circle_filled(*pts.last().unwrap(), 3.0, TEXT);
    }
}

fn pane_response(ui: &Ui, r: Rect, f: &Frame, markers: &[Marker], range: f32, legend: Option<&str>, acc: Color32) {
    let p = ui.painter_at(r);
    let ty = r.top() + PAD_Y + 5.0;
    label(ui, pos2(r.left() + PAD_X, ty), "Frequency response · dB");
    let mut lx = r.left() + PAD_X + 196.0;
    p.hline(lx..=lx + 18.0, ty + 6.0, Stroke::new(2.0_f32, acc));
    label(ui, pos2(lx + 24.0, ty), "Total");
    if let Some(l) = legend {
        lx += 76.0;
        dashed(&p, pos2(lx, ty + 6.0), pos2(lx + 18.0, ty + 6.0), ANALYSIS, 1.2, 4.0, 3.0);
        label(ui, pos2(lx + 24.0, ty), l);
    }
    let pr = Rect::from_min_max(pos2(r.left() + PAD_X + 36.0, r.top() + PAD_Y + 30.0), pos2(r.right() - PAD_X - 8.0, r.bottom() - PAD_Y - 18.0));
    let pl = Plot { r: pr, x: (20.0, 20_000.0), y: (-range, range), logx: true };
    for hz in [30.0, 40.0, 50.0, 200.0, 300.0, 400.0, 500.0, 2000.0, 3000.0, 4000.0, 5000.0] {
        p.vline(pl.px(hz), pr.y_range(), Stroke::new(1.0_f32, GRID_MINOR));
    }
    for hz in [100.0, 1000.0, 10_000.0] {
        p.vline(pl.px(hz), pr.y_range(), Stroke::new(1.0_f32, GRID_MAJOR));
    }
    let half = range * 0.5;
    for db in [-half, half] {
        p.hline(pr.x_range(), pl.py(db), Stroke::new(1.0_f32, GRID_MAJOR));
    }
    p.hline(pr.x_range(), pl.py(0.0), Stroke::new(1.0_f32, EDGE));
    pl.frame(&p);
    for db in [range, half, 0.0, -half, -range] {
        let t = if db > 0.0 { format!("+{db:.0}") } else { minus(&format!("{db:.0}")) };
        p.text(pos2(pr.left() - 6.0, pl.py(db)), Align2::RIGHT_CENTER, t, ax_font(), MUTED);
    }
    for (hz, t) in [(20.0, "20"), (50.0, "50"), (100.0, "100"), (200.0, "200"), (500.0, "500"), (1000.0, "1k"), (2000.0, "2k"), (5000.0, "5k"), (10_000.0, "10k"), (20_000.0, "20k")] {
        let al = if hz == 20.0 { Align2::LEFT_TOP } else if hz == 20_000.0 { Align2::RIGHT_TOP } else { Align2::CENTER_TOP };
        p.text(pos2(pl.px(hz), pr.bottom() + 5.0), al, t, ax_font(), MUTED);
    }
    for c in &f.analysis.components {
        let pts: Vec<Pos2> = c.iter().map(|q| pl.pt(*q)).collect();
        p.extend(Shape::dashed_line(&pts, Stroke::new(1.2_f32, ANALYSIS), 4.0, 3.0));
    }
    let resp = &f.analysis.response;
    if resp.len() >= 2 {
        let pts: Vec<Pos2> = resp.iter().map(|q| pl.pt(*q)).collect();
        fill(&p, &pts, pl.py(0.0), alpha(acc, 31));
        p.add(Shape::line(pts, Stroke::new(2.0_f32, acc)));
        let (mut lo, mut hi) = (f32::MAX, f32::MIN);
        for q in resp {
            lo = lo.min(q[1]);
            hi = hi.max(q[1]);
        }
        let sign = |v: f32| if v > 0.0 { format!("+{v:.1}") } else { minus(&format!("{v:.1}")) };
        let right = p.text(pos2(r.right() - PAD_X, ty + 6.0), Align2::RIGHT_CENTER, format!("{} dB", sign(lo)), num_font(11.0), TEXT);
        let m = p.text(pos2(right.left() - 6.0, ty + 6.0), Align2::RIGHT_CENTER, "MIN", num_font(11.0), MUTED);
        let v = p.text(pos2(m.left() - 16.0, ty + 6.0), Align2::RIGHT_CENTER, format!("{} dB", sign(hi)), num_font(11.0), TEXT);
        p.text(pos2(v.left() - 6.0, ty + 6.0), Align2::RIGHT_CENTER, "MAX", num_font(11.0), MUTED);
        for (i, mk) in markers.iter().enumerate() {
            let x = pl.px(mk.hz);
            let col = if mk.active { alpha(TEXT, 140) } else { FAINT };
            dashed(&p, pos2(x, pr.top()), pos2(x, pr.bottom()), col, 1.0, 2.0, 3.0);
            // alternate sides so neighbouring labels do not collide
            let (dx, al) = if i % 2 == 0 { (5.0, Align2::LEFT_TOP) } else { (-5.0, Align2::RIGHT_TOP) };
            p.text(pos2(x + dx, pr.top() + 5.0), al, &mk.label, ax_font(), if mk.active { TEXT } else { MUTED });
            if mk.active {
                let j = resp.iter().position(|q| q[0] >= mk.hz).unwrap_or(resp.len() - 1);
                let q = pl.pt(resp[j]);
                p.circle_filled(pos2(x, q.y), 3.5, BG);
                p.circle_stroke(pos2(x, q.y), 3.5, Stroke::new(1.5_f32, TEXT));
            }
        }
    }
}

fn pane_harmonics(ui: &Ui, r: Rect, f: &Frame, caption: &str, acc: Color32) {
    let p = ui.painter_at(r);
    label(ui, pos2(r.left() + PAD_X, r.top() + PAD_Y + 5.0), "Harmonics · dBc");
    p.text(pos2(r.right() - PAD_X, r.top() + PAD_Y + 11.0), Align2::RIGHT_CENTER, caption, num_font(10.0), MUTED);
    let pr = Rect::from_min_max(pos2(r.left() + PAD_X + 36.0, r.top() + PAD_Y + 30.0), pos2(r.right() - PAD_X - 4.0, r.bottom() - PAD_Y - 18.0));
    let pl = Plot { r: pr, x: (0.0, 1.0), y: (-120.0, 0.0), logx: false };
    for db in [-30.0, -60.0, -90.0] {
        p.hline(pr.x_range(), pl.py(db), Stroke::new(1.0_f32, GRID));
    }
    pl.frame(&p);
    for db in [0.0, -30.0, -60.0, -90.0, -120.0] {
        p.text(pos2(pr.left() - 6.0, pl.py(db)), Align2::RIGHT_CENTER, minus(&format!("{db:.0}")), ax_font(), MUTED);
    }
    let n = f.analysis.harmonics.len().max(1);
    let slot = pr.width() / n as f32;
    for (i, db) in f.analysis.harmonics.iter().enumerate() {
        let x = pr.left() + slot * (i as f32 + 0.5);
        let top = pl.py(db.clamp(-120.0, 0.0));
        p.rect_filled(Rect::from_min_max(pos2(x - 4.0, top), pos2(x + 4.0, pr.bottom() - 1.0)), CornerRadius::ZERO, acc);
        p.text(pos2(x, pr.bottom() + 5.0), Align2::CENTER_TOP, format!("H{}", i + 2), ax_font(), MUTED);
    }
}

/// One vertical segment meter, 12 px wide, 0 to -60 dBFS over `y` (top, bottom).
fn meter_bar(p: &egui::Painter, x: f32, y: (f32, f32), db: f32, acc: Color32) {
    let (seg, gap) = (2.5, 1.5);
    let n = ((y.1 - y.0) / (seg + gap)).floor() as i32;
    let lit_to = y.1 - ((db + 60.0) / 60.0).clamp(0.0, 1.0) * (y.1 - y.0);
    for i in 0..n {
        let b = y.1 - i as f32 * (seg + gap);
        let on = b - seg >= lit_to - 0.01;
        let col = if !on { UNLIT } else if i == n - 1 { CRITICAL } else { acc };
        p.rect_filled(Rect::from_min_max(pos2(x - 6.0, b - seg), pos2(x + 6.0, b)), CornerRadius::ZERO, col);
    }
}

fn pane_levels(ui: &Ui, r: Rect, f: &Frame, acc: Color32) {
    let p = ui.painter_at(r);
    let g = spaced(ui, "LEVEL DBFS", label_font(), MUTED, 0.1);
    p.galley(pos2(r.center().x - g.size().x * 0.5, r.top() + PAD_Y + 2.0), g, MUTED);
    let y = (r.top() + PAD_Y + 32.0, r.bottom() - PAD_Y - 34.0);
    let (xi, xo, xc) = (r.center().x - 33.0, r.center().x + 33.0, r.center().x);
    meter_bar(&p, xi, y, f.inp, acc);
    meter_bar(&p, xo, y, f.out, acc);
    for k in 0..=5 {
        let db = -12.0 * k as f32;
        let yy = y.0 + (y.1 - y.0) * k as f32 / 5.0;
        p.hline(xi + 10.0..=xi + 15.0, yy, Stroke::new(1.0_f32, FAINT));
        p.hline(xo - 15.0..=xo - 10.0, yy, Stroke::new(1.0_f32, FAINT));
        p.text(pos2(xc, yy), Align2::CENTER_CENTER, if k == 0 { "0".to_string() } else { minus(&format!("{db:.0}")) }, ax_font(), MUTED);
    }
    let val = |v: f32| if v <= -99.0 { "\u{2212}inf".to_string() } else { db_text(v) };
    for (x, name, v) in [(xi, "IN", f.inp), (xo, "OUT", f.out)] {
        p.text(pos2(x, y.1 + 8.0), Align2::CENTER_TOP, name, ax_font(), MUTED);
        p.text(pos2(x, y.1 + 20.0), Align2::CENTER_TOP, val(v), ax_font(), TEXT);
    }
}

/// The level meters pane on its own, for a window whose display is drawn by the plugin.
pub fn levels(ui: &Ui, r: Rect, inp: f32, out: f32) {
    let empty = VecDeque::new();
    let none = Analysis::default();
    pane_levels(ui, r, &Frame { inp, out, gr: f32::NAN, history: &empty, now: 0.0, analysis: &none }, accent(ui.ctx()));
}

/// The display well: carbon fill, 1 px border, panes split by 1 px rules. Transfer, Levels and
/// Harmonics have fixed widths; the other panes share what is left.
pub fn display(ui: &Ui, r: Rect, panes: &[Pane], f: &Frame) {
    let acc = accent(ui.ctx());
    let p = ui.painter();
    p.rect_filled(r, CornerRadius::same(R_PANEL), BG_DEEP);
    let fixed = |pane: &Pane| match pane {
        Pane::Transfer { .. } => Some(262.0),
        Pane::Levels => Some(118.0),
        Pane::Harmonics { .. } => Some(300.0),
        _ => None,
    };
    let taken: f32 = panes.iter().filter_map(fixed).sum();
    let flex = panes.iter().filter(|q| fixed(q).is_none()).count().max(1) as f32;
    let each = ((r.width() - taken) / flex).max(0.0);
    let mut x = r.left();
    for (i, pane) in panes.iter().enumerate() {
        let w = fixed(pane).unwrap_or(each);
        let pr = Rect::from_min_size(pos2(x, r.top()), vec2(w, r.height()));
        match pane {
            Pane::Transfer { tag } => pane_transfer(ui, pr, f, tag, acc),
            Pane::GrHistory => pane_history(ui, pr, f, acc),
            Pane::Response { markers, range_db, legend } => pane_response(ui, pr, f, markers, *range_db, legend.as_deref(), acc),
            Pane::Harmonics { caption } => pane_harmonics(ui, pr, f, caption, acc),
            Pane::Levels => pane_levels(ui, pr, f, acc),
        }
        x += w;
        if i + 1 < panes.len() {
            p.vline(x, r.y_range(), Stroke::new(1.0_f32, EDGE));
        }
    }
    p.rect_stroke(r, CornerRadius::same(R_PANEL), Stroke::new(1.0_f32, EDGE), egui::StrokeKind::Inside);
}

// ---------- header and status line ----------

fn chip(ui: &Ui, right: f32, cy: f32, text: &str, col: Color32, dot: Option<bool>) -> Rect {
    let g = spaced(ui, &text.to_uppercase(), FontId::new(9.5, medium()), col, 0.1);
    let w = g.size().x + if dot.is_some() { 34.0 } else { 16.0 };
    let r = Rect::from_min_size(pos2(right - w, cy - 14.0), vec2(w, 28.0));
    let p = ui.painter();
    p.rect_stroke(r, CornerRadius::same(R_CONTROL), Stroke::new(1.0_f32, EDGE), egui::StrokeKind::Inside);
    if let Some(on) = dot {
        let c = pos2(r.left() + 14.0, cy);
        if on {
            p.circle_filled(c, 3.5, col);
        } else {
            p.circle_stroke(c, 3.5, Stroke::new(1.5_f32, col));
        }
    }
    p.galley(pos2(r.right() - 10.0 - g.size().x, cy - g.size().y * 0.5), g, col);
    r
}

/// Header: mark, product name, tag, an optional badge, and the Link state on the right.
/// `linked`: `None` hides the Link chip (a plugin without ij-link). Returns the chip's rectangle,
/// which the editor makes clickable to open the Topology Link panel.
pub fn header(ui: &Ui, full: Rect, name: &str, tag: &str, badge: Option<&str>, linked: Option<bool>) -> Option<Rect> {
    let p = ui.painter();
    let cy = full.top() + HEADER_H * 0.5;
    mark(p, Rect::from_center_size(pos2(full.left() + MARGIN + 12.0, cy), vec2(24.0, 24.0)), TEXT);
    let title = p.text(pos2(full.left() + MARGIN + 36.0, cy), Align2::LEFT_CENTER, name, FontId::new(18.0, crate::theme::display()), TEXT);
    let g = spaced(ui, &tag.to_uppercase(), FontId::new(9.5, medium()), MUTED, 0.1);
    let tr = Rect::from_min_size(pos2(title.right() + 12.0, cy - 10.0), g.size() + vec2(14.0, 0.0)).expand2(vec2(0.0, 4.0));
    p.rect_stroke(tr, CornerRadius::same(R_CONTROL), Stroke::new(1.0_f32, EDGE), egui::StrokeKind::Inside);
    p.galley(pos2(tr.left() + 7.0, tr.center().y - g.size().y * 0.5), g, MUTED);
    let mut right = full.right() - MARGIN;
    let mut link_chip = None;
    if let Some(on) = linked {
        let (t, c) = if on { ("Link · connected", SIGNAL) } else { ("Link · standalone", MUTED) };
        let r = chip(ui, right, cy, t, c, Some(on));
        right = r.left() - 12.0;
        link_chip = Some(r);
    }
    if let Some(b) = badge {
        chip(ui, right, cy, b, SIGNAL, None);
    }
    p.hline(full.x_range(), full.top() + HEADER_H, Stroke::new(1.0_f32, EDGE));
    link_chip
}

/// Status line: the model description left; facts right, in mono.
pub fn status(ui: &Ui, full: Rect, blurb: &str, facts: &[String]) {
    let p = ui.painter();
    let top = full.bottom() - STATUS_H;
    p.hline(full.x_range(), top, Stroke::new(1.0_f32, EDGE));
    let cy = top + STATUS_H * 0.5;
    p.text(pos2(full.left() + MARGIN, cy), Align2::LEFT_CENTER, blurb, FontId::new(10.5, egui::FontFamily::Proportional), MUTED);
    let mut x = full.right() - MARGIN;
    for s in facts.iter().rev() {
        x = p.text(pos2(x, cy), Align2::RIGHT_CENTER, s, num_font(10.0), MUTED).left() - 16.0;
    }
}

/// Where the display well and the strip go in a window.
pub fn zones(full: Rect, display_h: f32) -> (Rect, Rect) {
    let d = Rect::from_min_size(pos2(full.left() + MARGIN, full.top() + HEADER_H + 12.0), vec2(full.width() - 2.0 * MARGIN, display_h));
    let s = Rect::from_min_max(pos2(d.left(), d.bottom() + 16.0), pos2(d.right(), full.bottom() - STATUS_H));
    (d, s)
}

/// Text for the transfer pane's tag from a ratio (or mode) parameter: "4 : 1" for a number,
/// the choice's own name otherwise ("All", "Limit").
pub fn ratio_tag<P: nih_plug::prelude::Param>(p: &P) -> String {
    let s = p.normalized_value_to_string(crate::link::shown_normalized(p), false);
    if s.trim().parse::<f32>().is_ok() {
        format!("{} : 1", s.trim())
    } else if let Some((a, b)) = s.split_once(':') {
        format!("{} : {}", a.trim(), b.trim())
    } else {
        s
    }
}

// ---------- live trends and readouts (meters) ----------

/// One line of a [`trend`]: values oldest first, evenly spaced over the plot's time span.
pub struct Series<'a> {
    pub values: &'a [f32],
    pub color: Color32,
    /// secondary series are dashed (BENCH.md: analysis curves)
    pub dashed: bool,
    /// a flat fill under the line (the primary series only)
    pub fill: bool,
    pub label: &'a str,
}

/// A live time plot in a pane of the display well: labelled level axis, seconds along the bottom
/// ending at now, an optional target line in `warning`, and a small legend. Values below the axis
/// sit on the bottom edge (silence).
#[allow(clippy::too_many_arguments)]
pub fn trend(ui: &Ui, r: Rect, title: &str, y: (f32, f32), y_step: f32, seconds: f32, series: &[Series], target: Option<(f32, &str)>) {
    let p = ui.painter_at(r);
    let ty = r.top() + PAD_Y + 5.0;
    label(ui, pos2(r.left() + PAD_X, ty), title);
    // legend, right aligned
    let mut x = r.right() - PAD_X;
    for s in series.iter().rev() {
        let g = spaced(ui, &s.label.to_uppercase(), label_font(), MUTED, 0.1);
        x -= g.size().x;
        p.galley(pos2(x, ty), g, MUTED);
        x -= 24.0;
        let (a, b) = (pos2(x, ty + 6.0), pos2(x + 18.0, ty + 6.0));
        if s.dashed {
            dashed(&p, a, b, s.color, 1.2, 4.0, 3.0);
        } else {
            p.line_segment([a, b], Stroke::new(2.0_f32, s.color));
        }
        x -= 16.0;
    }
    let pr = Rect::from_min_max(pos2(r.left() + PAD_X + 36.0, r.top() + PAD_Y + 30.0), pos2(r.right() - PAD_X - 8.0, r.bottom() - PAD_Y - 18.0));
    let pl = Plot { r: pr, x: (-seconds, 0.0), y, logx: false };
    let mut v = (y.0 / y_step).ceil() * y_step;
    while v <= y.1 + 1e-3 {
        if v > y.0 + 1e-3 && v < y.1 - 1e-3 {
            p.hline(pr.x_range(), pl.py(v), Stroke::new(1.0_f32, GRID));
        }
        p.text(pos2(pr.left() - 6.0, pl.py(v)), Align2::RIGHT_CENTER, minus(&format!("{v:.0}")), ax_font(), MUTED);
        v += y_step;
    }
    let step_s = if seconds > 30.0 { 10.0 } else if seconds > 10.0 { 5.0 } else { 1.0 };
    let mut s = 0.0;
    while s <= seconds + 1e-3 {
        let xx = pl.px(-s);
        if s > 0.0 && s < seconds - 1e-3 {
            p.vline(xx, pr.y_range(), Stroke::new(1.0_f32, GRID));
        }
        let (t, al) = if s == 0.0 { ("0".to_string(), Align2::RIGHT_TOP) } else if s >= seconds - 1e-3 { (minus(&format!("-{s:.0} s")), Align2::LEFT_TOP) } else { (minus(&format!("-{s:.0}")), Align2::CENTER_TOP) };
        p.text(pos2(xx, pr.bottom() + 5.0), al, t, ax_font(), MUTED);
        s += step_s;
    }
    pl.frame(&p);
    if let Some((t, text)) = target {
        if t > y.0 && t < y.1 {
            let yy = pl.py(t);
            dashed(&p, pos2(pr.left(), yy), pos2(pr.right(), yy), WARNING, 1.0, 4.0, 4.0);
            p.text(pos2(pr.left() + 6.0, yy - 3.0), Align2::LEFT_BOTTOM, text, ax_font(), WARNING);
        }
    }
    for s in series {
        let n = s.values.len();
        if n < 2 {
            continue;
        }
        // no value yet (before a measurement starts, or silence) breaks the line instead of
        // drawing a wall down to the bottom edge
        let mut runs: Vec<Vec<Pos2>> = vec![Vec::new()];
        for (i, v) in s.values.iter().enumerate() {
            if v.is_finite() {
                let t = -seconds + seconds * i as f32 / (n - 1) as f32;
                runs.last_mut().unwrap().push(pl.pt([t, v.max(y.0)]));
            } else if !runs.last().unwrap().is_empty() {
                runs.push(Vec::new());
            }
        }
        for pts in runs.into_iter().filter(|r| r.len() >= 2) {
            if s.fill {
                fill(&p, &pts, pr.bottom(), alpha(s.color, 31));
            }
            if s.dashed {
                p.extend(Shape::dashed_line(&pts, Stroke::new(1.2_f32, s.color), 4.0, 3.0));
            } else {
                p.add(Shape::line(pts, Stroke::new(2.0_f32, s.color)));
            }
        }
    }
}

/// A labelled number in a display pane: caps label, the value in the measurement face, the unit
/// in muted text. `big` is the pane's lead number (24 px), otherwise 16 px. Returns the height used.
pub fn readout(ui: &Ui, at: Pos2, width: f32, label_text: &str, value: &str, unit: &str, big: bool, color: Color32) -> f32 {
    let p = ui.painter();
    label(ui, at, label_text);
    let size = if big { 26.0 } else { 17.0 };
    let base = at.y + 16.0 + size;
    let v = p.text(pos2(at.x, base), Align2::LEFT_BOTTOM, minus(value), FontId::new(size, mono_medium()), color);
    if !unit.is_empty() {
        p.text(pos2(v.right() + 5.0, base - 2.0), Align2::LEFT_BOTTOM, unit, num_font(11.0), MUTED);
    }
    let _ = width;
    16.0 + size + if big { 14.0 } else { 10.0 }
}

/// A horizontal meter from `lo` to `hi` with a centre mark (correlation, balance), in a pane.
pub fn bar_meter(ui: &Ui, r: Rect, value: f32, lo: f32, hi: f32, ticks: &[(f32, &str)], color: Color32) {
    let p = ui.painter();
    let t = |v: f32| r.left() + (v.clamp(lo, hi) - lo) / (hi - lo) * r.width();
    p.rect_filled(r, CornerRadius::same(R_CONTROL), BG_DEEP);
    let zero = t(0.0f32.clamp(lo, hi));
    let x = t(value);
    p.rect_filled(Rect::from_min_max(pos2(zero.min(x), r.top() + 2.0), pos2(zero.max(x), r.bottom() - 2.0)), CornerRadius::ZERO, color);
    p.rect_stroke(r, CornerRadius::same(R_CONTROL), Stroke::new(1.0_f32, EDGE), egui::StrokeKind::Inside);
    p.vline(zero, r.y_range(), Stroke::new(1.0_f32, MUTED));
    for (v, s) in ticks {
        let al = if *v <= lo { Align2::LEFT_TOP } else if *v >= hi { Align2::RIGHT_TOP } else { Align2::CENTER_TOP };
        p.text(pos2(t(*v), r.bottom() + 4.0), al, minus(s), ax_font(), MUTED);
    }
}

/// A measured curve over a linear x axis in a pane of the display well (a correlation function,
/// a phase plot): labelled axes, a zero line, the curve in the accent and an optional marker at a
/// point with its label.
#[allow(clippy::too_many_arguments)]
pub fn curve(ui: &Ui, r: Rect, title: &str, x: (f32, f32), x_step: f32, x_unit: &str, y: (f32, f32), y_step: f32, points: &[[f32; 2]], marker: Option<([f32; 2], &str)>) {
    let p = ui.painter_at(r);
    label(ui, pos2(r.left() + PAD_X, r.top() + PAD_Y + 5.0), title);
    let pr = Rect::from_min_max(pos2(r.left() + PAD_X + 36.0, r.top() + PAD_Y + 30.0), pos2(r.right() - PAD_X - 8.0, r.bottom() - PAD_Y - 18.0));
    let pl = Plot { r: pr, x, y, logx: false };
    let ticks = |lo: f32, hi: f32, step: f32| {
        let mut v = (lo / step).ceil() * step;
        let mut out = Vec::new();
        while v <= hi + step * 1e-3 {
            out.push(if v.abs() < step * 1e-3 { 0.0 } else { v });
            v += step;
        }
        out
    };
    for v in ticks(y.0, y.1, y_step) {
        if v > y.0 && v < y.1 {
            p.hline(pr.x_range(), pl.py(v), Stroke::new(1.0_f32, if v == 0.0 { EDGE } else { GRID }));
        }
        let t = if v > 0.0 { format!("+{v}") } else { minus(&format!("{v}")) };
        p.text(pos2(pr.left() - 6.0, pl.py(v)), Align2::RIGHT_CENTER, t, ax_font(), MUTED);
    }
    let xt = ticks(x.0, x.1, x_step);
    for (i, v) in xt.iter().enumerate() {
        if *v > x.0 && *v < x.1 {
            p.vline(pl.px(*v), pr.y_range(), Stroke::new(1.0_f32, if *v == 0.0 { EDGE } else { GRID }));
        }
        let mut t = if *v > 0.0 { format!("+{v}") } else { minus(&format!("{v}")) };
        if i + 1 == xt.len() && !x_unit.is_empty() {
            t = format!("{t} {x_unit}");
        }
        let al = if i == 0 { Align2::LEFT_TOP } else if i + 1 == xt.len() { Align2::RIGHT_TOP } else { Align2::CENTER_TOP };
        p.text(pos2(pl.px(*v), pr.bottom() + 5.0), al, t, ax_font(), MUTED);
    }
    pl.frame(&p);
    if points.len() >= 2 {
        let pts: Vec<Pos2> = points.iter().map(|q| pl.pt(*q)).collect();
        p.add(Shape::line(pts, Stroke::new(1.6_f32, accent(ui.ctx()))));
    }
    if let Some((m, text)) = marker {
        let q = pl.pt(m);
        dashed(&p, pos2(q.x, pr.top()), pos2(q.x, pr.bottom()), ANALYSIS, 1.0, 2.0, 3.0);
        p.circle_filled(q, 4.0, BG);
        p.circle_stroke(q, 4.0, Stroke::new(1.5_f32, TEXT));
        let al = if q.x > pr.center().x { Align2::RIGHT_TOP } else { Align2::LEFT_TOP };
        let dx = if q.x > pr.center().x { -8.0 } else { 8.0 };
        p.text(pos2(q.x + dx, pr.top() + 6.0), al, text, ax_font(), TEXT);
    }
}

/// Two or more spectra over a log frequency axis (20 Hz to 20 kHz) in a pane, with optional
/// bands drawn along the bottom as bars in `warning` (0..1 high): where two signals overlap.
/// Series values are (Hz, dB).
pub fn spectra(ui: &Ui, r: Rect, title: &str, y: (f32, f32), y_step: f32, series: &[(&[[f32; 2]], Color32, bool, &str)], bars: &[(f32, f32, f32)]) {
    let p = ui.painter_at(r);
    let ty = r.top() + PAD_Y + 5.0;
    label(ui, pos2(r.left() + PAD_X, ty), title);
    let mut x = r.right() - PAD_X;
    for (_, col, dashed_line, name) in series.iter().rev() {
        let g = spaced(ui, &name.to_uppercase(), label_font(), MUTED, 0.1);
        x -= g.size().x;
        p.galley(pos2(x, ty), g, MUTED);
        x -= 24.0;
        let (a, b) = (pos2(x, ty + 6.0), pos2(x + 18.0, ty + 6.0));
        if *dashed_line {
            dashed(&p, a, b, *col, 1.2, 4.0, 3.0);
        } else {
            p.line_segment([a, b], Stroke::new(2.0_f32, *col));
        }
        x -= 16.0;
    }
    let pr = Rect::from_min_max(pos2(r.left() + PAD_X + 36.0, r.top() + PAD_Y + 30.0), pos2(r.right() - PAD_X - 8.0, r.bottom() - PAD_Y - 18.0));
    let pl = Plot { r: pr, x: (20.0, 20_000.0), y, logx: true };
    for hz in [30.0, 40.0, 50.0, 200.0, 300.0, 400.0, 500.0, 2000.0, 3000.0, 4000.0, 5000.0] {
        p.vline(pl.px(hz), pr.y_range(), Stroke::new(1.0_f32, GRID_MINOR));
    }
    for hz in [100.0, 1000.0, 10_000.0] {
        p.vline(pl.px(hz), pr.y_range(), Stroke::new(1.0_f32, GRID_MAJOR));
    }
    let mut v = (y.0 / y_step).ceil() * y_step;
    while v <= y.1 + 1e-3 {
        if v > y.0 + 1e-3 && v < y.1 - 1e-3 {
            p.hline(pr.x_range(), pl.py(v), Stroke::new(1.0_f32, GRID));
        }
        p.text(pos2(pr.left() - 6.0, pl.py(v)), Align2::RIGHT_CENTER, minus(&format!("{v:.0}")), ax_font(), MUTED);
        v += y_step;
    }
    for (hz, t) in [(20.0, "20"), (50.0, "50"), (100.0, "100"), (200.0, "200"), (500.0, "500"), (1000.0, "1k"), (2000.0, "2k"), (5000.0, "5k"), (10_000.0, "10k"), (20_000.0, "20k")] {
        let al = if hz == 20.0 { Align2::LEFT_TOP } else if hz == 20_000.0 { Align2::RIGHT_TOP } else { Align2::CENTER_TOP };
        p.text(pos2(pl.px(hz), pr.bottom() + 5.0), al, t, ax_font(), MUTED);
    }
    // overlap bars first, so the spectra sit on top of them
    let bar_h = pr.height() * 0.35;
    for (lo, hi, k) in bars {
        if *k <= 0.01 {
            continue;
        }
        let (x0, x1) = (pl.px(*lo) + 1.0, pl.px(*hi) - 1.0);
        let top = pr.bottom() - bar_h * k.clamp(0.0, 1.0);
        p.rect_filled(Rect::from_min_max(pos2(x0, top), pos2(x1.max(x0 + 1.0), pr.bottom() - 1.0)), CornerRadius::ZERO, tint(WARNING, (60.0 + 140.0 * k) as u8));
    }
    pl.frame(&p);
    for (pts, col, dashed_line, _) in series {
        if pts.len() < 2 {
            continue;
        }
        let q: Vec<Pos2> = pts.iter().filter(|v| v[1].is_finite()).map(|v| pl.pt([v[0], v[1].max(y.0)])).collect();
        if q.len() < 2 {
            continue;
        }
        if *dashed_line {
            p.extend(Shape::dashed_line(&q, Stroke::new(1.4_f32, *col), 4.0, 3.0));
        } else {
            p.add(Shape::line(q, Stroke::new(2.0_f32, *col)));
        }
    }
}
