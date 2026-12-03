#![allow(semicolon_in_expressions_from_non_local_macros)] // upstream vst3-sys vtable macro
//! Topology Meter: loudness, true peak and correlation (BS.1770-4 / EBU R128), for this track or
//! for any other track that has a Topology plugin on it, with no routing. Every Meter also offers
//! its own track to the others in stereo, so one Meter on the master can read any track that has a
//! Meter. The audio passes through untouched.
pub mod loudness;

use ij_ui::bench::{self, Series};
use ij_ui::egui::{self, pos2, vec2, Align2, Rect};
use ij_ui::ij_tap::{self, kind, Describe, InstanceId, Publisher, Read, Reader, Target, Taps, NO_TIME};
use ij_ui::link::Eff;
use ij_ui::theme::*;
use ij_ui::{column, facts, group, AtomicF32, EguiState, Segmented};
use loudness::Loudness;
use nih_plug::prelude::*;
use nih_plug::params::persist::PersistentField;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Seconds of loudness history shown, one point per 100 ms reading.
const HISTORY: usize = 600;
const TAP_LEFT: u32 = kind(b"metL");
const TAP_RIGHT: u32 = kind(b"metR");

#[derive(Enum, PartialEq, Clone, Copy)]
enum Mode {
    #[name = "This track"]
    Own,
    #[name = "Linked track"]
    Linked,
}

#[derive(Enum, PartialEq, Clone, Copy)]
enum Goal {
    #[name = "\u{2212}14"]
    Streaming,
    #[name = "\u{2212}16"]
    Apple,
    #[name = "\u{2212}23"]
    Ebu,
    #[name = "\u{2212}24"]
    Atsc,
    #[name = "None"]
    None,
}
impl Goal {
    fn lufs(self) -> Option<f32> {
        match self {
            Goal::Streaming => Some(-14.0),
            Goal::Apple => Some(-16.0),
            Goal::Ebu => Some(-23.0),
            Goal::Atsc => Some(-24.0),
            Goal::None => None,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Goal::Streaming => "streaming",
            Goal::Apple => "Apple Music",
            Goal::Ebu => "EBU R128",
            Goal::Atsc => "ATSC A/85",
            Goal::None => "",
        }
    }
}

/// Source status, for the display.
const ST_OWN: u8 = 0;
const ST_LIVE: u8 = 1;
const ST_WAITING: u8 = 2;
const ST_SILENT: u8 = 3;
const ST_RATE: u8 = 4;

/// What the audio thread measured, for the editor.
pub struct Stats {
    momentary: AtomicF32,
    short_term: AtomicF32,
    integrated: AtomicF32,
    range: AtomicF32,
    true_peak: AtomicF32,
    psr: AtomicF32,
    plr: AtomicF32,
    correlation: AtomicF32,
    hist_m: Vec<AtomicF32>,
    hist_s: Vec<AtomicF32>,
    hist_pos: AtomicUsize,
    reset: AtomicBool,
    status: AtomicU8,
    stereo: AtomicBool,
}
impl Default for Stats {
    fn default() -> Self {
        let ninf = || AtomicF32::new(f32::NEG_INFINITY);
        Self {
            momentary: ninf(),
            short_term: ninf(),
            integrated: ninf(),
            range: AtomicF32::new(0.0),
            true_peak: ninf(),
            psr: AtomicF32::new(0.0),
            plr: AtomicF32::new(0.0),
            correlation: AtomicF32::new(0.0),
            hist_m: (0..HISTORY).map(|_| ninf()).collect(),
            hist_s: (0..HISTORY).map(|_| ninf()).collect(),
            hist_pos: AtomicUsize::new(0),
            reset: AtomicBool::new(false),
            status: AtomicU8::new(ST_OWN),
            stereo: AtomicBool::new(true),
        }
    }
}

