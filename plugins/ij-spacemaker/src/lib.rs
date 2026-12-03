#![allow(semicolon_in_expressions_from_non_local_macros)] // upstream vst3-sys vtable macro
//! Topology Spacemaker: a dynamic EQ that carves room for a key. Put it on the track that should make room and route the
//! lead (vocal, kick, voice-over) into its sidechain, or switch the key to Self to tame the track's own peaks, or to
//! Link to take the key from another IronJaw plugin with nothing routed in the DAW (see link.rs).
//! See dsp.rs for the engine.
pub mod dsp;
pub mod link;

use dsp::{Engine, Monitor, Target, BAND_CHOICES, MAX_BANDS};
use ij_ui::egui::{self, pos2, vec2, Align2, Color32, CornerRadius, FontId, Rect, Sense, Stroke};
use ij_ui::theme::*;
use ij_ui::widgets::spaced;
use ij_ui::{column, group, strip_row, AtomicF32, EguiState, Knob, Segmented};
use ij_ui::link::Eff;
use nih_plug::prelude::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

const EDITOR_W: u32 = 1084;
const EDITOR_H: u32 = 660;
const DISPLAY_H: f32 = 214.0;
/// LED rows of the band display: cut hangs from the top (2 dB each), key level stands below (10 dB each).
const CUT_ROWS: usize = 12;
const CUT_DB_PER_ROW: f32 = 2.0;
const KEY_ROWS: usize = 6;
const KEY_FLOOR_DB: f32 = -60.0;
const KEY_DB_PER_ROW: f32 = 10.0;

/// Per-band numbers the audio thread hands to the editor.
pub struct BandMeters {
    n: AtomicUsize,
    cut: [AtomicF32; MAX_BANDS],
    key: [AtomicF32; MAX_BANDS],
    freq: [AtomicF32; MAX_BANDS],
}

impl Default for BandMeters {
    fn default() -> Self {
        let d = dsp::Params::default();
        let (f, _) = dsp::layout(d.low_hz, d.high_hz, d.bands, 48_000.0);
        Self {
            n: AtomicUsize::new(d.bands),
            cut: std::array::from_fn(|_| AtomicF32::new(0.0)),
            key: std::array::from_fn(|_| AtomicF32::new(-200.0)),
            freq: std::array::from_fn(|i| AtomicF32::new(f[i] as f32)),
        }
    }
}

// ---------- parameters ----------

/// A parameter stored as a 0..1 position on a logarithmic scale and shown in its real unit.
fn log_param(name: &str, min: f32, max: f32, default: f32, fmt: fn(f32) -> String) -> FloatParam {
    let span = (max / min).ln();
    FloatParam::new(name, (default / min).ln() / span, FloatRange::Linear { min: 0.0, max: 1.0 })
        .with_value_to_string(Arc::new(move |n| fmt(min * (n * span).exp())))
        .with_string_to_value(Arc::new(move |s| parse_number(s).map(|v| ((v.clamp(min, max) / min).ln() / span).clamp(0.0, 1.0))))
}

/// The 0..1 position of a value on a [`log_param`] dial (for its numerals).
fn to_log(v: f32, min: f32, max: f32) -> f32 {
    ((v / min).ln() / (max / min).ln()).clamp(0.0, 1.0)
}
fn from_log(n: f32, min: f32, max: f32) -> f64 {
    (min as f64) * ((n.clamp(0.0, 1.0) as f64) * ((max / min) as f64).ln()).exp()
}

/// "250", "250 Hz", "2.5k", "2.5 kHz", "30 ms" -> number in the base unit.
fn parse_number(s: &str) -> Option<f32> {
    let t = s.trim().to_lowercase();
    let digits: String = t.chars().take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-' || *c == '+').collect();
    let unit = t[digits.len()..].trim();
    // "k" / "khz" scale by 1000, and so does a bare "s" (seconds, for the time dials that work in ms)
    let scale = if unit.starts_with('k') || unit == "s" || unit == "sec" { 1000.0 } else { 1.0 };
    digits.parse::<f32>().ok().map(|v| v * scale)
}

fn fmt_hz(v: f32) -> String {
    if v >= 9995.0 {
        format!("{:.1} kHz", v / 1000.0)
    } else if v >= 999.5 {
        format!("{:.2} kHz", v / 1000.0)
    } else if v >= 99.95 {
        format!("{v:.0} Hz")
    } else {
        format!("{v:.1} Hz")
    }
}

fn fmt_ms(v: f32) -> String {
    if v >= 99.95 {
        format!("{v:.0} ms")
    } else if v >= 9.995 {
        format!("{v:.1} ms")
    } else {
        format!("{v:.2} ms")
    }
}

#[derive(Enum, PartialEq, Clone, Copy)]
pub enum Bands {
    #[name = "8"]
    B8,
    #[name = "16"]
    B16,
    #[name = "24"]
    B24,
    #[name = "32"]
    B32,
    #[name = "48"]
    B48,
}

