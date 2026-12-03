#![allow(semicolon_in_expressions_from_non_local_macros)] // upstream vst3-sys vtable macro
//! IronJaw Tape 800: 24-track tape machine.
use ij_dsp::tape800::{Tape800, Tape800Params};
use ij_ui::{params as ip, section, EguiState, Knob, Segmented};
use nih_plug::prelude::*;
use std::sync::Arc;

#[derive(Enum, PartialEq, Clone, Copy)]
enum Ips {
    #[name = "7.5"] I75,
    #[name = "15"] I15,
    #[name = "30"] I30,
}
#[derive(Enum, PartialEq, Clone, Copy)]
enum Tape {
    #[name = "250"] T250,
    #[name = "456"] T456,
    #[name = "900"] T900,
    #[name = "GP9"] Gp9,
}
#[derive(Enum, PartialEq, Clone, Copy)]
enum Cal {
    #[name = "+3"] C3,
    #[name = "+6"] C6,
    #[name = "+7.5"] C75,
    #[name = "+9"] C9,
}
#[derive(Enum, PartialEq, Clone, Copy)]
enum Emph {
    #[name = "NAB"] Nab,
    #[name = "CCIR"] Ccir,
}

#[derive(Params)]
pub struct P {
    #[persist = "editor"]
    editor: Arc<EguiState>,
    #[id = "input"] input: FloatParam,
    #[id = "output"] output: FloatParam,
    #[id = "ips"] ips: EnumParam<Ips>,
    #[id = "tape"] tape: EnumParam<Tape>,
    #[id = "cal"] cal: EnumParam<Cal>,
    #[id = "eq"] eq: EnumParam<Emph>,
}

impl Default for P {
    fn default() -> Self {
        Self {
            editor: ip::editor(840, 315),
            input: ip::db("Input", 0.0, -12.0, 24.0),
            output: ip::db("Output", 0.0, -12.0, 12.0),
            ips: EnumParam::new("Speed (IPS)", Ips::I15),
            tape: EnumParam::new("Tape", Tape::T456),
            cal: EnumParam::new("Cal Level (dB)", Cal::C6),
            eq: EnumParam::new("Emphasis EQ", Emph::Nab),
        }
    }
}

impl P {
    fn to_dsp(&self, _base: Tape800Params) -> Tape800Params {
        const IPS: [f64; 3] = [7.5, 15.0, 30.0];
        const CAL: [f64; 4] = [3.0, 6.0, 7.5, 9.0];
        const TP: [i32; 4] = [250, 456, 900, 9];
        Tape800Params {
            input_db: self.input.value() as f64,
            output_db: self.output.value() as f64,
            ips: IPS[self.ips.value() as usize],
            tape: TP[self.tape.value() as usize],
            cal_db: CAL[self.cal.value() as usize],
            ccir: self.eq.value() == Emph::Ccir,
        }
    }
}

ij_ui::ij_device_plugin! {
    plugin: Tape800Plugin, params: P, dsp: Tape800, dsp_params: Tape800Params,
    name: "IronJaw Tape 800", tag: "Tape Machine", blurb: "24-track tape machine. Hysteresis, head bump and emphasis EQ modeled.", clap_id: "com.ironjawaudio.tape800", description: "24-track tape machine",
    vst3_id: b"IronjawIJTape801", clap_features: [ClapFeature::Distortion], vst3_categories: [Vst3SubCategory::Distortion],
    body: |ui, s, p| {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = ij_ui::theme::GAP;
            section(ui, "Levels", |ui| {
                Knob::new(&p.input, s).bipolar().big().show(ui);
                Knob::new(&p.output, s).bipolar().big().show(ui);
            });
            section(ui, "Machine", |ui| {
                ui.vertical(|ui| {
                    Segmented::new(&p.ips, s).width(200.0).show(ui);
                    Segmented::new(&p.eq, s).width(200.0).show(ui);
                });
                ui.vertical(|ui| {
                    Segmented::new(&p.tape, s).width(230.0).show(ui);
                    Segmented::new(&p.cal, s).width(230.0).show(ui);
                });
            });
        });
    }
}