/// The linked track: one tap (another plugin's mono mid signal) or a Meter's left and right taps.
/// Saved as `1|<id, 32 hex>|<tap, 8 hex>|<stereo 0/1>|<name>`.
#[derive(Default)]
pub struct SourceChoice {
    left: Arc<Target>,
    right: Arc<Target>,
    stereo: AtomicBool,
    name: Mutex<String>,
}
impl SourceChoice {
    fn pick(&self, id: InstanceId, tap: u32, stereo: bool, name: &str) {
        self.stereo.store(stereo, Ordering::SeqCst);
        if let Ok(mut n) = self.name.lock() {
            *n = name.chars().take(64).collect();
        }
        if stereo {
            self.left.set(id, TAP_LEFT);
            self.right.set(id, TAP_RIGHT);
        } else {
            self.left.set(id, tap);
            self.right.set(InstanceId::NONE, tap);
        }
        if let Some(t) = Taps::global() {
            self.left.refresh(t);
            self.right.refresh(t);
        }
    }
    fn name(&self) -> String {
        self.name.lock().map(|n| n.clone()).unwrap_or_default()
    }
    fn picked(&self) -> bool {
        !self.left.id().is_none()
    }
}
impl<'a> PersistentField<'a, String> for SourceChoice {
    fn set(&self, new_value: String) {
        let f: Vec<&str> = new_value.splitn(5, '|').collect();
        if let [ "1", id, tap, stereo, name ] = f[..] {
            if let (Ok(id), Ok(tap)) = (id.parse::<InstanceId>(), u32::from_str_radix(tap, 16)) {
                if !id.is_none() {
                    self.pick(id, tap, stereo == "1", name);
                    return;
                }
            }
        }
        self.left.set(InstanceId::NONE, ij_tap::TAP_IN);
        self.right.set(InstanceId::NONE, ij_tap::TAP_IN);
    }
    fn map<F, R>(&self, f: F) -> R
    where
        F: Fn(&String) -> R,
    {
        let text = if self.picked() {
            format!("1|{}|{:08x}|{}|{}", self.left.id(), self.left.tap(), self.stereo.load(Ordering::SeqCst) as u8, self.name())
        } else {
            String::new()
        };
        f(&text)
    }
}

#[derive(Params)]
pub struct P {
    #[persist = "editor-bench"]
    editor: Arc<EguiState>,
    #[persist = "source"]
    source: SourceChoice,
    /// not a parameter: what the audio thread measured
    stats: Arc<Stats>,
    /// not a parameter: this instance's id on the taps (so the source list can leave it out)
    own_id: Mutex<InstanceId>,
    #[id = "mode"]
    mode: EnumParam<Mode>,
    #[id = "target"]
    target: EnumParam<Goal>,
}
impl Default for P {
    fn default() -> Self {
        Self {
            editor: ij_ui::params::editor(1040, 540),
            source: SourceChoice::default(),
            stats: Arc::new(Stats::default()),
            own_id: Mutex::new(InstanceId::NONE),
            mode: EnumParam::new("Measure", Mode::Own).non_automatable(),
            target: EnumParam::new("Target (LUFS)", Goal::Streaming),
        }
    }
}

pub struct MeterPlugin {
    params: Arc<P>,
    meters: Arc<ij_ui::Meters>,
    link: Arc<ij_ui::link::PluginLink>,
    link_params: Arc<ij_ui::link::LinkParams>,
    link_audio: ij_ui::link::LinkAudio,
    mods: Arc<ij_ui::mods::Mods>,
    loud: Box<Loudness>,
    pub_l: Option<Publisher>,
    pub_r: Option<Publisher>,
    read_l: Option<Reader>,
    read_r: Option<Reader>,
    buf_l: Vec<f32>,
    buf_r: Vec<f32>,
    claimed_id: InstanceId,
    was_linked: bool,
    /// standalone builds only: `IJ_DEMO` feeds a made-up programme so screenshots show a reading
    #[cfg(feature = "standalone")]
    demo: Option<(u32, u64, f32)>,
}

