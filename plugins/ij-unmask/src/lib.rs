#![allow(semicolon_in_expressions_from_non_local_macros)] // upstream vst3-sys vtable macro
//! Topology Unmask: shows where this track and another track fight for the same frequencies,
//! as they play. Pick the other track through Topology Link (no routing); Unmask draws both
//! spectra in third-octave bands and marks the bands where each is a real part of its own sound
//! and the two sit at similar levels. The audio passes through untouched.
pub mod masking;

use ij_ui::bench;
use ij_ui::egui::{self, pos2, vec2, Align2, Rect};
use ij_ui::ij_tap::{self, InstanceId, Read, Reader, Target, Taps, NO_TIME};
use ij_ui::link::Eff;
use ij_ui::theme::*;
use ij_ui::{column, facts, group, AtomicF32, EguiState, Segmented};
use masking::{centre, edges, Analyzer, BANDS};
use nih_plug::params::persist::PersistentField;
use nih_plug::prelude::*;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

const RING: usize = 1 << 16;

#[derive(Enum, PartialEq, Clone, Copy)]
enum Averaging {
    #[name = "1 s"]
    Fast,
    #[name = "3 s"]
    Medium,
    #[name = "10 s"]
    Slow,
}
impl Averaging {
    fn seconds(self) -> f32 {
        match self {
            Averaging::Fast => 1.0,
            Averaging::Medium => 3.0,
            Averaging::Slow => 10.0,
        }
    }
}

const ST_NONE: u8 = 0;
const ST_LIVE: u8 = 1;
const ST_WAITING: u8 = 2;
const ST_SILENT: u8 = 3;
const ST_RATE: u8 = 4;

/// What the measuring thread shows.
#[derive(Clone)]
pub struct View {
    own: [f32; BANDS],
    reference: [f32; BANDS],
    fight: [f32; BANDS],
    overall: f32,
}

/// Audio for the analysis (written by the audio thread, read by the measuring thread) and its result.
pub struct Shared {
    reference: Vec<AtomicU32>,
    own: Vec<AtomicU32>,
    written: AtomicU64,
    sr: AtomicF32,
    status: AtomicU8,
    view: Mutex<Option<View>>,
    watching: AtomicBool,
    reset: AtomicBool,
    tau: AtomicF32,
}
impl Default for Shared {
    fn default() -> Self {
        Self {
            reference: (0..RING).map(|_| AtomicU32::new(0)).collect(),
            own: (0..RING).map(|_| AtomicU32::new(0)).collect(),
            written: AtomicU64::new(0),
            sr: AtomicF32::new(48_000.0),
            status: AtomicU8::new(ST_NONE),
            view: Mutex::new(None),
            watching: AtomicBool::new(false),
            reset: AtomicBool::new(false),
            tau: AtomicF32::new(3.0),
        }
    }
}

/// The reference track: one tap of another Topology plugin. Saved as `1|<id>|<tap>|<name>`.
#[derive(Default)]
pub struct RefChoice {
    target: Arc<Target>,
    name: Mutex<String>,
}
impl RefChoice {
    fn pick(&self, id: InstanceId, tap: u32, name: &str) {
        if let Ok(mut n) = self.name.lock() {
            *n = name.chars().take(64).collect();
        }
        self.target.set(id, tap);
        if let Some(t) = Taps::global() {
            self.target.refresh(t);
        }
    }
    fn name(&self) -> String {
        self.name.lock().map(|n| n.clone()).unwrap_or_default()
    }
    fn picked(&self) -> bool {
        !self.target.id().is_none()
    }
}
impl<'a> PersistentField<'a, String> for RefChoice {
    fn set(&self, new_value: String) {
        let f: Vec<&str> = new_value.splitn(4, '|').collect();
        if let ["1", id, tap, name] = f[..] {
            if let (Ok(id), Ok(tap)) = (id.parse::<InstanceId>(), u32::from_str_radix(tap, 16)) {
                if !id.is_none() {
                    self.pick(id, tap, name);
                    return;
                }
            }
        }
        self.target.set(InstanceId::NONE, ij_tap::TAP_IN);
    }
    fn map<F, R>(&self, f: F) -> R
    where
        F: Fn(&String) -> R,
    {
        let text = if self.picked() { format!("1|{}|{:08x}|{}", self.target.id(), self.target.tap(), self.name()) } else { String::new() };
        f(&text)
    }
}