#[derive(Enum, PartialEq, Clone, Copy)]
pub enum Source {
    #[name = "Sidechain"]
    Sidechain,
    #[name = "Self"]
    SelfKey,
    /// another IronJaw plugin's tap, picked in the editor
    #[name = "Link"]
    Link,
}

#[derive(Enum, PartialEq, Clone, Copy)]
pub enum ApplyTo {
    #[name = "Stereo"]
    Stereo,
    #[name = "Mid"]
    Mid,
    #[name = "Side"]
    Side,
}

#[derive(Enum, PartialEq, Clone, Copy)]
pub enum Listen {
    #[name = "Output"]
    Output,
    #[name = "Delta"]
    Delta,
    #[name = "Key"]
    Key,
}

const LOW_MIN: f32 = 20.0;
const LOW_MAX: f32 = 20000.0;
const ATTACK_MIN: f32 = 0.5;
const ATTACK_MAX: f32 = 200.0;
const RELEASE_MIN: f32 = 5.0;
const RELEASE_MAX: f32 = 2000.0;

#[derive(Params)]
pub struct P {
    // a new key: windows saved in the first layout's size are not restored into this one
    #[persist = "editor-bench"]
    editor: Arc<EguiState>,
    /// not a parameter: the band display's numbers
    bands_meter: Arc<BandMeters>,
    /// which IronJaw source the Link key listens to
    #[persist = "link"]
    link: link::LinkChoice,

    #[id = "depth"]
    depth: FloatParam,
    #[id = "thresh"]
    threshold: FloatParam,
    #[id = "ratio"]
    ratio: FloatParam,
    #[id = "attack"]
    attack: FloatParam,
    #[id = "release"]
    release: FloatParam,
    #[id = "lookahead"]
    lookahead: FloatParam,
    #[id = "low"]
    low: FloatParam,
    #[id = "high"]
    high: FloatParam,
    #[id = "bands"]
    bands: EnumParam<Bands>,
    #[id = "tilt"]
    tilt: FloatParam,
    #[id = "spread"]
    spread: FloatParam,
    #[id = "source"]
    source: EnumParam<Source>,
    #[id = "apply"]
    apply: EnumParam<ApplyTo>,
    #[id = "listen"]
    listen: EnumParam<Listen>,
    #[id = "mix"]
    mix: FloatParam,
    #[id = "output"]
    output: FloatParam,
}

impl Default for P {
    fn default() -> Self {
        let d = dsp::Params::default();
        Self {
            editor: ij_ui::params::editor(EDITOR_W, EDITOR_H),
            bands_meter: Arc::new(BandMeters::default()),
            link: link::LinkChoice::default(),
            depth: FloatParam::new("Depth", d.depth_db as f32, FloatRange::Linear { min: 0.0, max: dsp::MAX_DEPTH_DB as f32 })
                .with_unit(" dB")
                .with_value_to_string(formatters::v2s_f32_rounded(1)),
            threshold: ij_ui::params::db("Threshold", d.threshold_db as f32, -60.0, 0.0),
            ratio: ij_ui::params::centred("Ratio", d.ratio as f32, 1.0, 20.0, 4.0)
                .with_value_to_string(Arc::new(|v| if v >= 9.95 { format!("{v:.0} : 1") } else { format!("{v:.1} : 1") }))
                .with_string_to_value(Arc::new(|s| parse_number(s.split(':').next().unwrap_or(s)))),
            attack: log_param("Attack", ATTACK_MIN, ATTACK_MAX, d.attack_ms as f32, fmt_ms),
            release: log_param("Release", RELEASE_MIN, RELEASE_MAX, d.release_ms as f32, fmt_ms),
            lookahead: FloatParam::new("Lookahead", 0.0, FloatRange::Linear { min: 0.0, max: dsp::MAX_LOOKAHEAD_MS as f32 })
                .with_unit(" ms")
                .with_step_size(0.1)
                .with_value_to_string(formatters::v2s_f32_rounded(1))
                // changing it moves the latency the host compensates for: a setting, not something to automate
                .non_automatable(),
            low: log_param("Low", LOW_MIN, LOW_MAX, d.low_hz as f32, fmt_hz),
            high: log_param("High", LOW_MIN, LOW_MAX, d.high_hz as f32, fmt_hz),
            bands: EnumParam::new("Bands", Bands::B32).non_automatable(),
            tilt: FloatParam::new("Tilt", 0.0, FloatRange::Linear { min: -3.0, max: 3.0 })
                .with_unit(" dB/oct")
                .with_step_size(0.1)
                .with_value_to_string(Arc::new(|v| if v.abs() < 0.05 { "0.0".into() } else { format!("{v:+.1}") })),
            spread: ij_ui::params::percent("Spread", (d.spread * 100.0) as f32),
            source: EnumParam::new("Key Source", Source::Sidechain),
            apply: EnumParam::new("Apply To", ApplyTo::Stereo),
            listen: EnumParam::new("Listen", Listen::Output),
            mix: ij_ui::params::percent("Mix", 100.0),
            output: ij_ui::params::db("Output", 0.0, -12.0, 12.0),
        }
    }
}

