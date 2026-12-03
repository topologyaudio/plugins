#![allow(semicolon_in_expressions_from_non_local_macros)] // upstream vst3-sys vtable macro
//! Topology 2500: VCA bus compressor with Thrust, knee and feed-forward / feedback types.
use ij_dsp::api2500::{Api2500, Api2500Params};
use ij_ui::bench::{probe, ratio_tag, DISPLAY_H};
use ij_ui::{column, group, params as ip, Analysis, EguiState, Knob, Pane, Segmented};
use ij_ui::link::Eff;
use nih_plug::prelude::*;
use std::sync::Arc;

#[derive(Enum, PartialEq, Clone, Copy)]
enum Attack {
    #[name = ".03"] A003,
    #[name = ".1"] A01,
    #[name = ".3"] A03,
    #[name = "1"] A1,
    #[name = "3"] A3,
    #[name = "10"] A10,
    #[name = "30"] A30,
}
#[derive(Enum, PartialEq, Clone, Copy)]
enum Ratio {
    #[name = "1.5"] R15,
    #[name = "2"] R2,
    #[name = "3"] R3,
    #[name = "4"] R4,
    #[name = "6"] R6,
    #[name = "10"] R10,
    #[name = "inf"] Inf,
}
#[derive(Enum, PartialEq, Clone, Copy)]
enum Release {
    #[name = ".05"] R005,
    #[name = ".1"] R01,
    #[name = ".2"] R02,
    #[name = ".5"] R05,
    #[name = "1"] R1,
    #[name = "2"] R2,
    #[name = "Vari"] Vari,
}
#[derive(Enum, PartialEq, Clone, Copy)]
enum Knee {
    #[name = "Soft"] Soft,
    #[name = "Med"] Med,
    #[name = "Hard"] Hard,
}
#[derive(Enum, PartialEq, Clone, Copy)]
enum Thrust {
    #[name = "Norm"] Norm,
    #[name = "Med"] Med,
    #[name = "Loud"] Loud,
}
#[derive(Enum, PartialEq, Clone, Copy)]
enum Type {
    #[name = "New (FF)"] New,
    #[name = "Old (FB)"] Old,
}

#[derive(Params)]
pub struct P {
    // a new key: windows saved in the first layout's size are not restored into this one
    #[persist = "editor-bench"]
    editor: Arc<EguiState>,
    #[id = "thresh"] thresh: FloatParam,
    #[id = "attack"] attack: EnumParam<Attack>,
    #[id = "ratio"] ratio: EnumParam<Ratio>,
    #[id = "release"] release: EnumParam<Release>,
    #[id = "vari"] vari: FloatParam,
    #[id = "knee"] knee: EnumParam<Knee>,
    #[id = "thrust"] thrust: EnumParam<Thrust>,
    #[id = "type"] ty: EnumParam<Type>,
    #[id = "gain"] gain: FloatParam,
    #[id = "mix"] mix: FloatParam,
}

impl Default for P {
    fn default() -> Self {
        Self {
            editor: ip::editor(1060, 540),
            thresh: ip::db("Threshold", -10.0, -20.0, 10.0),
            attack: EnumParam::new("Attack (ms)", Attack::A1),
            ratio: EnumParam::new("Ratio", Ratio::R4),
            release: EnumParam::new("Release (s)", Release::R02),
            vari: ip::centred("Release Vari", 0.5, 0.05, 3.0, 0.5)
                .with_unit(" s")
                .with_value_to_string(formatters::v2s_f32_rounded(2)),
            knee: EnumParam::new("Knee", Knee::Hard),
            thrust: EnumParam::new("Thrust", Thrust::Norm),
            ty: EnumParam::new("Type", Type::New),
            gain: ip::db("Gain", 0.0, 0.0, 24.0),
            mix: ip::percent("Mix", 100.0),
        }
    }
}

impl P {
    fn to_dsp(&self, _base: Api2500Params) -> Api2500Params {
        const AT: [f64; 7] = [0.03, 0.1, 0.3, 1.0, 3.0, 10.0, 30.0];
        const RA: [f64; 7] = [1.5, 2.0, 3.0, 4.0, 6.0, 10.0, 1000.0];
        const RL: [f64; 6] = [0.05, 0.1, 0.2, 0.5, 1.0, 2.0];
        let rel = self.release.eff();
        Api2500Params {
            thresh: self.thresh.eff() as f64,
            attack_ms: AT[self.attack.eff() as usize],
            ratio: RA[self.ratio.eff() as usize],
            release_s: if rel == Release::Vari { -(self.vari.eff() as f64) } else { RL[rel as usize] },
            knee: self.knee.eff() as i32,
            thrust: self.thrust.eff() as i32,
            old_fb: self.ty.eff() == Type::Old,
            gain_db: self.gain.eff() as f64,
            mix: self.mix.eff() as f64 / 100.0,
        }
    }
}

/// The static transfer curve of a copy of the model with these settings (probe thread).
fn analyze(p: &Api2500Params, sr: f32) -> Analysis {
    let mut d = Box::<Api2500>::default();
    d.p = *p;
    d.prepare(sr as f64);
    d.set_params(*p);
    d.reset();
    Analysis { transfer: probe::transfer(sr, 0.25, |l, r| d.process(l, r)), ..Default::default() }
}

ij_ui::ij_device_plugin! {
    plugin: Api2500Plugin, params: P, dsp: Api2500, dsp_params: Api2500Params,
    name: "Topology 2500", tag: "VCA Bus Compressor", blurb: "VCA bus compressor with Thrust. Feed-forward and feedback topologies modeled.", clap_id: "com.ironjawaudio.vca2500", description: "VCA bus compressor with Thrust",
    vst3_id: b"IronjawIJ2500001", clap_features: [ClapFeature::Compressor], vst3_categories: [Vst3SubCategory::Dynamics],
    display_h: DISPLAY_H,
    display: |p| vec![Pane::Transfer { tag: ratio_tag(&p.ratio) }, Pane::GrHistory, Pane::Levels],
    strip: |ui, s, p| {
        group(ui, |ui| {
            Knob::new(&p.thresh, s).dial().scale(7, 5, 1).show(ui);
            Knob::new(&p.gain, s).dial().scale(5, 6, 1).show(ui);
        });
        group(ui, |ui| {
            column(ui, 280.0, |ui| {
                Segmented::new(&p.ratio, s).width(280.0).show(ui);
                Segmented::new(&p.attack, s).width(280.0).show(ui);
                Segmented::new(&p.release, s).width(280.0).show(ui);
            });
        });
        group(ui, |ui| {
            column(ui, 150.0, |ui| {
                Segmented::new(&p.knee, s).width(150.0).show(ui);
                Segmented::new(&p.thrust, s).width(150.0).show(ui);
                Segmented::new(&p.ty, s).width(150.0).show(ui);
            });
        });
        group(ui, |ui| {
            Knob::new(&p.vari, s).label("Vari Release").dial().marks(&[0.05, 0.2, 0.5, 1.0, 3.0]).show(ui);
            Knob::new(&p.mix, s).dial().show(ui);
        });
    },
    analyze: analyze
}
