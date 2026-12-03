#![allow(semicolon_in_expressions_from_non_local_macros)] // upstream vst3-sys vtable macro
//! Topology Mono: what each band of this track loses when it is played in mono (phones held to
//! one ear, club and PA systems, a phone speaker), and two transparent fixes: the low end made
//! mono below a frequency, and overall width. With both neutral the audio passes bit for bit.
pub mod dsp;

use dsp::{centre, edges, Analyzer, Mono, MonoParams, BANDS};
use ij_ui::bench;
use ij_ui::egui::{self, pos2, vec2, Align2, Rect};
use ij_ui::ij_tap::{InstanceId, NO_TIME};
use ij_ui::link::Eff;
use ij_ui::theme::*;
use ij_ui::{column, facts, group, AtomicF32, EguiState, Knob};
use nih_plug::prelude::*;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

const RING: usize = 1 << 16;

#[derive(Clone)]
pub struct View {
    stereo: [f32; BANDS],
    mono: [f32; BANDS],
    loss: [f32; BANDS],
    correlation: f32,
}

pub struct Shared {
    l: Vec<AtomicU32>,
    r: Vec<AtomicU32>,
    written: AtomicU64,
    sr: AtomicF32,
    view: Mutex<Option<View>>,
    watching: AtomicBool,
}
impl Default for Shared {
    fn default() -> Self {
        Self {
            l: (0..RING).map(|_| AtomicU32::new(0)).collect(),
            r: (0..RING).map(|_| AtomicU32::new(0)).collect(),
            written: AtomicU64::new(0),
            sr: AtomicF32::new(48_000.0),
            view: Mutex::new(None),
            watching: AtomicBool::new(false),
        }
    }
}

#[derive(Params)]
pub struct P {
    #[persist = "editor-bench"]
    editor: Arc<EguiState>,
    shared: Arc<Shared>,
    #[id = "monobelow"]
    mono_below: FloatParam,
    #[id = "width"]
    width: FloatParam,
}
impl Default for P {
    fn default() -> Self {
        Self {
            editor: ij_ui::params::editor(1040, 572),
            shared: Arc::new(Shared::default()),
            mono_below: ij_ui::params::hz_or_off(ij_ui::params::centred("Mono Below", 0.0, 0.0, 400.0, 120.0), 0.0),
            width: FloatParam::new("Width", 100.0, FloatRange::Linear { min: 0.0, max: 200.0 }).with_unit(" %").with_value_to_string(formatters::v2s_f32_rounded(0)),
        }
    }
}
impl P {
    fn to_dsp(&self) -> MonoParams {
        let f = self.mono_below.eff() as f64;
        MonoParams { mono_below_hz: if f < 20.0 { 0.0 } else { f }, width: self.width.eff() as f64 / 100.0 }
    }
}

pub struct MonoPlugin {
    params: Arc<P>,
    meters: Arc<ij_ui::Meters>,
    link: Arc<ij_ui::link::PluginLink>,
    link_params: Arc<ij_ui::link::LinkParams>,
    link_audio: ij_ui::link::LinkAudio,
    mods: Arc<ij_ui::mods::Mods>,
    dsp: Box<Mono>,
    last: Option<MonoParams>,
    /// standalone builds only: `IJ_DEMO` plays a made-up mix with a wide pad and a phasey synth
    #[cfg(feature = "standalone")]
    demo: Option<(u32, u64)>,
}

/// The measuring thread: ten times a second while the editor is open.
fn keep_measuring(params: &Arc<P>) {
    let weak = Arc::downgrade(params);
    let _ = std::thread::Builder::new().name("topology-mono".into()).spawn(move || {
        let mut an: Option<(f32, Analyzer)> = None;
        let (mut a, mut b) = (Vec::new(), Vec::new());
        loop {
            std::thread::sleep(std::time::Duration::from_millis(100));
            let Some(p) = weak.upgrade() else { break };
            let sh = &p.shared;
            let sr = sh.sr.load();
            if an.as_ref().map_or(true, |x| x.0 != sr) {
                an = Some((sr, Analyzer::new(sr)));
            }
            let az = &mut an.as_mut().unwrap().1;
            if !sh.watching.swap(false, Ordering::AcqRel) {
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
                a.push(f32::from_bits(sh.l[i].load(Ordering::Relaxed)));
                b.push(f32::from_bits(sh.r[i].load(Ordering::Relaxed)));
            }
            az.step(&a, &b, 0.1);
            let (sl, sr2, slr) = a.iter().zip(&b).fold((0.0f64, 0.0f64, 0.0f64), |acc, (x, y)| {
                (acc.0 + (*x as f64).powi(2), acc.1 + (*y as f64).powi(2), acc.2 + (*x as f64) * (*y as f64))
            });
            let corr = if sl * sr2 > 1e-18 { (slr / (sl * sr2).sqrt()) as f32 } else { 0.0 };
            if let Ok(mut v) = sh.view.lock() {
                *v = Some(View { stereo: az.stereo, mono: az.mono, loss: az.loss(), correlation: corr });
            };
        }
    });
}