impl P {
    fn to_dsp(&self) -> dsp::Params {
        dsp::Params {
            depth_db: self.depth.eff() as f64,
            threshold_db: self.threshold.eff() as f64,
            ratio: self.ratio.eff() as f64,
            attack_ms: from_log(self.attack.eff(), ATTACK_MIN, ATTACK_MAX),
            release_ms: from_log(self.release.eff(), RELEASE_MIN, RELEASE_MAX),
            lookahead_ms: self.lookahead.eff() as f64,
            low_hz: from_log(self.low.eff(), LOW_MIN, LOW_MAX),
            high_hz: from_log(self.high.eff(), LOW_MIN, LOW_MAX),
            bands: BAND_CHOICES[self.bands.eff() as usize],
            tilt_db_oct: self.tilt.eff() as f64,
            spread: self.spread.eff() as f64 / 100.0,
            self_key: self.source.eff() == Source::SelfKey,
            target: match self.apply.eff() {
                ApplyTo::Stereo => Target::Stereo,
                ApplyTo::Mid => Target::Mid,
                ApplyTo::Side => Target::Side,
            },
            monitor: match self.listen.eff() {
                Listen::Output => Monitor::Output,
                Listen::Delta => Monitor::Delta,
                Listen::Key => Monitor::Key,
            },
            mix: self.mix.eff() as f64 / 100.0,
            output_db: self.output.eff() as f64,
        }
    }
}

// ---------- plugin ----------

pub struct SpacemakerPlugin {
    params: Arc<P>,
    meters: Arc<ij_ui::Meters>,
    engine: Box<Engine>,
    /// the Link key source: another IronJaw plugin's tap (the field `link` below is the hub connection)
    tap: link::LinkKey,
    /// Link is the key source in effect (read with the other parameters, inside the hub scope)
    tap_linked: bool,
    rate: f32,
    latency: u32,
    shown_cut: [f32; MAX_BANDS],
    #[cfg(feature = "standalone")]
    demo: Option<Demo>,
    link: Arc<ij_ui::link::PluginLink>,
    link_params: Arc<ij_ui::link::LinkParams>,
    link_audio: ij_ui::link::LinkAudio,
    /// per-dial links to other instances and humanize (ij-ui mods.rs)
    mods: Arc<ij_ui::mods::Mods>,
}

impl Default for SpacemakerPlugin {
    fn default() -> Self {
        let meters = ij_ui::Meters::default();
        meters.gr_db.store(0.0);
        let params = Arc::new(P::default());
        let meters = Arc::new(meters);
        let link = ij_ui::link::PluginLink::new(Self::CLAP_ID, Self::NAME, Self::VERSION, params.clone(), Some(meters.clone()));
        // to_dsp reads parameters through .eff(), so hub values reach the DSP
        link.set_reads_overrides(true);
        let mods = ij_ui::mods::Mods::new(params.clone());
        ij_ui::keep_fresh(&mods);
        let link_params = ij_ui::link::LinkParams::with_mods(params.clone(), link.clone(), mods.clone());
        let link_audio = link.audio();
        Self {
            mods,
            tap: link::LinkKey::new(params.link.clone()),
            tap_linked: false,
            params,
            meters,
            link,
            link_params,
            link_audio,
            engine: Box::new(Engine::new(48_000.0)),
            rate: 48_000.0,
            latency: 0,
            shown_cut: [0.0; MAX_BANDS],
            #[cfg(feature = "standalone")]
            demo: std::env::var_os("IJ_DEMO").map(|_| Demo::default()),
        }
    }
}

impl Plugin for SpacemakerPlugin {
    const NAME: &'static str = "Topology Spacemaker";
    const VENDOR: &'static str = ij_ui::VENDOR;
    const URL: &'static str = ij_ui::URL;
    const EMAIL: &'static str = "";
    const VERSION: &'static str = env!("CARGO_PKG_VERSION");