#[derive(Params)]
pub struct P {
    #[persist = "editor-bench"]
    editor: Arc<EguiState>,
    #[persist = "reference"]
    reference: RefChoice,
    shared: Arc<Shared>,
    own_id: Mutex<InstanceId>,
    #[id = "averaging"]
    averaging: EnumParam<Averaging>,
}
impl Default for P {
    fn default() -> Self {
        Self {
            editor: ij_ui::params::editor(1040, 540),
            reference: RefChoice::default(),
            shared: Arc::new(Shared::default()),
            own_id: Mutex::new(InstanceId::NONE),
            averaging: EnumParam::new("Averaging", Averaging::Medium),
        }
    }
}

pub struct UnmaskPlugin {
    /// IJ_TAP_LOG is set (ij_ui::devtap, scripted host tests): measure as if the editor were open
    dev_log: bool,
    params: Arc<P>,
    meters: Arc<ij_ui::Meters>,
    link: Arc<ij_ui::link::PluginLink>,
    link_params: Arc<ij_ui::link::LinkParams>,
    link_audio: ij_ui::link::LinkAudio,
    mods: Arc<ij_ui::mods::Mods>,
    reader: Option<Reader>,
    buf: Vec<f32>,
    sr: f32,
    /// standalone builds only: `IJ_DEMO` plays a made-up bass as this track and a kick plus pad as the
    /// reference, so screenshots show a reading
    #[cfg(feature = "standalone")]
    demo: Option<(u32, u64)>,
}

/// The measuring thread: ten times a second, while the editor is open and the reference plays.
fn keep_measuring(params: &Arc<P>) {
    let weak = Arc::downgrade(params);
    let _ = std::thread::Builder::new().name("topology-unmask".into()).spawn(move || {
        let mut an: Option<(f32, Analyzer)> = None;
        let (mut a, mut b) = (Vec::new(), Vec::new());
        let mut tick = 0u32;
        loop {
            std::thread::sleep(std::time::Duration::from_millis(100));
            let Some(p) = weak.upgrade() else { break };
            tick += 1;
            // developer aid for scripted host tests (ij_ui::devtap): pick by name, log the reading
            if !p.reference.picked() {
                let own = p.own_id.lock().map(|o| *o).unwrap_or(InstanceId::NONE);
                if let Some(s) = ij_ui::devtap::pick("Unmask", own) {
                    p.reference.pick(s.id, s.tap, &s.name);
                }
            }
            if tick % 10 == 0 && ij_ui::devtap::logging() {
                let st = p.shared.status.load(Ordering::Relaxed);
                let v = p.shared.view.lock().ok().and_then(|v| v.clone());
                let line = match v {
                    Some(v) => {
                        let bands: Vec<String> = (0..BANDS)
                            .filter(|&b| v.fight[b] >= 0.25)
                            .map(|b| format!("{:.0}Hz:{:.2}", masking::centre(b), v.fight[b]))
                            .collect();
                        format!("unmask ref={:?} status={st} overall={:.3} fight=[{}]", p.reference.name(), v.overall, bands.join(" "))
                    }
                    None => format!("unmask ref={:?} status={st} no measurement", p.reference.name()),
                };
                ij_ui::devtap::log(&line);
            }
            if tick % 5 == 0 {
                if let (true, Some(t)) = (p.reference.picked(), Taps::global()) {
                    p.reference.target.refresh(t);
                }
            }
            let sh = &p.shared;
            let sr = sh.sr.load();
            if an.as_ref().map_or(true, |x| x.0 != sr) {
                an = Some((sr, Analyzer::new(sr)));
            }
            let az = &mut an.as_mut().unwrap().1;
            if sh.reset.swap(false, Ordering::AcqRel) {
                az.reset();
                if let Ok(mut v) = sh.view.lock() {
                    *v = None;
                }
            }
            let watching = sh.watching.swap(false, Ordering::AcqRel) || ij_ui::devtap::logging();
            if !watching || sh.status.load(Ordering::Relaxed) != ST_LIVE {
                continue;
            }
            let n = az.frame_len();
            let w = sh.written.load(Ordering::Acquire) as usize;
            if w < n {
                continue;
            }
            a.clear();
            b.clear();
            for k in (w - n)..w {
                let i = k & (RING - 1);
                a.push(f32::from_bits(sh.own[i].load(Ordering::Relaxed)));
                b.push(f32::from_bits(sh.reference[i].load(Ordering::Relaxed)));
            }
            az.step(&a, &b, 0.1, sh.tau.load());
            if let Ok(mut v) = sh.view.lock() {
                *v = Some(View { own: az.own, reference: az.reference, fight: az.fight, overall: az.overall() });
            };
        }
    });
}