/// Look the linked track up again twice a second for as long as the instance lives.
fn keep_source_fresh(params: &Arc<P>) {
    let weak = Arc::downgrade(params);
    let mut tick = 0u32;
    let _ = std::thread::Builder::new().name("topology-meter-source".into()).spawn(move || loop {
        std::thread::sleep(std::time::Duration::from_millis(500));
        let Some(p) = weak.upgrade() else { break };
        tick += 1;
        // developer aid for scripted host tests (ij_ui::devtap): pick by name, log the reading
        if !p.source.picked() {
            if let Some(s) = ij_ui::devtap::pick("Meter", p.source_owner()) {
                let stereo = s.tap == TAP_LEFT;
                p.source.pick(s.id, s.tap, stereo, &s.name);
                p.stats.reset.store(true, Ordering::Release);
            }
        }
        if tick % 2 == 0 && ij_ui::devtap::logging() {
            let st = &p.stats;
            ij_ui::devtap::log(&format!(
                "meter mode={} source={:?} status={} momentary={:.2} short_term={:.2} integrated={:.2} true_peak={:.2}",
                if p.mode.value() == Mode::Linked { "linked" } else { "own" },
                p.source.name(),
                st.status.load(Ordering::Relaxed),
                st.momentary.load(),
                st.short_term.load(),
                st.integrated.load(),
                st.true_peak.load()
            ));
        }
        if let (true, Some(t)) = (p.source.picked(), Taps::global()) {
            p.source.left.refresh(t);
            if p.source.stereo.load(Ordering::Relaxed) {
                p.source.right.refresh(t);
            }
        }
    });
}

impl Default for MeterPlugin {
    fn default() -> Self {
        let params = Arc::new(P::default());
        let meters = Arc::new(ij_ui::Meters::default());
        let link = ij_ui::link::PluginLink::new(Self::CLAP_ID, Self::NAME, Self::VERSION, params.clone(), Some(meters.clone()));
        link.set_reads_overrides(true);
        let mods = ij_ui::mods::Mods::new(params.clone());
        ij_ui::keep_fresh(&mods);
        keep_source_fresh(&params);
        let link_params = ij_ui::link::LinkParams::with_mods(params.clone(), link.clone(), mods.clone());
        let link_audio = link.audio();
        Self {
            params,
            meters,
            link,
            link_params,
            link_audio,
            mods,
            loud: Box::new(Loudness::new(48_000.0)),
            pub_l: None,
            pub_r: None,
            read_l: None,
            read_r: None,
            buf_l: Vec::new(),
            buf_r: Vec::new(),
            claimed_id: InstanceId::NONE,
            was_linked: false,
            #[cfg(feature = "standalone")]
            demo: std::env::var_os("IJ_DEMO").map(|_| (12345u32, 0u64, 0.0f32)),
        }
    }
}