    const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] = &[
        AudioIOLayout {
            main_input_channels: NonZeroU32::new(2),
            main_output_channels: NonZeroU32::new(2),
            aux_input_ports: &[new_nonzero_u32(2)],
            names: PortNames {
                layout: Some("Stereo with key"),
                main_input: Some("Input"),
                main_output: Some("Output"),
                aux_inputs: &["Key"],
                aux_outputs: &[],
            },
            ..AudioIOLayout::const_default()
        },
        AudioIOLayout {
            main_input_channels: NonZeroU32::new(2),
            main_output_channels: NonZeroU32::new(2),
            ..AudioIOLayout::const_default()
        },
    ];

    type SysExMessage = ();
    /// "look the link source up again", asked for by the audio thread a few times a second while Link is on
    type BackgroundTask = ();

    fn task_executor(&mut self) -> TaskExecutor<Self> {
        let choice = self.params.link.clone();
        Box::new(move |()| link::background_refresh(&choice))
    }

    fn params(&self) -> Arc<dyn Params> {
        self.link_params.clone()
    }

    fn filter_state(state: &mut PluginState) {
        ij_ui::link::filter_state(state);
    }

    fn editor(&mut self, _: AsyncExecutor<Self>) -> Option<Box<dyn Editor>> {
        ij_ui::create_editor_custom(
            self.params.editor.clone(),
            self.params.clone(),
            self.meters.clone(),
            ij_ui::DeviceInfo {
                name: Self::NAME,
                tag: "Dynamic EQ",
                blurb: "Dynamic EQ keyed by another track or by itself. Cuts only where, and only while, the key is loud.",
                version: env!("CARGO_PKG_VERSION"),
            },
            DISPLAY_H,
            band_display,
            strip,
            Some(self.link.clone()),
            Some(ij_ui::modui::ModUi::new(self.mods.clone(), &*self.params)),
        )
    }

    fn initialize(&mut self, _: &AudioIOLayout, cfg: &BufferConfig, ctx: &mut impl InitContext<Self>) -> bool {
        self.rate = cfg.sample_rate;
        *self.engine = Engine::new(self.rate);
        {
            let _scope = self.link.scope();
            self.engine.set_params(&self.params.to_dsp());
            self.tap_linked = self.params.source.eff() == Source::Link;
        }
        self.tap.prepare(self.rate, cfg.max_buffer_size as usize, cfg.process_mode == ProcessMode::Offline);
        self.latency = self.total_latency();
        ctx.set_latency_samples(self.latency);
        self.link.activate(ctx.plugin_api(), self.rate, self.latency);
        self.meters.sample_rate.store(self.rate);
        // the same instance id on the control link and on the audio taps
        self.mods.prepare(self.rate, self.link.id().parse().unwrap_or(ij_tap::InstanceId::NONE), "Spacemaker");
        self.mods.set_offline(cfg.process_mode == ProcessMode::Offline);
        self.mods.snap();
        true
    }

    fn reset(&mut self) {
        self.engine.reset();
        self.mods.snap();
        self.tap.reset();
        self.shown_cut = [0.0; MAX_BANDS];
    }

    fn process(&mut self, buffer: &mut Buffer, aux: &mut AuxiliaryBuffers, ctx: &mut impl ProcessContext<Self>) -> ProcessStatus {
        // dial smoothing (ij_ui mods.rs): a host change glides over 50 ms, here in chunks of 64 samples
        let mut gliding = {
            let _scope = self.link.scope();
            self.mods.glide_begin()
        };
        let p = {
            let _scope = self.link.scope();
            let _mods = self.mods.scope();
            self.tap_linked = self.params.source.eff() == Source::Link;
            self.params.to_dsp()
        };
        self.engine.set_params(&p);
        let lat = self.total_latency();
        if lat != self.latency {
            self.latency = lat;
            ctx.set_latency_samples(lat);
            self.link.set_latency(lat);
        }
        let n = buffer.samples();
        let linked = self.tap_linked;
        let transport = ctx.transport();
        let time = if transport.playing { transport.pos_samples().unwrap_or(ij_tap::NO_TIME) } else { ij_tap::NO_TIME };
        if self.tap.begin_block(linked, n, time) {
            ctx.execute_background(());
        }
        let key = aux.inputs.first_mut().map(|b| b.as_slice_immutable());
        let main = buffer.as_slice();
        if main.len() < 2 {
            return ProcessStatus::Normal;
        }
        self.link_audio.input(&*main);

        // this instance's input and output are taps any other Topology plugin can link to
        self.mods.publish_in(&main[0][..n], &main[1][..n], time);
        let mut peak = 0.0f32;
        let mut peak_in = 0.0f32;
        // with a link or humanize route in effect, or while a dial glides, the block runs in chunks of 64
        // samples; otherwise in one piece
        let mut at = 0;
        loop {
        if at > 0 {
            let _scope = self.link.scope();
            gliding = self.mods.glide_begin();
        }
        let moving = self.mods.active();
        // gliding in 64-sample chunks here, not 16: a moving Low or High lays out all the bands again, and at
        // 16 samples that cost 6x the CPU while a dial moved (stress test fuzz: 2.7% -> 15.7%)
        let len = if gliding || moving { (n - at).min(64) } else { n - at };
        if moving || gliding {
            if moving {
                self.mods.advance(len, if time == ij_tap::NO_TIME { time } else { time + at as i64 });
            }
            let p = {
                let _scope = self.link.scope();
                let _mods = self.mods.scope();
                self.params.to_dsp()
            };
            self.engine.set_params(&p);
        }
        for i in at..at + len {
            #[allow(unused_mut)]
            let mut x = [main[0][i], main[1][i]];
            #[allow(unused_mut)]
            let mut k = match &key {
                Some(k) if k.len() > 1 => [k[0][i], k[1][i]],
                Some(k) if k.len() == 1 => [k[0][i], k[0][i]],
                _ => [0.0, 0.0],
            };
            if linked {
                x = self.tap.delay_main(x);
                k = [self.tap.key(i); 2];
            }
            #[cfg(feature = "standalone")]
            if let Some(d) = self.demo.as_mut() {
                (x, k) = d.next(self.rate);
            }
            peak_in = peak_in.max(x[0].abs()).max(x[1].abs());
            let y = self.engine.process(x, k);
            main[0][i] = y[0];
            main[1][i] = y[1];
            peak = peak.max(y[0].abs()).max(y[1].abs());
        }
        if gliding {
            self.mods.glide_advance(len);
        }
        at += len;
        if at >= n {
            break;
        }
        }
        self.mods.publish_out(&main[0][..n], &main[1][..n], if time == ij_tap::NO_TIME { time } else { time - self.latency as i64 });
        self.link_audio.output(&*main);

        if self.params.editor.is_open() || self.link.linked() {
            // band display: instant rise, about 300 ms fall
            let fall = (-(n as f32) / (0.3 * self.rate)).exp();
            let (cut, key, freq) = (self.engine.band_cut(), self.engine.band_key(), self.engine.band_frequencies());
            let m = &self.params.bands_meter;
            m.n.store(self.engine.bands(), Ordering::Relaxed);
            for b in 0..MAX_BANDS {
                self.shown_cut[b] = if cut[b] > self.shown_cut[b] { cut[b] } else { cut[b] + (self.shown_cut[b] - cut[b]) * fall };
                m.cut[b].store(self.shown_cut[b]);
                m.key[b].store(key[b]);
                m.freq[b].store(freq[b]);
            }
            self.meters.out_db.store(if peak > 1e-5 { 20.0 * peak.log10() } else { -100.0 });
            self.meters.in_db.store(if peak_in > 1e-5 { 20.0 * peak_in.log10() } else { -100.0 });
            self.meters.gr_db.store(self.engine.deepest_cut());
        }
        ProcessStatus::Normal
    }
}