impl Default for UnmaskPlugin {
    fn default() -> Self {
        let params = Arc::new(P::default());
        let meters = Arc::new(ij_ui::Meters::default());
        let link = ij_ui::link::PluginLink::new(Self::CLAP_ID, Self::NAME, Self::VERSION, params.clone(), Some(meters.clone()));
        link.set_reads_overrides(true);
        let mods = ij_ui::mods::Mods::new(params.clone());
        ij_ui::keep_fresh(&mods);
        keep_measuring(&params);
        let link_params = ij_ui::link::LinkParams::with_mods(params.clone(), link.clone(), mods.clone());
        let link_audio = link.audio();
        Self {
            dev_log: ij_ui::devtap::logging(),
            params,
            meters,
            link,
            link_params,
            link_audio,
            mods,
            reader: None,
            buf: Vec::new(),
            sr: 48_000.0,
            #[cfg(feature = "standalone")]
            demo: std::env::var_os("IJ_DEMO").map(|_| (4242u32, 0u64)),
        }
    }
}

impl Plugin for UnmaskPlugin {
    const NAME: &'static str = "Topology Unmask";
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
                tag: "Masking analyzer",
                blurb: "Shows where this track and a linked track fight for the same frequencies. The audio passes through untouched.",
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
        self.sr = cfg.sample_rate;
        self.params.shared.sr.store(self.sr);
        self.meters.sample_rate.store(self.sr);
        ctx.set_latency_samples(0);
        self.link.activate(ctx.plugin_api(), self.sr, 0);
        self.mods.prepare(self.sr, self.link.id().parse().unwrap_or(InstanceId::NONE), "Unmask");
        self.mods.set_offline(cfg.process_mode == ProcessMode::Offline);
        if let Ok(mut o) = self.params.own_id.lock() {
            *o = self.mods.id();
        }
        self.buf = vec![0.0; (cfg.max_buffer_size as usize).max(64)];
        self.reader = Taps::global().map(|t| Reader::new(t, self.sr));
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
        let (l, r) = (&mut l[0][..], &mut r[0][..]);
        let n = l.len().min(self.buf.len());
        self.mods.publish_in(l, r, time);
        let sh = &self.params.shared;
        sh.tau.store(self.params.averaging.eff().seconds());

        // what this track is measured against, with its own mid signal for the analysis
        #[cfg(feature = "standalone")]
        let demo_status = if let Some((seed, t)) = self.demo.as_mut() {
            let sr = self.sr as f64;
            for i in 0..n {
                *seed ^= *seed << 13;
                *seed ^= *seed >> 17;
                *seed ^= *seed << 5;
                let wn = (*seed as f32 / u32::MAX as f32) * 2.0 - 1.0;
                let ts = *t as f64 / sr;
                let tau = 2.0 * std::f64::consts::PI * ts;
                let beat = (ts * 2.0).fract();
                // this track: a bass at 55 Hz with harmonics up to the low mids
                let bass = 0.30 * (tau * 55.0).sin() + 0.18 * (tau * 110.0).sin() + 0.10 * (tau * 220.0).sin() + 0.05 * (tau * 330.0).sin();
                // the reference: a kick (60 Hz, decaying) and a pad around 200 to 400 Hz and 2 kHz
                // time since the beat, so the kick's pitch drop is a real sweep and not a smear
                let tb = beat * 0.5;
                let kick = (-tb * 36.0).exp() * (2.0 * std::f64::consts::PI * (60.0 * tb + 1.2 * (1.0 - (-tb * 50.0).exp()))).sin();
                let pad = 0.08 * (tau * 196.0).sin() + 0.08 * (tau * 294.0).sin() + 0.05 * (tau * 2000.0).sin();
                l[i] = bass as f32 + 0.005 * wn;
                r[i] = l[i];
                self.buf[i] = (0.5 * kick + pad) as f32 + 0.01 * wn;
                *t += 1;
            }
            if let Ok(mut nm) = self.params.reference.name.lock() {
                *nm = "Drums \u{00b7} out (demo)".into();
            }
            Some(ST_LIVE)
        } else {
            None
        };
        #[cfg(not(feature = "standalone"))]
        let demo_status: Option<u8> = None;
        let status = if let Some(st) = demo_status {
            st
        } else if self.params.reference.picked() {
            match self.reader.as_mut() {
                Some(rd) => {
                    rd.follow(&self.params.reference.target);
                    match rd.read(&mut self.buf[..n], time) {
                        Read::Aligned | Read::Latest => ST_LIVE,
                        Read::Stale => ST_SILENT,
                        Read::RateMismatch => ST_RATE,
                        Read::Gone => ST_WAITING,
                    }
                }
                None => ST_WAITING,
            }
        } else {
            ST_NONE
        };
        sh.status.store(status, Ordering::Relaxed);
        if status == ST_LIVE && (self.params.editor.is_open() || self.dev_log) {
            let w = sh.written.load(Ordering::Relaxed) as usize;
            for i in 0..n {
                let k = (w + i) & (RING - 1);
                sh.reference[k].store(self.buf[i].to_bits(), Ordering::Relaxed);
                sh.own[k].store((0.5 * (l[i] + r[i])).to_bits(), Ordering::Relaxed);
            }
            sh.written.store((w + n) as u64, Ordering::Release);
            sh.watching.store(true, Ordering::Release);
        }
        self.mods.publish_out(l, r, time);
        self.link_audio.output(&[&l[..], &r[..]]);
        if self.params.editor.is_open() || self.link.linked() {
            self.meters.set_input_peak(l, r);
            self.meters.set_output_peak(l, r);
        }
        ProcessStatus::Normal
    }
}