impl Plugin for MeterPlugin {
    const NAME: &'static str = "Topology Meter";
    const VENDOR: &'static str = ij_ui::VENDOR;
    const URL: &'static str = ij_ui::URL;
    const EMAIL: &'static str = "";
    const VERSION: &'static str = env!("CARGO_PKG_VERSION");
    const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] =
        &[AudioIOLayout { main_input_channels: NonZeroU32::new(2), main_output_channels: NonZeroU32::new(2), ..AudioIOLayout::const_default() }];
    type SysExMessage = ();
    type BackgroundTask = ();

    fn params(&self) -> Arc<dyn Params> {
        self.link_params.clone()
    }
    fn filter_state(state: &mut ij_ui::link::PluginState) {
        ij_ui::link::filter_state(state);
    }
    fn editor(&mut self, _: AsyncExecutor<Self>) -> Option<Box<dyn Editor>> {
        ij_ui::create_editor_custom(
            self.params.editor.clone(),
            self.params.clone(),
            self.meters.clone(),
            ij_ui::DeviceInfo {
                name: Self::NAME,
                tag: "Loudness meter",
                blurb: "Loudness, true peak and correlation to BS.1770-4 and EBU R128, for this track or any linked track.",
                version: env!("CARGO_PKG_VERSION"),
            },
            300.0,
            display,
            strip,
            Some(self.link.clone()),
            Some(ij_ui::modui::ModUi::new(self.mods.clone(), &*self.params)),
        )
    }

    fn initialize(&mut self, _: &AudioIOLayout, cfg: &BufferConfig, ctx: &mut impl InitContext<Self>) -> bool {
        let sr = cfg.sample_rate;
        *self.loud = Loudness::new(sr as f64);
        ctx.set_latency_samples(0);
        self.meters.sample_rate.store(sr);
        self.link.activate(ctx.plugin_api(), sr, 0);
        let id: InstanceId = self.link.id().parse().unwrap_or(InstanceId::NONE);
        self.mods.prepare(sr, id, "Meter");
        self.mods.set_offline(cfg.process_mode == ProcessMode::Offline);
        if let Ok(mut o) = self.params.own_id.lock() {
            *o = self.mods.id();
        }
        let n = cfg.max_buffer_size as usize;
        self.buf_l = vec![0.0; n.max(64)];
        self.buf_r = vec![0.0; n.max(64)];
        if let Some(taps) = Taps::global() {
            // this track, in stereo, for other Meters (claimed once per instance id)
            let id = self.mods.id();
            if self.claimed_id != id || self.pub_l.is_none() {
                self.pub_l = taps.claim(&Describe { id, tap: TAP_LEFT, kind: kind(b"TMTR"), name: "Meter \u{00b7} left", sample_rate: sr }).ok();
                self.pub_r = taps.claim(&Describe { id, tap: TAP_RIGHT, kind: kind(b"TMTR"), name: "Meter \u{00b7} right", sample_rate: sr }).ok();
                self.claimed_id = id;
            }
            self.read_l = Some(Reader::new(taps, sr));
            self.read_r = Some(Reader::new(taps, sr));
        }
        true
    }

    fn reset(&mut self) {}

    fn process(&mut self, buffer: &mut Buffer, _: &mut AuxiliaryBuffers, ctx: &mut impl ProcessContext<Self>) -> ProcessStatus {
        let time = {
            let t = ctx.transport();
            if t.playing { t.pos_samples().unwrap_or(NO_TIME) } else { NO_TIME }
        };
        let ch = buffer.as_slice();
        if ch.len() < 2 {
            return ProcessStatus::Normal;
        }
        // a NaN or infinite input sample becomes silence (as in every model), before anything reads
        // or publishes it; finite samples stay exactly as they are
        {
            let (l, r) = ch.split_at_mut(1);
            ij_dsp::common::scrub(&mut l[0], &mut r[0]);
        }
        self.link_audio.input(&*ch);
        let (l, r) = ch.split_at_mut(1);
        #[cfg(feature = "standalone")]
        if let Some((seed, t, lp)) = self.demo.as_mut() {
            // a bar of four beats at 128 BPM: a low thump on each beat over a noise bed whose
            // level wanders, roughly what a mix at -14 LUFS looks like on a meter
            let sr = self.meters.sample_rate.load().max(8000.0) as f64;
            for i in 0..l[0].len() {
                *seed ^= *seed << 13;
                *seed ^= *seed >> 17;
                *seed ^= *seed << 5;
                let wn = (*seed as f32 / u32::MAX as f32) * 2.0 - 1.0;
                *lp += 0.12 * (wn - *lp);
                let ts = *t as f64 / sr;
                let beat = (ts * 128.0 / 60.0).fract();
                let thump = (-beat * 18.0).exp() * (2.0 * std::f64::consts::PI * 55.0 * ts).sin();
                let swell = 0.6 + 0.4 * (2.0 * std::f64::consts::PI * ts / 23.0).sin();
                let v = (0.32 * thump + 0.22 * swell * *lp as f64) as f32;
                l[0][i] = v;
                r[0][i] = 0.9 * v + 0.05 * wn;
                *t += 1;
            }
        }
        let (l, r) = (&l[0][..], &r[0][..]);
        let n = l.len();
        self.mods.publish_in(l, r, time);
        if let Some(p) = self.pub_l.as_mut() {
            p.write(l, time);
        }
        if let Some(p) = self.pub_r.as_mut() {
            p.write(r, time);
        }
        let st = &self.params.stats;
        if st.reset.swap(false, Ordering::AcqRel) {
            self.loud.reset();
            for i in 0..HISTORY {
                st.hist_m[i].store(f32::NEG_INFINITY);
                st.hist_s[i].store(f32::NEG_INFINITY);
            }
        }
        let linked = self.params.mode.eff() == Mode::Linked && self.params.source.picked();
        if linked != self.was_linked {
            // a different signal: the measurement starts again
            self.loud.reset();
            self.was_linked = linked;
        }
        if linked {
            let src = &self.params.source;
            let stereo = src.stereo.load(Ordering::Relaxed);
            let m = n.min(self.buf_l.len());
            let (bl, br) = (&mut self.buf_l[..m], &mut self.buf_r[..m]);
            let mut read = Read::Gone;
            if let Some(rd) = self.read_l.as_mut() {
                rd.follow(&src.left);
                read = rd.read(bl, time);
            }
            if stereo {
                if let Some(rd) = self.read_r.as_mut() {
                    rd.follow(&src.right);
                    read = read.max(rd.read(br, time));
                }
            } else {
                br.copy_from_slice(bl);
            }
            st.stereo.store(stereo, Ordering::Relaxed);
            let (bl, br) = (&self.buf_l[..m], &self.buf_r[..m]);
            st.status.store(
                match read {
                    Read::Aligned | Read::Latest => ST_LIVE,
                    Read::Stale => ST_SILENT,
                    Read::RateMismatch => ST_RATE,
                    Read::Gone => ST_WAITING,
                },
                Ordering::Relaxed,
            );
            feed(&mut self.loud, st, bl, br);
        } else {
            st.status.store(ST_OWN, Ordering::Relaxed);
            st.stereo.store(true, Ordering::Relaxed);
            feed(&mut self.loud, st, l, r);
        }
        self.mods.publish_out(l, r, time);
        self.link_audio.output(&[l, r]);
        if self.params.editor.is_open() || self.link.linked() {
            self.meters.set_input_peak(l, r);
            self.meters.set_output_peak(l, r);
        }
        ProcessStatus::Normal
    }
}