impl SpacemakerPlugin {
    /// The engine's lookahead, plus the link delay while Link is the key source.
    fn total_latency(&self) -> u32 {
        let link = if self.tap_linked { self.tap.delay() } else { 0 };
        (self.engine.latency() + link) as u32
    }
}

impl ClapPlugin for SpacemakerPlugin {
    const CLAP_ID: &'static str = "com.ironjawaudio.spacemaker";
    const CLAP_DESCRIPTION: Option<&'static str> = Some("Dynamic EQ keyed by a sidechain or by itself");
    const CLAP_MANUAL_URL: Option<&'static str> = None;
    const CLAP_SUPPORT_URL: Option<&'static str> = None;
    const CLAP_FEATURES: &'static [ClapFeature] =
        &[ClapFeature::AudioEffect, ClapFeature::Stereo, ClapFeature::Equalizer, ClapFeature::Mixing];
}

impl Vst3Plugin for SpacemakerPlugin {
    const VST3_CLASS_ID: [u8; 16] = *b"IronjawSpacemkr1";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] =
        &[Vst3SubCategory::Fx, Vst3SubCategory::Eq, Vst3SubCategory::Dynamics];
}

nih_export_clap!(SpacemakerPlugin);
nih_export_vst3!(SpacemakerPlugin);

// ---------- editor ----------