impl Default for MonoPlugin {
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
            params,
            meters,
            link,
            link_params,
            link_audio,
            mods,
            dsp: Box::default(),
            last: None,
            #[cfg(feature = "standalone")]
            demo: std::env::var_os("IJ_DEMO").map(|_| (99u32, 0u64)),
        }
    }
}

impl Plugin for MonoPlugin {
    const NAME: &'static str = "Topology Mono";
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
                tag: "Mono check",
                blurb: "What each band loses in mono, the low end made mono, and width. Neutral settings pass the audio bit for bit.",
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
        self.dsp.prepare(sr as f64);
        let p = self.params.to_dsp();
        self.dsp.set_params(p);
        self.dsp.reset();
        self.last = Some(p);
        self.params.shared.sr.store(sr);
        self.meters.sample_rate.store(sr);
        ctx.set_latency_samples(0);
        self.link.activate(ctx.plugin_api(), sr, 0);
        self.mods.prepare(sr, self.link.id().parse().unwrap_or(InstanceId::NONE), "Mono");
        self.mods.set_offline(cfg.process_mode == ProcessMode::Offline);
        true
    }
    fn reset(&mut self) {
        self.dsp.reset();
    }
    fn process(&mut self, buffer: &mut Buffer, _: &mut AuxiliaryBuffers, ctx: &mut impl ProcessContext<Self>) -> ProcessStatus {
        let time = {
            let t = ctx.transport();
            if t.playing { t.pos_samples().unwrap_or(NO_TIME) } else { NO_TIME }
        };
        let ch = buffer.as_slice();
        if ch.len() < 2 {
            return ProcessStatus::Normal;
        }
        self.link_audio.input(&*ch);
        let (l, r) = ch.split_at_mut(1);
        let (l, r) = (&mut l[0][..], &mut r[0][..]);
        #[cfg(feature = "standalone")]
        if let Some((seed, t)) = self.demo.as_mut() {
            let sr = self.meters.sample_rate.load().max(8000.0) as f64;
            for i in 0..l.len() {
                *seed ^= *seed << 13;
                *seed ^= *seed >> 17;
                *seed ^= *seed << 5;
                let wn = (*seed as f32 / u32::MAX as f32) * 2.0 - 1.0;
                let tau = 2.0 * std::f64::consts::PI * (*t as f64 / sr);
                // centred bass and lead, a wide pad (uncorrelated noise band), and a synth whose
                // two channels are 180 degrees apart around 2 kHz (the classic mono disaster)
                let centre_sig = 0.25 * (tau * 55.0).sin() + 0.12 * (tau * 440.0).sin();
                let synth = 0.12 * (tau * 2000.0).sin();
                let pad = 0.05 * wn as f64;
                l[i] = (centre_sig + synth + pad) as f32;
                r[i] = (centre_sig - synth - pad * 0.3) as f32;
                *t += 1;
            }
        }
        self.mods.publish_in(l, r, time);
        let sh = &self.params.shared;
        if self.params.editor.is_open() {
            // the input, before any change: the check is about the track as it arrives
            let w = sh.written.load(Ordering::Relaxed) as usize;
            for i in 0..l.len() {
                let k = (w + i) & (RING - 1);
                sh.l[k].store(l[i].to_bits(), Ordering::Relaxed);
                sh.r[k].store(r[i].to_bits(), Ordering::Relaxed);
            }
            sh.written.store((w + l.len()) as u64, Ordering::Release);
            sh.watching.store(true, Ordering::Release);
        }
        // with a link or humanize route in effect, chunks of 64 samples so the controls glide
        let n = l.len();
        let mut at = 0;
        loop {
            let moving = self.mods.active();
            let len = if moving { (n - at).min(64) } else { n - at };
            if moving {
                self.mods.advance(len, if time == NO_TIME { NO_TIME } else { time + at as i64 });
            }
            let p = {
                let _scope = self.link.scope();
                let _mods = self.mods.scope();
                self.params.to_dsp()
            };
            if self.last != Some(p) {
                self.dsp.set_params(p);
                self.last = Some(p);
            }
            self.dsp.process(&mut l[at..at + len], &mut r[at..at + len]);
            at += len;
            if at >= n {
                break;
            }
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

impl ClapPlugin for MonoPlugin {
    const CLAP_ID: &'static str = "com.topologyaudio.mono";
    const CLAP_DESCRIPTION: Option<&'static str> = Some("Mono compatibility check, low-end mono and width");
    const CLAP_MANUAL_URL: Option<&'static str> = None;
    const CLAP_SUPPORT_URL: Option<&'static str> = None;
    const CLAP_FEATURES: &'static [ClapFeature] = &[ClapFeature::AudioEffect, ClapFeature::Stereo, ClapFeature::Analyzer, ClapFeature::Mastering];
}
impl Vst3Plugin for MonoPlugin {
    const VST3_CLASS_ID: [u8; 16] = *b"TopologyMono0001";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] = &[Vst3SubCategory::Fx, Vst3SubCategory::Spatial, Vst3SubCategory::Analyzer];
}
nih_export_clap!(MonoPlugin);
nih_export_vst3!(MonoPlugin);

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
    let v = sh.view.lock().ok().and_then(|g| g.clone());
    let x0 = left.left() + pad;
    let mut y = left.top() + 16.0;
    let body = egui::FontId::new(11.0, egui::FontFamily::Proportional);
    let g = ij_ui::widgets::spaced(ui, "THIS TRACK IN MONO \u{00b7} BEFORE THE CHANGES", label_font(), MUTED, 0.1);
    painter.galley(pos2(x0, y), g, MUTED);
    y += 28.0;
    match &v {
        Some(v) => {
            let worst = (0..BANDS).max_by(|a, b| v.loss[*a].partial_cmp(&v.loss[*b]).unwrap_or(std::cmp::Ordering::Equal)).unwrap_or(0);
            let wl = v.loss[worst];
            let col = if wl > 6.0 { CRITICAL } else if wl > 3.5 { WARNING } else { TEXT };
            y += bench::readout(ui, pos2(x0, y), 280.0, "Largest loss", &format!("{:.1}", -wl), "dB", true, col);
            painter.text(pos2(x0, y - 3.0), Align2::LEFT_BOTTOM, if wl > 0.5 { format!("at {}", hz_text(centre(worst))) } else { "nothing lost".into() }, num_font(10.0), MUTED);
            y += 10.0;
            let h = bench::readout(ui, pos2(x0, y), 280.0, "Correlation", &format!("{:+.2}", v.correlation), "", false, if v.correlation < 0.0 { WARNING } else { TEXT });
            y += h;
            let mut bad: Vec<usize> = (0..BANDS).filter(|&b| v.loss[b] > 3.5).collect();
            bad.sort_by(|a, b| v.loss[*b].partial_cmp(&v.loss[*a]).unwrap_or(std::cmp::Ordering::Equal));
            let text = if bad.is_empty() {
                "No band drops more than 3.5 dB in mono (uncorrelated stereo drops 3 dB).".to_string()
            } else {
                let list: Vec<String> = bad.iter().take(3).map(|b| format!("{} ({:.0} dB)", hz_text(centre(*b)), v.loss[*b])).collect();
                format!("Drops in mono: {}. Look for a stereo widener, a phase-flipped layer or a delay between the channels there.", list.join(", "))
            };
            let job = egui::text::LayoutJob::simple(text, body, MUTED, 284.0);
            let gal = ui.fonts(|f| f.layout_job(job));
            painter.galley(pos2(x0, y + 2.0), gal, MUTED);
        }
        None => {
            bench::readout(ui, pos2(x0, y), 280.0, "Largest loss", "\u{2014}", "", true, MUTED);
            painter.text(pos2(x0, y + 60.0), Align2::LEFT_TOP, "Play the track. The check fills in as it plays.", body, MUTED);
        }
    }
    painter.vline(left.right(), r.y_range(), egui::Stroke::new(1.0_f32, EDGE));
    let plot = Rect::from_min_max(pos2(left.right(), r.top()), r.max);
    let (st, mo, bars): (Vec<[f32; 2]>, Vec<[f32; 2]>, Vec<(f32, f32, f32)>) = match &v {
        Some(v) => (
            (0..BANDS).map(|b| [centre(b), v.stereo[b]]).collect(),
            (0..BANDS).map(|b| [centre(b), v.mono[b]]).collect(),
            (0..BANDS).map(|b| { let (lo, hi) = edges(b); (lo, hi, (v.loss[b] / 12.0).clamp(0.0, 1.0)) }).collect(),
        ),
        None => (Vec::new(), Vec::new(), Vec::new()),
    };
    bench::spectra(
        ui,
        plot,
        "Third-octave bands \u{00b7} dB",
        (-72.0, 0.0),
        12.0,
        &[(&st, accent(ui.ctx()), false, "Stereo"), (&mo, ANALYSIS, true, "Mono sum"), (&[], WARNING, false, "Lost in mono")],
        &bars,
    );
}

fn strip(ui: &mut egui::Ui, s: &ParamSetter, p: &P) {
    group(ui, |ui| {
        Knob::new(&p.mono_below, s).dial().marks(&[0.0, 60.0, 120.0, 250.0, 400.0]).show(ui);
        Knob::new(&p.width, s).dial().marks(&[0.0, 50.0, 100.0, 150.0, 200.0]).show(ui);
    });
    group(ui, |ui| {
        column(ui, 420.0, |ui| {
            facts(
                ui,
                &[
                    ("Mono below", "side removed under the frequency, 24 dB/oct; the mid untouched"),
                    ("Width", "side level, 0 % mono to 200 %"),
                    ("Check", "measured on the input, before the changes"),
                    ("Latency", "none"),
                ],
            );
        });
    });
}