impl ClapPlugin for UnmaskPlugin {
    const CLAP_ID: &'static str = "com.topologyaudio.unmask";
    const CLAP_DESCRIPTION: Option<&'static str> = Some("Shows where two tracks fight for the same frequencies");
    const CLAP_MANUAL_URL: Option<&'static str> = None;
    const CLAP_SUPPORT_URL: Option<&'static str> = None;
    const CLAP_FEATURES: &'static [ClapFeature] = &[ClapFeature::AudioEffect, ClapFeature::Stereo, ClapFeature::Analyzer, ClapFeature::Mixing];
}
impl Vst3Plugin for UnmaskPlugin {
    const VST3_CLASS_ID: [u8; 16] = *b"TopologyUnmask01";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] = &[Vst3SubCategory::Fx, Vst3SubCategory::Analyzer];
}
nih_export_clap!(UnmaskPlugin);
nih_export_vst3!(UnmaskPlugin);

// ---------- editor ----------

fn hz_text(hz: f32) -> String {
    if hz >= 1000.0 {
        let k = hz / 1000.0;
        if (k - k.round()).abs() < 0.05 { format!("{k:.0} kHz") } else { format!("{k:.1} kHz") }
    } else {
        format!("{hz:.0} Hz")
    }
}

fn display(ui: &mut egui::Ui, r: Rect, p: &P) {
    let sh = &p.shared;
    let painter = ui.painter().clone();
    let pad = 14.0;
    let left = Rect::from_min_size(r.min, vec2(312.0, r.height()));
    let (what, col) = match sh.status.load(Ordering::Relaxed) {
        ST_NONE => ("none picked".to_string(), MUTED),
        ST_LIVE => (format!("{} \u{00b7} playing", p.reference.name()), SIGNAL),
        ST_SILENT => (format!("{} \u{00b7} silent", p.reference.name()), MUTED),
        ST_RATE => (format!("{} \u{00b7} sample rates differ", p.reference.name()), WARNING),
        _ => (format!("{} \u{00b7} not found", p.reference.name()), WARNING),
    };
    let g = ij_ui::widgets::spaced(ui, "AGAINST", label_font(), MUTED, 0.1);
    let gw = g.size().x;
    painter.galley(pos2(left.left() + pad, left.top() + 17.0), g, MUTED);
    painter.text(pos2(left.left() + pad + gw + 10.0, left.top() + 23.0), Align2::LEFT_CENTER, what, num_font(11.0), col);
    let v = sh.view.lock().ok().and_then(|g| g.clone());
    let x0 = left.left() + pad;
    let mut y = left.top() + 44.0;
    let body = egui::FontId::new(11.0, egui::FontFamily::Proportional);
    match &v {
        Some(v) => {
            let pct = v.overall * 100.0;
            let c = if pct > 40.0 { WARNING } else { TEXT };
            y += bench::readout(ui, pos2(x0, y), 280.0, "Overlap", &format!("{pct:.0}"), "%", true, c);
            let lab = ij_ui::widgets::spaced(ui, "FIGHT MOST AT", label_font(), MUTED, 0.1);
            painter.galley(pos2(x0, y), lab, MUTED);
            y += 20.0;
            let mut order: Vec<usize> = (0..BANDS).filter(|&b| v.fight[b] > 0.3).collect();
            order.sort_by(|a, b| v.fight[*b].partial_cmp(&v.fight[*a]).unwrap_or(std::cmp::Ordering::Equal));
            if order.is_empty() {
                painter.text(pos2(x0, y), Align2::LEFT_TOP, "No band where both are strong and level with each other.", body.clone(), MUTED);
                y += 18.0;
            }
            for &b in order.iter().take(4) {
                let who = if v.own[b] > v.reference[b] + 1.5 { "this track louder" } else if v.reference[b] > v.own[b] + 1.5 { "the other louder" } else { "level" };
                painter.text(pos2(x0, y), Align2::LEFT_TOP, hz_text(centre(b)), egui::FontId::new(13.0, mono_medium()), TEXT);
                painter.text(pos2(x0 + 84.0, y + 1.0), Align2::LEFT_TOP, format!("{:.0} %", v.fight[b] * 100.0), num_font(11.0), WARNING);
                painter.text(pos2(x0 + 136.0, y + 1.0), Align2::LEFT_TOP, who, body.clone(), MUTED);
                y += 20.0;
            }
            if let Some(&b) = order.first() {
                let tip = format!(
                    "Make room for one of them around {}: a cut of 2 to 3 dB there, or key Spacemaker on this track from the other.",
                    hz_text(centre(b))
                );
                let job = egui::text::LayoutJob::simple(tip, body.clone(), MUTED, 284.0);
                let gal = ui.fonts(|f| f.layout_job(job));
                painter.galley(pos2(x0, y + 6.0), gal, MUTED);
            }
        }
        None => {
            bench::readout(ui, pos2(x0, y), 280.0, "Overlap", "\u{2014}", "", true, MUTED);
            let msg = if p.reference.picked() { "Play both tracks. The bands they share fill in as they play." } else { "Pick the other track: any track with a Topology plugin on it." };
            painter.text(pos2(x0, y + 60.0), Align2::LEFT_TOP, msg, body, MUTED);
        }
    }
    painter.vline(left.right(), r.y_range(), egui::Stroke::new(1.0_f32, EDGE));
    let plot = Rect::from_min_max(pos2(left.right(), r.top()), r.max);
    let (own, rf, bars): (Vec<[f32; 2]>, Vec<[f32; 2]>, Vec<(f32, f32, f32)>) = match &v {
        Some(v) => (
            (0..BANDS).map(|b| [centre(b), v.own[b]]).collect(),
            (0..BANDS).map(|b| [centre(b), v.reference[b]]).collect(),
            (0..BANDS).map(|b| { let (lo, hi) = edges(b); (lo, hi, v.fight[b]) }).collect(),
        ),
        None => (Vec::new(), Vec::new(), Vec::new()),
    };
    bench::spectra(
        ui,
        plot,
        "Third-octave bands \u{00b7} dB",
        (-72.0, 0.0),
        12.0,
        &[(&own, accent(ui.ctx()), false, "This track"), (&rf, ANALYSIS, true, "The other"), (&[], WARNING, false, "Overlap")],
        &bars,
    );
}