/// The control strip: two rows, in signal order.
fn strip(ui: &mut egui::Ui, s: &ParamSetter, p: &P) {
    let w = ui.available_width();
    column(ui, w, |ui| {
        strip_row(ui, 164.0, |ui| {
            group(ui, |ui| {
                Knob::new(&p.depth, s).dial().scale(5, 6, 1).show(ui);
                Knob::new(&p.threshold, s).dial().scale(7, 5, 2).show(ui);
                Knob::new(&p.ratio, s).dial().scale(5, 5, 1).show(ui);
            });
            group(ui, |ui| {
                Knob::new(&p.attack, s).dial().marks(&[0.5, 2.0, 10.0, 50.0, 200.0].map(|v| to_log(v, ATTACK_MIN, ATTACK_MAX))).show(ui);
                Knob::new(&p.release, s).dial().marks(&[5.0, 20.0, 100.0, 500.0, 2000.0].map(|v| to_log(v, RELEASE_MIN, RELEASE_MAX))).show(ui);
                Knob::new(&p.lookahead, s).dial().scale(5, 5, 1).show(ui);
            });
            group(ui, |ui| {
                Knob::new(&p.tilt, s).dial().bipolar().scale(7, 5, 1).show(ui);
                Knob::new(&p.spread, s).dial().show(ui);
            });
        });
        strip_row(ui, 164.0, |ui| {
            group(ui, |ui| {
                Knob::new(&p.low, s).dial().marks(&[20.0, 100.0, 1000.0, 10_000.0, 20_000.0].map(|v| to_log(v, LOW_MIN, LOW_MAX))).show(ui);
                Knob::new(&p.high, s).dial().marks(&[20.0, 100.0, 1000.0, 10_000.0, 20_000.0].map(|v| to_log(v, LOW_MIN, LOW_MAX))).show(ui);
                ui.add_space(12.0);
                column(ui, 200.0, |ui| {
                    Segmented::new(&p.bands, s).width(200.0).show(ui);
                    Segmented::new(&p.apply, s).width(200.0).show(ui);
                });
            });
            group(ui, |ui| {
                column(ui, 208.0, |ui| {
                    Segmented::new(&p.source, s).label("Source").width(208.0).show(ui);
                    Segmented::new(&p.listen, s).width(208.0).show(ui);
                });
            });
            group(ui, |ui| {
                Knob::new(&p.mix, s).dial().show(ui);
                Knob::new(&p.output, s).dial().bipolar().scale(5, 6, 1).show(ui);
            });
        });
    });
}

fn hz_short(f: f32) -> String {
    if f >= 9995.0 {
        format!("{:.0}k", f / 1000.0)
    } else if f >= 999.5 {
        let k = f / 1000.0;
        if (k - k.round()).abs() < 0.05 {
            format!("{k:.0}k")
        } else {
            format!("{k:.1}k")
        }
    } else {
        format!("{f:.0}")
    }
}