/// Measure a block in pieces shorter than one 100 ms reading, so a large host block (an offline
/// render) still puts every reading into the history.
fn feed(loud: &mut Loudness, st: &Stats, l: &[f32], r: &[f32]) {
    for (cl, cr) in l.chunks(1024).zip(r.chunks(1024)) {
        if !loud.push(cl, cr) {
            continue;
        }
        let rd = loud.reading;
        st.momentary.store(rd.momentary as f32);
        st.short_term.store(rd.short_term as f32);
        st.integrated.store(rd.integrated as f32);
        st.range.store(rd.range as f32);
        st.true_peak.store(rd.true_peak as f32);
        st.psr.store(rd.psr as f32);
        st.plr.store(rd.plr as f32);
        st.correlation.store(rd.correlation as f32);
        let at = st.hist_pos.load(Ordering::Relaxed);
        st.hist_m[at].store(rd.momentary as f32);
        st.hist_s[at].store(rd.short_term as f32);
        st.hist_pos.store((at + 1) % HISTORY, Ordering::Relaxed);
    }
}

impl ClapPlugin for MeterPlugin {
    const CLAP_ID: &'static str = "com.topologyaudio.meter";
    const CLAP_DESCRIPTION: Option<&'static str> = Some("Loudness meter (BS.1770-4, EBU R128)");
    const CLAP_MANUAL_URL: Option<&'static str> = None;
    const CLAP_SUPPORT_URL: Option<&'static str> = None;
    const CLAP_FEATURES: &'static [ClapFeature] = &[ClapFeature::AudioEffect, ClapFeature::Stereo, ClapFeature::Analyzer, ClapFeature::Mastering];
}
impl Vst3Plugin for MeterPlugin {
    const VST3_CLASS_ID: [u8; 16] = *b"TopologyMeter001";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] = &[Vst3SubCategory::Fx, Vst3SubCategory::Analyzer, Vst3SubCategory::Mastering];
}
nih_export_clap!(MeterPlugin);
nih_export_vst3!(MeterPlugin);

