//! ij-ui: the shared IronJaw plugin look (design/DESIGN.md) for nih-plug + egui editors.
pub mod theme;
pub mod widgets;

pub use nih_plug_egui::{egui, EguiState};
pub use widgets::{background, footer, header, meter, section, Knob, Segmented};

use nih_plug::prelude::{Editor, ParamSetter};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

/// Lock-free f32 for audio -> GUI meter values.
#[derive(Default)]
pub struct AtomicF32(AtomicU32);
impl AtomicF32 {
    pub fn new(v: f32) -> Self {
        Self(AtomicU32::new(v.to_bits()))
    }
    pub fn load(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }
    pub fn store(&self, v: f32) {
        self.0.store(v.to_bits(), Ordering::Relaxed)
    }
}

/// Meter values written by the audio thread (peak-hold with decay is done in the GUI).
pub struct Meters {
    /// current gain reduction in dB (positive number), or NaN for devices without dynamics
    pub gr_db: AtomicF32,
    /// output peak in dBFS over the last block
    pub out_db: AtomicF32,
}
impl Default for Meters {
    fn default() -> Self {
        Self { gr_db: AtomicF32::new(f32::NAN), out_db: AtomicF32::new(-100.0) }
    }
}
impl Meters {
    pub fn set_output_peak(&self, l: &[f32], r: &[f32]) {
        let pk = l.iter().chain(r.iter()).fold(0.0f32, |m, x| m.max(x.abs()));
        self.out_db.store(if pk > 1e-5 { 20.0 * pk.log10() } else { -100.0 });
    }
}

/// Static description of a device shown in the header.
pub struct DeviceInfo {
    pub name: &'static str,
    pub tag: &'static str,
    /// one line shown in the footer
    pub blurb: &'static str,
    pub version: &'static str,
}

struct GuiState {
    gr: f32,
    out: f32,
}

/// Build an editor with the shared frame: theme, header (name, tag, meters), then `body`.
pub fn create_editor<P: Send + Sync + 'static>(
    state: Arc<EguiState>,
    params: Arc<P>,
    meters: Arc<Meters>,
    info: DeviceInfo,
    body: fn(&mut egui::Ui, &ParamSetter, &P),
) -> Option<Box<dyn Editor>> {
    nih_plug_egui::create_egui_editor(
        state,
        GuiState { gr: 0.0, out: -100.0 },
        |ctx, _| {
            theme::apply(ctx);
        },
        move |ctx, setter, st| {
            // meter ballistics: instant attack, ~300 ms visual release
            let gr = meters.gr_db.load();
            let out = meters.out_db.load();
            st.gr = if gr.is_nan() { f32::NAN } else if gr > st.gr || st.gr.is_nan() { gr } else { st.gr * 0.85 + gr * 0.15 };
            st.out = if out > st.out { out } else { (st.out - 1.5).max(out) };
            egui::CentralPanel::default()
                .frame(egui::Frame::new().inner_margin(egui::Margin { left: 24, right: 24, top: 18, bottom: 34 }))
                .show(ctx, |ui| {
                    let full = ctx.screen_rect();
                    background(ui, full);
                    footer(ui, full, info.blurb, &format!("IronJaw  ·  v{}  ·  ironjawaudio.com", info.version));
                    header(ui, info.name, info.tag, |ui| {
                        meter(ui, "Output", st.out, 48.0, false);
                        if !st.gr.is_nan() {
                            meter(ui, "Gain reduction", st.gr, 20.0, true);
                        }
                    });
                    body(ui, setter, &params);
                });
            ctx.request_repaint_after(std::time::Duration::from_millis(33));
        },
    )
}