/// The band display: per band, the cut hangs from the top as orange LED rows (2 dB each) and the key level stands
/// below in grey (10 dB each), with the threshold drawn across the key rows.
fn band_display(ui: &mut egui::Ui, rect: Rect, p: &P) {
    let painter = ui.painter_at(rect);

    let m = &p.bands_meter;
    let n = m.n.load(Ordering::Relaxed).clamp(2, MAX_BANDS);
    let cut: [f32; MAX_BANDS] = std::array::from_fn(|b| m.cut[b].load());
    let key: [f32; MAX_BANDS] = std::array::from_fn(|b| m.key[b].load());
    let freq: [f32; MAX_BANDS] = std::array::from_fn(|b| m.freq[b].load());
    let small = FontId::new(9.5, medium());

    // title row: name left, deepest cut right
    let row_y = rect.top() + 24.0;
    painter.circle_filled(pos2(rect.left() + 21.0, row_y), 2.5, ORANGE);
    let title = spaced(ui, &format!("CUT BY BAND  \u{b7}  {n} BANDS"), label_font(), MUTED, 0.08);
    let title_right = rect.left() + 31.0 + title.size().x;
    painter.galley(pos2(rect.left() + 31.0, row_y - title.size().y * 0.5), title, MUTED);
    // (the standalone build can show the picker for screenshots: IJ_DEMO_LINK, "open" to drop the list down)
    let demo_link = cfg!(feature = "standalone") && std::env::var_os("IJ_DEMO_LINK").is_some();
    if p.source.eff() == Source::Link || demo_link {
        link_picker(ui, &painter, p, pos2(title_right + 30.0, row_y));
    }

    let (deep_b, deep) = cut.iter().take(n).enumerate().fold((0, 0.0f32), |a, (b, c)| if *c > a.1 { (b, *c) } else { a });
    let readout = if deep < 0.05 { "no cut".to_string() } else { format!("-{:.1} dB at {}", deep, fmt_hz(freq[deep_b])) };
    let rg = ui.fonts(|f| f.layout_no_wrap(readout, value_font(), TEXT));
    let rx = rect.right() - 22.0 - rg.size().x;
    painter.galley(pos2(rx, row_y - rg.size().y * 0.5), rg, TEXT);
    let dl = spaced(ui, "DEEPEST", label_font(), MUTED, 0.08);
    painter.galley(pos2(rx - 10.0 - dl.size().x, row_y - dl.size().y * 0.5), dl, MUTED);

    // recessed well with the LED columns
    let well = Rect::from_min_max(pos2(rect.left() + 18.0, rect.top() + 44.0), pos2(rect.right() - 18.0, rect.bottom() - 14.0));
    painter.rect_filled(well, CornerRadius::same(R_CONTROL), BG_DEEP);
    let plot = Rect::from_min_max(pos2(well.left() + 46.0, well.top() + 9.0), pos2(well.right() - 14.0, well.bottom() - 21.0));
    let pitch_y = (plot.height() - 7.0) / (CUT_ROWS + KEY_ROWS) as f32;
    let pitch_x = plot.width() / n as f32;
    let gap_x = (pitch_x * 0.2).clamp(1.5, 4.0);
    let cut_top = plot.top();
    let key_top = cut_top + CUT_ROWS as f32 * pitch_y + 7.0;
    let key_bottom = key_top + KEY_ROWS as f32 * pitch_y;
    let unlit = Color32::from_rgb(0x26, 0x27, 0x2a);

    for b in 0..n {
        let x = plot.left() + b as f32 * pitch_x + gap_x * 0.5;
        let w = pitch_x - gap_x;
        let lit = if cut[b] < 0.25 { 0 } else { ((cut[b] / CUT_DB_PER_ROW).ceil() as usize).min(CUT_ROWS) };
        for r in 0..CUT_ROWS {
            let seg = Rect::from_min_size(pos2(x, cut_top + r as f32 * pitch_y + 1.0), vec2(w, pitch_y - 2.0));
            painter.rect_filled(seg, CornerRadius::same(1), if r < lit { ORANGE } else { unlit });
        }
        let klit = (((key[b] - KEY_FLOOR_DB) / KEY_DB_PER_ROW).ceil().max(0.0) as usize).min(KEY_ROWS);
        for r in 0..KEY_ROWS {
            let seg = Rect::from_min_size(pos2(x, key_top + r as f32 * pitch_y + 1.0), vec2(w, pitch_y - 2.0));
            painter.rect_filled(seg, CornerRadius::same(1), if KEY_ROWS - r <= klit { MUTED } else { unlit });
        }
    }

    // threshold across the key rows
    let thr = p.threshold.eff(); // the value in effect (the editor draws inside the link scope)
    let ty = key_bottom - ((thr - KEY_FLOOR_DB) / (KEY_ROWS as f32 * KEY_DB_PER_ROW)).clamp(0.0, 1.0) * (key_bottom - key_top);
    painter.line_segment([pos2(plot.left() - 4.0, ty), pos2(plot.right(), ty)], Stroke::new(1.5_f32, ORANGE));
    painter.text(pos2(plot.left() - 10.0, ty), Align2::RIGHT_CENTER, "THR", small.clone(), ORANGE);

    // scales: cut depth on the left, band frequencies along the bottom
    let gx = plot.left() - 10.0;
    for (row, text) in [(0.0, "0 dB"), (6.0, "-12"), (12.0, "-24")] {
        let y = (cut_top + row * pitch_y).clamp(cut_top + 5.0, cut_top + CUT_ROWS as f32 * pitch_y - 5.0);
        painter.text(pos2(gx, y), Align2::RIGHT_CENTER, text, small.clone(), MUTED);
    }
    if (ty - key_top).abs() > 9.0 {
        painter.text(pos2(gx, key_top + 4.0), Align2::RIGHT_CENTER, "KEY", small.clone(), MUTED);
    }

    let (x0, x1) = (plot.left() + pitch_x * 0.5, plot.right() - pitch_x * 0.5);
    let (lo, hi) = (freq[0].max(1.0), freq[n - 1].max(freq[0].max(1.0) * 1.0001));
    let ly = plot.bottom() + 11.0;
    painter.text(pos2(x0, ly), Align2::CENTER_CENTER, hz_short(lo), small.clone(), MUTED);
    painter.text(pos2(x1, ly), Align2::CENTER_CENTER, hz_short(hi), small.clone(), MUTED);
    for f in [50.0f32, 100.0, 200.0, 500.0, 1000.0, 2000.0, 5000.0, 10000.0] {
        if f <= lo || f >= hi {
            continue;
        }
        let x = x0 + (x1 - x0) * (f / lo).ln() / (hi / lo).ln();
        if x > x0 + 40.0 && x < x1 - 40.0 {
            painter.text(pos2(x, ly), Align2::CENTER_CENTER, hz_short(f), small.clone(), FAINT);
        }
    }
}

