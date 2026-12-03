//! Ironjaw analog-emulation models, a faithful port of the C++ headers in IronjawClassics/Source/dsp.
//!
//! Every model has the same shape: `Default`, `prepare(sr)`, `set_params(p)`, `reset()`,
//! `process(l, r)` (stereo, in place), `latency()`, `gr_db()`, plus the tool interface `set_var` /
//! `set_knob` with the exact names of `tools/models.h` (so voicing files and spec knobs work unchanged).
//! Internals are f64 like the C++; evaluation order follows the C++ expression by expression.
//! No allocation anywhere (the models are plain structs; box them if you keep them on a small stack).
//!
//! Call order used by the C++ tools (and by `ij-render`): write `p` / `v` fields (or `set_knob` /
//! `set_var`), then `prepare(sr)`, then `set_params(p)` + `reset()`.

pub mod align;
pub mod analog;
pub mod api2500;
pub mod carve;
pub mod comp;
pub mod common;
pub mod fet76;
pub mod gbus;
pub mod opto2a;
pub mod peq1a;
pub mod tables;
pub mod tape800;

pub use api2500::{Api2500, Api2500Params, Api2500Voicing};
pub use fet76::{Fet76, Fet76Params, Fet76Voicing};
pub use gbus::{GBus, GBusParams, GBusVoicing};
pub use opto2a::{Opto2A, Opto2AParams, Opto2AVoicing};
pub use peq1a::{PEq1A, PEq1AParams, PEq1AValues, PEq1AVoicing};
pub use tape800::{Tape800, Tape800Params, Tape800Voicing};

/// Object-safe view of any model (used by `ij-render`; the plugin can use the concrete types).
pub trait Model {
    fn prepare(&mut self, sr: f64);
    /// `set_params(current p)` followed by `reset()`, exactly what the C++ tool wrapper's `reset()` does.
    fn reset_with_params(&mut self);
    fn process(&mut self, l: &mut [f32], r: &mut [f32]);
    fn latency(&self) -> usize;
    fn gr_db(&self) -> f32;
    fn set_var(&mut self, name: &str, v: f64) -> bool;
    fn set_knob(&mut self, name: &str, v: f64) -> bool;
}

macro_rules! impl_model {
    ($t:ty) => {
        impl Model for $t {
            fn prepare(&mut self, sr: f64) { <$t>::prepare(self, sr) }
            fn reset_with_params(&mut self) { let p = self.p; <$t>::set_params(self, p); <$t>::reset(self) }
            fn process(&mut self, l: &mut [f32], r: &mut [f32]) { <$t>::process(self, l, r) }
            fn latency(&self) -> usize { <$t>::latency(self) }
            fn gr_db(&self) -> f32 { <$t>::gr_db(self) }
            fn set_var(&mut self, name: &str, v: f64) -> bool { <$t>::set_var(self, name, v) }
            fn set_knob(&mut self, name: &str, v: f64) -> bool { <$t>::set_knob(self, name, v) }
        }
    };
}
impl_model!(GBus);
impl_model!(PEq1A);
impl_model!(Fet76);
impl_model!(Api2500);
impl_model!(Opto2A);
impl_model!(Tape800);

/// Heap-allocated model by the `ijrender` name: gbus, peq1a, fet76, api2500, tape800, opto2a.
pub fn make_model(name: &str) -> Option<Box<dyn Model>> {
    Some(match name {
        "gbus" => Box::<GBus>::default(),
        "peq1a" => Box::<PEq1A>::default(),
        "fet76" => Box::<Fet76>::default(),
        "api2500" => Box::<Api2500>::default(),
        "tape800" => Box::<Tape800>::default(),
        "opto2a" => Box::<Opto2A>::default(),
        _ => return None,
    })
}

#[cfg(test)]
mod tests;