// ---------- editor ----------

fn fmt(v: f32, decimals: usize) -> String {
    if v.is_finite() { format!("{v:.decimals$}") } else { "-inf".to_string() }
}

fn display(ui: &mut egui::Ui, r: Rect, p: &P) {
    let st = &p.stats;
    let pad = 14.0;
    let painter = ui.painter().clone();
    // what is being measured
    let (what, col) = match st.status.load(Ordering::Relaxed) {
        ST_OWN => ("This track".to_string(), TEXT),
        s => {
            let name = p.source.name();
            let kind = if st.stereo.load(Ordering::Relaxed) { "stereo" } else { "mono mid" };
            match s {
                ST_LIVE => (format!("{name} \u{00b7} {kind}"), SIGNAL),
                ST_SILENT => (format!("{name} \u{00b7} silent"), MUTED),
                ST_RATE => (format!("{name} \u{00b7} sample rates differ"), WARNING),
                _ => (format!("{name} \u{00b7} not found"), WARNING),
            }
        }
    };
    let left = Rect::from_min_size(r.min, vec2(312.0, r.height()));
    let g = ij_ui::widgets::spaced(ui, "MEASURING", label_font(), MUTED, 0.1);
    let gw = g.size().x;
    painter.galley(pos2(left.left() + pad, left.top() + 17.0), g, MUTED);
    painter.text(pos2(left.left() + pad + gw + 10.0, left.top() + 23.0), Align2::LEFT_CENTER, what, num_font(11.0), col);

    let goal = p.target.eff();
    let integ = st.integrated.load();
    let x0 = left.left() + pad;
    let mut y = left.top() + 44.0;
    y += bench::readout(ui, pos2(x0, y), 280.0, "Integrated", &fmt(integ, 1), "LUFS", true, TEXT);
    if let (Some(t), true) = (goal.lufs(), integ.is_finite()) {
        let d = integ - t;
        let txt = format!("{} LU from {} {}", if d > 0.05 { format!("+{d:.1}") } else { minus(&format!("{d:.1}")) }, minus(&format!("{t:.0}")), goal.label());
        painter.text(pos2(x0, y - 3.0), Align2::LEFT_BOTTOM, txt, num_font(10.0), MUTED);
        y += 10.0;
    }
    let colw = 150.0;
    let tp = st.true_peak.load();
    let tp_col = if tp > 0.0 { CRITICAL } else if tp > -1.0 { WARNING } else { TEXT };
    let rows: [[(&str, String, &str, ij_ui::egui::Color32); 2]; 3] = [
        [("Short-term", fmt(st.short_term.load(), 1), "LUFS", TEXT), ("Momentary", fmt(st.momentary.load(), 1), "LUFS", TEXT)],
        [("Range", fmt(st.range.load(), 1), "LU", TEXT), ("True peak max", fmt(tp, 1), "dBTP", tp_col)],
        [("PSR", fmt(st.psr.load(), 1), "dB", TEXT), ("PLR", fmt(st.plr.load(), 1), "dB", TEXT)],
    ];
    for row in rows {
        let mut h = 0.0f32;
        for (k, (lab, v, u, c)) in row.iter().enumerate() {
            h = h.max(bench::readout(ui, pos2(x0 + k as f32 * colw, y), colw, lab, v, u, false, *c));
        }
        y += h;
    }
    let lab = ij_ui::widgets::spaced(ui, "CORRELATION", label_font(), MUTED, 0.1);
    painter.galley(pos2(x0, y), lab, MUTED);
    let corr = st.correlation.load();
    let cbar = Rect::from_min_size(pos2(x0, y + 18.0), vec2(280.0, 10.0));
    bench::bar_meter(ui, cbar, corr, -1.0, 1.0, &[(-1.0, "-1"), (0.0, "0"), (1.0, "+1")], if corr < 0.0 { WARNING } else { SIGNAL });
    painter.vline(left.right(), r.y_range(), egui::Stroke::new(1.0_f32, EDGE));

    // the last minute
    let pos = st.hist_pos.load(Ordering::Relaxed);
    let read = |h: &Vec<AtomicF32>| (0..HISTORY).map(|i| h[(pos + i) % HISTORY].load()).collect::<Vec<f32>>();
    let (m, s) = (read(&st.hist_m), read(&st.hist_s));
    let trend_r = Rect::from_min_max(pos2(left.right(), r.top()), r.max);
    let tgt = goal.lufs().map(|t| (t, format!("TARGET {}", minus(&format!("{t:.0}")))));
    bench::trend(
        ui,
        trend_r,
        "Loudness \u{00b7} LUFS",
        (-48.0, 0.0),
        6.0,
        60.0,
        &[
            Series { values: &s, color: accent(ui.ctx()), dashed: false, fill: true, label: "Short-term" },
            Series { values: &m, color: ANALYSIS, dashed: true, fill: false, label: "Momentary" },
        ],
        tgt.as_ref().map(|(t, s)| (*t, s.as_str())),
    );
}