fn strip(ui: &mut egui::Ui, s: &ParamSetter, p: &P) {
    group(ui, |ui| {
        column(ui, 250.0, |ui| {
            let g = ij_ui::widgets::spaced(ui, "THE OTHER TRACK", label_font(), MUTED, 0.1);
            let (rr, _) = ui.allocate_exact_size(g.size(), egui::Sense::hover());
            ui.painter().galley(rr.min, g, MUTED);
            ui.add_space(4.0);
            let label = if p.reference.picked() { p.reference.name() } else { "Pick a track\u{2026}".to_string() };
            ui.menu_button(egui::RichText::new(label).font(egui::FontId::new(12.0, medium())), |ui| {
                ui.set_min_width(240.0);
                let Some(taps) = Taps::global() else {
                    ui.label("Topology Link is not available on this computer.");
                    return;
                };
                let me = p.own_id.lock().map(|o| *o).unwrap_or(InstanceId::NONE);
                let mut list = taps.sources();
                list.retain(|x| x.id != me && x.active);
                list.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
                if list.is_empty() {
                    ui.label(egui::RichText::new("No other Topology plugin is playing audio. Put one on the other track and press play.").color(MUTED));
                }
                for x in &list {
                    if ui.button(&x.name).clicked() {
                        p.reference.pick(x.id, x.tap, &x.name);
                        p.shared.reset.store(true, Ordering::Release);
                        ui.close_menu();
                    }
                }
            });
        });
    });
    group(ui, |ui| {
        column(ui, 220.0, |ui| {
            Segmented::new(&p.averaging, s).width(220.0).show(ui);
        });
    });
    group(ui, |ui| {
        column(ui, 330.0, |ui| {
            if ij_ui::modui::text_button(ui, "Start again").clicked() {
                p.shared.reset.store(true, Ordering::Release);
            }
            ui.add_space(4.0);
            facts(ui, &[("Bands", "31 third-octave, 20 Hz to 20 kHz"), ("Overlap", "both within 30 dB of their peak, levels close")]);
        });
    });
}