/// Generates the nih-plug boilerplate shared by every Ironjaw device plugin.
///
/// The params type must have an `editor: Arc<EguiState>` field and a
/// `fn to_dsp(&self, base: $dsp_params) -> $dsp_params` method. The DSP type must provide
/// `p`, `prepare`, `set_params`, `reset`, `process(&mut [f32], &mut [f32])`, `latency()`, `gr_db()`.
#[macro_export]
macro_rules! ij_device_plugin {
    (
        plugin: $plugin:ident, params: $params:ty, dsp: $dsp:ty, dsp_params: $dp:ty,
        name: $name:literal, tag: $tag:literal, blurb: $blurb:literal, clap_id: $clap_id:literal, description: $desc:literal,
        vst3_id: $vst3_id:literal, clap_features: [$($cf:expr),*], vst3_categories: [$($vc:expr),*],
        body: $body:expr
    ) => {
        pub struct $plugin {
            params: ::std::sync::Arc<$params>,
            meters: ::std::sync::Arc<$crate::Meters>,
            dsp: Box<$dsp>,
            last: Option<$dp>,
        }
        impl Default for $plugin {
            fn default() -> Self {
                Self {
                    params: ::std::sync::Arc::new(<$params>::default()),
                    meters: ::std::sync::Arc::new($crate::Meters::default()),
                    dsp: Box::default(),
                    last: None,
                }
            }
        }
        impl Plugin for $plugin {
            const NAME: &'static str = $name;
            const VENDOR: &'static str = $crate::VENDOR;
            const URL: &'static str = $crate::URL;
            const EMAIL: &'static str = "";
            const VERSION: &'static str = env!("CARGO_PKG_VERSION");
            const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] = &[AudioIOLayout {
                main_input_channels: NonZeroU32::new(2),
                main_output_channels: NonZeroU32::new(2),
                ..AudioIOLayout::const_default()
            }];
            type SysExMessage = ();
            type BackgroundTask = ();
            fn params(&self) -> ::std::sync::Arc<dyn Params> {
                self.params.clone()
            }
            fn editor(&mut self, _: AsyncExecutor<Self>) -> Option<Box<dyn Editor>> {
                $crate::create_editor(
                    self.params.editor.clone(),
                    self.params.clone(),
                    self.meters.clone(),
                    $crate::DeviceInfo { name: $name, tag: $tag, blurb: $blurb, version: env!("CARGO_PKG_VERSION") },
                    $body,
                )
            }
            fn initialize(&mut self, _: &AudioIOLayout, cfg: &BufferConfig, ctx: &mut impl InitContext<Self>) -> bool {
                // same order as the C++ tools: params, prepare, set_params, reset
                let p = self.params.to_dsp(self.dsp.p);
                self.dsp.p = p;
                self.dsp.prepare(cfg.sample_rate as f64);
                self.dsp.set_params(p);
                self.dsp.reset();
                self.last = Some(p);
                ctx.set_latency_samples(self.dsp.latency() as u32);
                true
            }
            fn reset(&mut self) {
                self.dsp.reset();
            }
            fn process(&mut self, buffer: &mut Buffer, _: &mut AuxiliaryBuffers, ctx: &mut impl ProcessContext<Self>) -> ProcessStatus {
                let p = self.params.to_dsp(self.dsp.p);
                if self.last != Some(p) {
                    let lat = self.dsp.latency();
                    self.dsp.set_params(p);
                    self.last = Some(p);
                    if self.dsp.latency() != lat {
                        ctx.set_latency_samples(self.dsp.latency() as u32);
                    }
                }
                let ch = buffer.as_slice();
                if ch.len() < 2 {
                    return ProcessStatus::Normal;
                }
                let (l, r) = ch.split_at_mut(1);
                self.dsp.process(&mut l[0][..], &mut r[0][..]);
                if self.params.editor.is_open() {
                    self.meters.gr_db.store(self.dsp.gr_db());
                    self.meters.set_output_peak(&l[0][..], &r[0][..]);
                }
                ProcessStatus::Normal
            }
        }
        impl ClapPlugin for $plugin {
            const CLAP_ID: &'static str = $clap_id;
            const CLAP_DESCRIPTION: Option<&'static str> = Some($desc);
            const CLAP_MANUAL_URL: Option<&'static str> = None;
            const CLAP_SUPPORT_URL: Option<&'static str> = None;
            const CLAP_FEATURES: &'static [ClapFeature] = &[ClapFeature::AudioEffect, ClapFeature::Stereo $(, $cf)*];
        }
        impl Vst3Plugin for $plugin {
            const VST3_CLASS_ID: [u8; 16] = *$vst3_id;
            const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] = &[Vst3SubCategory::Fx $(, $vc)*];
        }
        nih_export_clap!($plugin);
        nih_export_vst3!($plugin);
    };
}

pub const VENDOR: &str = "IronJaw";
pub const URL: &str = "https://ironjawaudio.com";


/// Parameter constructors with the shared value formatting.
pub mod params {
    use nih_plug::prelude::*;
    use std::sync::Arc;
    pub fn db(name: &str, def: f32, min: f32, max: f32) -> FloatParam {
        FloatParam::new(name, def, FloatRange::Linear { min, max })
            .with_unit(" dB")
            .with_value_to_string(formatters::v2s_f32_rounded(1))
    }
    pub fn percent(name: &str, def: f32) -> FloatParam {
        FloatParam::new(name, def, FloatRange::Linear { min: 0.0, max: 100.0 })
            .with_unit(" %")
            .with_value_to_string(formatters::v2s_f32_rounded(0))
    }
    /// Unitless dial (0..10 style hardware scales).
    pub fn dial(name: &str, def: f32, min: f32, max: f32) -> FloatParam {
        FloatParam::new(name, def, FloatRange::Linear { min, max }).with_value_to_string(formatters::v2s_f32_rounded(1))
    }
    /// Skewed range whose midpoint sits at `centre` (JUCE setSkewForCentre equivalent).
    pub fn centred(name: &str, def: f32, min: f32, max: f32, centre: f32) -> FloatParam {
        let factor = (0.5f32).ln() / ((centre - min) / (max - min)).ln();
        FloatParam::new(name, def, FloatRange::Skewed { min, max, factor })
    }
    pub fn editor(w: u32, h: u32) -> Arc<nih_plug_egui::EguiState> {
        nih_plug_egui::EguiState::from_size(w, h)
    }
}