fn strip(ui: &mut egui::Ui, s: &ParamSetter, p: &P) {
    group(ui, |ui| {
        column(ui, 250.0, |ui| {
            Segmented::new(&p.mode, s).width(250.0).show(ui);
            ui.add_space(6.0);
            let label = if p.source.picked() { p.source.name() } else { "Pick a track\u{2026}".to_string() };
            ui.menu_button(egui::RichText::new(label).font(egui::FontId::new(12.0, medium())), |ui| {
                ui.set_min_width(240.0);
                let Some(taps) = Taps::global() else {
                    ui.label("Topology Link is not available on this computer.");
                    return;
                };
                let me: InstanceId = p.source_owner();
                let mut list = taps.sources();
                list.retain(|x| x.id != me && x.active);
                list.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
                if list.is_empty() {
                    ui.label(egui::RichText::new("No other Topology plugin is playing audio. Load a Meter or any Topology plugin on a track and press play.").color(MUTED));
                }
                for x in &list {
                    // a Meter's left tap stands for its stereo pair; its right tap is not listed
                    let (stereo, name) = if x.tap == TAP_LEFT {
                        (true, x.name.replace(" \u{00b7} left", "") + " (stereo)")
                    } else if x.tap == TAP_RIGHT {
                        continue;
                    } else {
                        (false, x.name.clone() + " (mono mid)")
                    };
                    if ui.button(&name).clicked() {
                        p.source.pick(x.id, x.tap, stereo, &name);
                        s.begin_set_parameter(&p.mode);
                        s.set_parameter(&p.mode, Mode::Linked);
                        s.end_set_parameter(&p.mode);
                        p.stats.reset.store(true, Ordering::Release);
                        ui.close_menu();
                    }
                }
            });
        });
    });
    group(ui, |ui| {
        column(ui, 250.0, |ui| {
            Segmented::new(&p.target, s).width(250.0).show(ui);
        });
    });
    group(ui, |ui| {
        column(ui, 330.0, |ui| {
            if ij_ui::modui::text_button(ui, "Reset measurement").clicked() {
                p.stats.reset.store(true, Ordering::Release);
            }
            ui.add_space(4.0);
            facts(ui, &[("Standard", "ITU-R BS.1770-4, EBU R128"), ("Gates", "\u{2212}70 LUFS, \u{2212}10 LU (range \u{2212}20 LU)"), ("True peak", "4\u{00d7} interpolated")]);
        });
    });
}

impl P {
    /// This instance's own id on the taps (an instance never meters itself through a link).
    fn source_owner(&self) -> InstanceId {
        self.own_id.lock().map(|o| *o).unwrap_or(InstanceId::NONE)
    }
}