/// With Link as the key source: which IronJaw plugin the key comes from (a pill that opens the list of live sources)
/// and how the link is doing, in the display's title row.
fn link_picker(ui: &mut egui::Ui, painter: &egui::Painter, p: &P, at: egui::Pos2) {
    let label = spaced(ui, "KEY FROM", label_font(), MUTED, 0.08);
    let label_w = label.size().x;
    painter.galley(pos2(at.x, at.y - label.size().y * 0.5), label, MUTED);

    let name = p.link.name();
    let picked = p.link.picked();
    let font = FontId::new(12.0, medium());
    let text = if picked.is_some() { name } else { "Choose a source".to_string() };
    let galley = ui.fonts(|f| f.layout_no_wrap(text, font.clone(), if picked.is_some() { TEXT } else { ORANGE }));
    let pill = Rect::from_min_size(pos2(at.x + label_w + 10.0, at.y - 12.0), vec2(galley.size().x + 40.0, 24.0));
    let resp = ui.interact(pill, ui.id().with("link_pick"), Sense::click());
    let popup_id = ui.id().with("link_sources");
    let open = ui.memory(|m| m.is_popup_open(popup_id));
    painter.rect_filled(pill, CornerRadius::same(12), if resp.hovered() || open { RAISED_HI } else { RAISED });
    painter.galley(pos2(pill.left() + 13.0, pill.center().y - galley.size().y * 0.5), galley, if picked.is_some() { TEXT } else { ORANGE });
    let c = pos2(pill.right() - 15.0, pill.center().y + 0.5);
    painter.add(egui::Shape::convex_polygon(vec![pos2(c.x - 4.0, c.y - 2.5), pos2(c.x + 4.0, c.y - 2.5), pos2(c.x, c.y + 3.0)], MUTED, Stroke::NONE));
    if resp.clicked() {
        ui.memory_mut(|m| m.toggle_popup(popup_id));
    }
    #[cfg(feature = "standalone")]
    if std::env::var_os("IJ_DEMO_LINK").is_some_and(|v| v == "open") {
        ui.memory_mut(|m| m.open_popup(popup_id));
    }

    let ms = |frames: u32| frames as f32 * 1000.0 / 48_000.0;
    let (status, colour) = match p.link.status() {
        link::Status::Off => (String::new(), MUTED),
        _ if picked.is_none() => (String::new(), MUTED),
        link::Status::NoSource => ("not loaded".to_string(), ORANGE),
        link::Status::Aligned => ("in time".to_string(), MUTED),
        link::Status::Latest(0) => ("live".to_string(), MUTED),
        link::Status::Latest(short) => (format!("live, about {:.0} ms late", ms(short).max(1.0)), MUTED),
        link::Status::Stale => ("not playing".to_string(), MUTED),
        link::Status::RateMismatch => ("other sample rate".to_string(), ORANGE),
    };
    painter.text(pos2(pill.right() + 12.0, at.y), Align2::LEFT_CENTER, status, FontId::new(11.0, medium()), colour);

    egui::popup_below_widget(ui, popup_id, &resp, egui::PopupCloseBehavior::CloseOnClickOutside, |ui| {
        ui.set_min_width(250.0);
        ui.spacing_mut().item_spacing.y = 2.0;
        let sources = link::list_sources();
        if sources.is_empty() {
            let (r, _) = ui.allocate_exact_size(vec2(250.0, 28.0), Sense::hover());
            ui.painter().text(pos2(r.left() + 10.0, r.center().y), Align2::LEFT_CENTER, "No Topology sources are loaded", font.clone(), MUTED);
        }
        for source in &sources {
            let selected = picked == Some((source.id, source.tap));
            let (r, row) = ui.allocate_exact_size(vec2(ui.available_width().max(250.0), 28.0), Sense::click());
            if selected {
                ui.painter().rect_filled(r, CornerRadius::same(8), glow(40));
            } else if row.hovered() {
                ui.painter().rect_filled(r, CornerRadius::same(8), Color32::from_white_alpha(10));
            }
            ui.painter().text(pos2(r.left() + 10.0, r.center().y), Align2::LEFT_CENTER, &source.name, font.clone(), if selected { ORANGE } else { TEXT });
            if !source.active {
                ui.painter().text(pos2(r.right() - 10.0, r.center().y), Align2::RIGHT_CENTER, "idle", FontId::new(11.0, medium()), FAINT);
            }
            if row.clicked() {
                p.link.choose(source);
                ui.memory_mut(|m| m.close_popup());
            }
        }
    });
}

// ---------- standalone demo signal (screenshots without a DAW) ----------

/// With IJ_DEMO set, the standalone build feeds itself a noise bed and a moving voice-like key so the display has
/// something to show.
#[cfg(feature = "standalone")]
#[derive(Default)]
struct Demo {
    t: u64,
    seed: u32,
}

#[cfg(feature = "standalone")]
impl Demo {
    fn next(&mut self, rate: f32) -> ([f32; 2], [f32; 2]) {
        use std::f32::consts::TAU;
        self.seed = self.seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let noise = (self.seed >> 8) as f32 / (1u32 << 23) as f32 - 1.0;
        let t = self.t as f32 / rate;
        self.t += 1;
        let voice = [(180.0, 0.9, 0.31), (360.0, 0.6, 0.47), (720.0, 0.5, 0.23), (1150.0, 0.45, 0.61), (2600.0, 0.3, 0.37), (5200.0, 0.14, 0.53)];
        let mut k = 0.0;
        for (f, a, lfo) in voice {
            k += a * (0.5 + 0.5 * (TAU * lfo * t).sin()) * (TAU * f * t).sin();
        }
        let k = k * 0.4;
        ([noise * 0.1, noise * 0.1], [k, k])
    }
}
