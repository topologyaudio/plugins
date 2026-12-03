//! ij-link for nih-plug plugins: what `ij_device_plugin!` wires in, and the same pieces for plugins
//! that do not use the macro (see docs/link.md, "Adding the client by hand").
//!
//! - [`PluginLink`]: one per instance. Describes the plugin to the hub from `Params::param_map()`
//!   (no per-plugin code), reports values and meters, takes `set`s from the hub.
//! - [`LinkParams`]: wraps the plugin's params so the instance id, values set by the hub that the
//!   host has not heard about yet, and the hub's data are saved with the project.
//! - [`LinkAudio`]: the audio-thread side (stream fingerprints and peaks), only active while a hub
//!   is connected.
//! - [`Eff`]: `.eff()` reads a parameter the way the DSP should see it (see "Setting parameters").
//!
//! # Setting parameters from the hub
//! nih-plug only lets a plugin change its own parameters through the editor's `GuiContext`, which
//! exists only while the editor is open, and only on the GUI thread. So a hub `set`:
//! 1. lands in an override table at once (the DSP reads it through `.eff()` from the next block,
//!    the editor's knobs show it, and it is saved with the project);
//! 2. is passed to the host as a normal gesture (begin, set all, end) on the next editor frame
//!    when the editor is open, or as soon as the editor is next opened;
//! 3. stops overriding as soon as the real parameter moves (the host caught up, or the person or
//!    host automation moved it: last writer wins);
//! 4. on project load, an override that was saved is turned into the real parameter value
//!    (`Plugin::filter_state`), so the host reads it as the plugin's value.
use crate::{AtomicF32, Meters};
use ij_link::client::{Description, Info, Link, SetOutcome, Source};
use ij_link::fp::Fingerprinter;
use ij_link::proto::{self, ParamInfo, ParamKind, ParamValue, SetValue};
use nih_plug::params::internals::ParamPtr;
use nih_plug::params::{ParamFlags, Params};
use nih_plug::prelude::{Param, ParamSetter, PluginApi};
pub use nih_plug::prelude::PluginState;
use nih_plug::wrapper::state::ParamValue as StateValue;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

pub use ij_link;

/// Key of the persisted field in the plugin state.
pub const FIELD: &str = "ij-link";
/// How long the identify mark shows, ms.
const IDENTIFY_MS: u64 = 1600;
/// The editor counts as open while it drew a frame this recently, ms.
const GUI_FRESH_MS: u64 = 500;

// ---------- override table ----------

struct Slot {
    ptr: ParamPtr,
    /// generation << 1 | active. Every `set` bumps the generation, so an audio-thread "the host
    /// moved it, end the override" can only end the override it looked at, never a newer one.
    state: AtomicU64,
    /// the host has been sent this value
    told: AtomicBool,
    /// target normalised bits << 32 | the real normalised value when it was set (bits)
    packed: AtomicU64,
}

impl Slot {
    fn active(&self) -> bool {
        self.state.load(Ordering::Acquire) & 1 == 1
    }
}

/// Values the hub set that the DSP uses in place of the host parameter until the host is in sync.
pub struct Overrides {
    slots: Box<[Slot]>,
    any: AtomicUsize,
}

impl Overrides {
    fn new(ptrs: impl Iterator<Item = ParamPtr>) -> Overrides {
        Overrides {
            slots: ptrs.map(|ptr| Slot { ptr, state: AtomicU64::new(0), told: AtomicBool::new(false), packed: AtomicU64::new(0) }).collect(),
            any: AtomicUsize::new(0),
        }
    }

    fn set(&self, i: usize, target: f32, real: f32) {
        let s = &self.slots[i];
        s.packed.store((target.to_bits() as u64) << 32 | real.to_bits() as u64, Ordering::Release);
        s.told.store(false, Ordering::Release);
        // publish: new generation, active
        let prev = s.state.fetch_add(2, Ordering::AcqRel);
        if prev & 1 == 0 {
            s.state.fetch_or(1, Ordering::AcqRel);
            self.any.fetch_add(1, Ordering::AcqRel);
        }
    }

    /// End the override in slot `i` only if it is still the one seen as `seen`.
    fn clear_if(&self, i: usize, seen: u64) -> bool {
        if self.slots[i].state.compare_exchange(seen, seen & !1, Ordering::AcqRel, Ordering::Acquire).is_ok() {
            self.any.fetch_sub(1, Ordering::AcqRel);
            true
        } else {
            false
        }
    }

    fn clear(&self, i: usize) {
        loop {
            let s = self.slots[i].state.load(Ordering::Acquire);
            if s & 1 == 0 || self.clear_if(i, s) {
                return;
            }
        }
    }

    fn clear_all(&self) {
        for i in 0..self.slots.len() {
            self.clear(i);
        }
    }

    /// The override for slot `i` given the parameter's real (unmodulated, normalised) value, or
    /// `None`. An override ends when the real value moved away from where it was when the
    /// override was set. No allocation, no lock, a bounded number of steps: safe on the audio thread.
    #[inline]
    fn effective_at(&self, i: usize, real: impl Fn() -> f32) -> Option<f32> {
        let slot = &self.slots[i];
        for _ in 0..4 {
            let s = slot.state.load(Ordering::Acquire);
            if s & 1 == 0 {
                return None;
            }
            let p = slot.packed.load(Ordering::Acquire);
            if slot.state.load(Ordering::Acquire) != s {
                continue; // a set landed while reading: look again
            }
            // the real value is read after the override, so it is never older than the override's baseline
            if real().to_bits() != p as u32 {
                if self.clear_if(i, s) {
                    return None;
                }
                continue; // a newer set replaced it: look at that one
            }
            return Some(f32::from_bits((p >> 32) as u32));
        }
        None
    }

    #[inline]
    fn effective(&self, ptr: ParamPtr, real: impl Fn() -> f32) -> Option<f32> {
        if self.any.load(Ordering::Acquire) == 0 {
            return None;
        }
        let i = self.slots.iter().position(|s| s.ptr == ptr)?;
        self.effective_at(i, real)
    }

    fn target(&self, i: usize) -> f32 {
        f32::from_bits((self.slots[i].packed.load(Ordering::Acquire) >> 32) as u32)
    }
}

thread_local! {
    static SCOPE: Cell<*const Overrides> = const { Cell::new(std::ptr::null()) };
}

/// While alive, `.eff()` and [`shown_normalized`] on this thread see the instance's overrides.
pub struct Scope<'a> {
    prev: *const Overrides,
    _o: PhantomData<&'a Overrides>,
}

impl Drop for Scope<'_> {
    fn drop(&mut self) {
        let prev = self.prev;
        SCOPE.with(|s| s.set(prev));
    }
}

#[inline]
fn scoped<R>(f: impl FnOnce(&Overrides) -> Option<R>) -> Option<R> {
    let p = SCOPE.with(|s| s.get());
    if p.is_null() {
        return None;
    }
    // SAFETY: the pointer was set by a live `Scope`, which borrows the table for its lifetime
    f(unsafe { &*p })
}

/// Read a parameter the way the DSP should see it: the hub's value while one is in effect, else
/// exactly `.value()`. Use it in the code that turns parameters into DSP settings (`to_dsp`), which
/// `ij_device_plugin!` runs inside the instance's [`Scope`]. Outside a scope it is `.value()`.
pub trait Eff: Param {
    fn eff(&self) -> Self::Plain;
}

impl<P: Param> Eff for P {
    #[inline]
    fn eff(&self) -> P::Plain {
        // a dial change still gliding (mods.rs, dial smoothing): the glided value plus any offset
        if let Some(g) = crate::mods::scoped_glide(self.as_ptr()) {
            let offset = crate::mods::scoped_offset(self.as_ptr());
            return self.preview_plain((g + offset).clamp(0.0, 1.0));
        }
        let hub = scoped(|o| o.effective(self.as_ptr(), || self.unmodulated_normalized_value()));
        // per-parameter modulation (mods.rs): an offset on top, only inside a `Mods` scope
        let offset = crate::mods::scoped_offset(self.as_ptr());
        if offset != 0.0 {
            let n = hub.unwrap_or_else(|| self.modulated_normalized_value());
            return self.preview_plain((n + offset).clamp(0.0, 1.0));
        }
        match hub {
            Some(n) => self.preview_plain(n),
            None => self.modulated_plain_value(),
        }
    }
}

/// The normalised host value the DSP follows, before modulation offsets: the hub's value while one
/// is in effect (inside the instance's [`Scope`]), else the parameter's own.
pub(crate) fn base_normalized(ptr: ParamPtr) -> f32 {
    // SAFETY: `ptr` comes from the instance's own parameter table, alive as long as its `Mods`
    let real = || unsafe { ptr.unmodulated_normalized_value() };
    scoped(|o| o.effective(ptr, real)).unwrap_or_else(|| unsafe { ptr.modulated_normalized_value() })
}

/// The normalised value a control should show (the hub's value while one is in effect).
pub fn shown_normalized<P: Param>(p: &P) -> f32 {
    scoped(|o| o.effective(p.as_ptr(), || p.unmodulated_normalized_value())).unwrap_or_else(|| p.modulated_normalized_value())
}

/// Real-unit value of a normalised one (`ParamPtr::preview_plain` passes booleans through unsnapped).
unsafe fn plain_of(p: ParamPtr, n: f32) -> f32 {
    match p {
        ParamPtr::BoolParam(_) => (n > 0.5) as u8 as f32,
        _ => p.preview_plain(n),
    }
}

/// Normalised value of a real-unit one.
unsafe fn norm_of(p: ParamPtr, v: f32) -> f32 {
    match p {
        ParamPtr::BoolParam(_) => (v > 0.5) as u8 as f32,
        _ => p.preview_normalized(v),
    }
}

// ---------- the instance ----------

struct Core {
    /// keeps the parameter objects (and so the pointers below) alive
    _params: Arc<dyn Params>,
    ids: Vec<String>,
    ov: Overrides,
    meters: Option<Arc<Meters>>,
    in_peak: AtomicF32,
    out_peak: AtomicF32,
    api: Mutex<String>,
    sample_rate: AtomicU32,
    latency: AtomicU32,
    identify_until: AtomicU64,
    gui_seen: AtomicU64,
    reads_overrides: AtomicBool,
}

impl Core {
    fn ptr(&self, i: usize) -> ParamPtr {
        self.ov.slots[i].ptr
    }

    /// (normalised, real units) the DSP uses now.
    fn current(&self, i: usize) -> (f32, f32) {
        let p = self.ptr(i);
        // SAFETY: `_params` keeps every parameter alive for as long as this Core exists
        unsafe {
            let n = self.ov.effective_at(i, || p.unmodulated_normalized_value()).unwrap_or_else(|| p.modulated_normalized_value());
            (n, plain_of(p, n))
        }
    }

    fn value(&self, i: usize, n: f32) -> ParamValue {
        let p = self.ptr(i);
        unsafe { ParamValue { n, v: plain_of(p, n), s: p.normalized_value_to_string(n, true) } }
    }

    fn gui_open(&self) -> bool {
        ij_link::now_ms().saturating_sub(self.gui_seen.load(Ordering::Relaxed)) < GUI_FRESH_MS && self.gui_seen.load(Ordering::Relaxed) != 0
    }
}

impl Source for Core {
    fn schema(&self) -> Vec<ParamInfo> {
        (0..self.ids.len())
            .map(|i| {
                let p = self.ptr(i);
                // SAFETY: see `current`
                unsafe {
                    let steps = p.step_count();
                    let flags = p.flags();
                    ParamInfo {
                        id: self.ids[i].clone(),
                        name: p.name().to_string(),
                        unit: p.unit().trim().to_string(),
                        kind: match p {
                            ParamPtr::FloatParam(_) => ParamKind::Float,
                            ParamPtr::IntParam(_) => ParamKind::Int,
                            ParamPtr::BoolParam(_) => ParamKind::Bool,
                            ParamPtr::EnumParam(_) => ParamKind::Enum,
                        },
                        default: p.default_normalized_value(),
                        default_v: p.default_plain_value(),
                        min: plain_of(p, 0.0),
                        max: plain_of(p, 1.0),
                        steps: steps.map(|s| s as u32),
                        choices: steps.filter(|s| *s > 0 && *s <= 64).map(|s| (0..=s).map(|k| p.normalized_value_to_string(k as f32 / s as f32, false)).collect()),
                        automatable: !flags.intersects(ParamFlags::NON_AUTOMATABLE | ParamFlags::HIDDEN),
                        hidden: flags.contains(ParamFlags::HIDDEN),
                    }
                }
            })
            .collect()
    }

    fn sample(&self, out: &mut Vec<(f32, f32)>) {
        out.extend((0..self.ids.len()).map(|i| self.current(i)));
    }

    fn display(&self, i: usize, n: f32) -> String {
        unsafe { self.ptr(i).normalized_value_to_string(n, true) }
    }

    fn pending(&self, out: &mut Vec<usize>) {
        if self.ov.any.load(Ordering::Acquire) == 0 {
            return;
        }
        for i in 0..self.ids.len() {
            let real = unsafe { self.ptr(i).unmodulated_normalized_value() };
            if self.ov.effective_at(i, || real).is_some() {
                out.push(i);
            }
        }
    }

    fn meters(&self, out: &mut Vec<(String, f32)>) {
        out.push(("in_peak_db".into(), self.in_peak.load()));
        out.push(("out_peak_db".into(), self.out_peak.load()));
        if let Some(m) = &self.meters {
            let gr = m.gr_db.load();
            if gr.is_finite() {
                out.push(("gr_db".into(), gr));
            }
        }
    }

    fn reset_meters(&self) {
        // the kit's meters hold no peaks or averages on the plugin side (the editor does the
        // ballistics); start the link's readings again from silence
        self.in_peak.store(-100.0);
        self.out_peak.store(-100.0);
    }

    fn set(&self, values: &[(usize, SetValue)], _label: &str) -> SetOutcome {
        let mut out = SetOutcome::default();
        let mut changed = false;
        for (i, v) in values {
            let i = *i;
            if i >= self.ids.len() {
                continue;
            }
            let p = self.ptr(i);
            // SAFETY: see `current`; the parameter's own conversions clamp to its range
            let target = unsafe {
                let n = match v {
                    SetValue::Plain(x) => Some(norm_of(p, *x as f32)),
                    SetValue::Norm { n } => Some(*n as f32),
                    SetValue::Text(t) => p.string_to_normalized_value(&proto::clip_text(t, proto::MAX_TEXT)),
                };
                // snap to what the parameter can hold (steps, step size)
                n.filter(|n| n.is_finite()).map(|n| norm_of(p, plain_of(p, n.clamp(0.0, 1.0))).clamp(0.0, 1.0))
            };
            let Some(target) = target else {
                out.results.push((i, Err(if matches!(v, SetValue::Text(_)) { "bad_text" } else { "bad_value" })));
                continue;
            };
            let (now_n, _) = self.current(i);
            let prev = self.value(i, now_n);
            let real = unsafe { p.unmodulated_normalized_value() };
            if target.to_bits() == real.to_bits() {
                self.ov.clear(i);
            } else if target.to_bits() != now_n.to_bits() {
                self.ov.set(i, target, real);
                changed = true;
            }
            out.results.push((i, Ok((prev, self.value(i, target)))));
        }
        out.pending = changed && !self.gui_open();
        out
    }

    fn identify(&self) {
        self.identify_until.store(ij_link::now_ms() + IDENTIFY_MS, Ordering::Relaxed);
    }

    fn description(&self) -> Description {
        Description {
            api: self.api.lock().unwrap().clone(),
            sample_rate: f32::from_bits(self.sample_rate.load(Ordering::Relaxed)),
            latency: self.latency.load(Ordering::Relaxed),
            host_track: None,
        }
    }

    fn bypass(&self) -> Option<String> {
        (0..self.ids.len()).find(|&i| unsafe { self.ptr(i).flags() }.contains(ParamFlags::BYPASS)).map(|i| self.ids[i].clone())
    }
}

/// One plugin instance's link to the hub. Create it in the plugin's `Default` (cheap, no thread),
/// call [`PluginLink::activate`] in `initialize`.
pub struct PluginLink {
    client: Link,
    core: Arc<Core>,
}

/// "com.ironjawaudio.fet76" -> "fet76"
pub fn slug_from_clap_id(clap_id: &str) -> String {
    let last = clap_id.rsplit('.').next().unwrap_or(clap_id).to_lowercase();
    let s: String = last.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').take(32).collect();
    if s.is_empty() {
        "plugin".into()
    } else {
        s
    }
}

impl PluginLink {
    pub fn new(slug: &str, name: &str, version: &str, params: Arc<dyn Params>, meters: Option<Arc<Meters>>) -> Arc<PluginLink> {
        let map = params.param_map();
        let ids = map.iter().map(|(id, _, _)| id.clone()).collect();
        let ov = Overrides::new(map.iter().map(|(_, p, _)| *p));
        let core = Arc::new(Core {
            _params: params,
            ids,
            ov,
            meters,
            in_peak: AtomicF32::new(-100.0),
            out_peak: AtomicF32::new(-100.0),
            api: Mutex::new(String::new()),
            sample_rate: AtomicU32::new(0),
            latency: AtomicU32::new(0),
            identify_until: AtomicU64::new(0),
            gui_seen: AtomicU64::new(0),
            reads_overrides: AtomicBool::new(false),
        });
        let client = Link::new(Info { slug: slug_from_clap_id(slug), name: name.into(), version: version.into() }, core.clone());
        Arc::new(PluginLink { client, core })
    }

    /// Say that the plugin's DSP reads its parameters through `.eff()` (the macro's plugins do),
    /// so a hub `set` takes effect in the audio even while the editor is closed.
    pub fn set_reads_overrides(&self, yes: bool) {
        self.core.reads_overrides.store(yes, Ordering::Relaxed);
    }

    /// From `initialize`: register with the hub link (starts this binary's link thread if needed).
    pub fn activate(&self, api: PluginApi, sample_rate: f32, latency: u32) {
        *self.core.api.lock().unwrap() = api.to_string();
        self.core.sample_rate.store(sample_rate.to_bits(), Ordering::Relaxed);
        self.core.latency.store(latency, Ordering::Relaxed);
        self.client.start();
    }

    /// Audio thread safe: the latency now reported to the host.
    #[inline]
    pub fn set_latency(&self, samples: u32) {
        self.core.latency.store(samples, Ordering::Relaxed);
    }

    /// Audio thread safe: true while a hub is connected.
    #[inline]
    pub fn linked(&self) -> bool {
        self.client.linked()
    }

    /// The audio-thread side; keep it in the plugin struct (create it off the audio thread).
    pub fn audio(self: &Arc<Self>) -> LinkAudio {
        LinkAudio { fp: self.client.fingerprinter(), link: self.clone() }
    }

    /// Make `.eff()` on this thread see this instance's hub values (audio thread: around
    /// `to_dsp`; editor: around drawing). No allocation.
    #[inline]
    pub fn scope(&self) -> Scope<'_> {
        let prev = SCOPE.with(|s| s.replace(&self.core.ov as *const Overrides));
        Scope { prev, _o: PhantomData }
    }

    /// Call at the start of every editor frame (GUI thread): passes hub values the host has not
    /// heard about to the host, all in one gesture.
    pub fn gui_frame(&self, setter: &ParamSetter) {
        self.core.gui_seen.store(ij_link::now_ms().max(1), Ordering::Relaxed);
        let ov = &self.core.ov;
        if ov.any.load(Ordering::Acquire) == 0 {
            return;
        }
        let todo: Vec<(usize, f32)> = (0..ov.slots.len())
            .filter(|&i| ov.slots[i].active() && !ov.slots[i].told.load(Ordering::Acquire))
            .map(|i| (i, ov.target(i)))
            .collect();
        if todo.is_empty() {
            return;
        }
        let ctx = setter.raw_context;
        // SAFETY: the pointers come from this plugin's own param map; this is the GUI thread
        unsafe {
            for &(i, _) in &todo {
                ctx.raw_begin_set_parameter(ov.slots[i].ptr);
            }
            for &(i, n) in &todo {
                ctx.raw_set_parameter_normalized(ov.slots[i].ptr, n);
            }
            for &(i, _) in &todo {
                ctx.raw_end_set_parameter(ov.slots[i].ptr);
                ov.slots[i].told.store(true, Ordering::Release);
            }
        }
    }

    /// True while the editor should show the "linked" mark.
    pub fn identify_flash(&self) -> bool {
        ij_link::now_ms() < self.core.identify_until.load(Ordering::Relaxed)
    }

    /// The instance id (32 lowercase hex characters).
    pub fn id(&self) -> String {
        self.client.id()
    }

    /// The underlying client (id changes, routes, hub data).
    pub fn client(&self) -> &Link {
        &self.client
    }

    /// The persisted field: id, hub values not yet in the host, hub data.
    pub fn persist(&self) -> String {
        let mut ov = serde_json::Map::new();
        for i in 0..self.core.ids.len() {
            let real = unsafe { self.core.ptr(i).unmodulated_normalized_value() };
            if let Some(n) = self.core.ov.effective_at(i, || real) {
                let p = unsafe { plain_of(self.core.ptr(i), n) };
                ov.insert(self.core.ids[i].clone(), serde_json::json!({ "n": n, "p": p }));
            }
        }
        let mut o = serde_json::json!({ "id": self.client.id() });
        if !ov.is_empty() {
            o["ov"] = serde_json::Value::Object(ov);
        }
        if let Some(h) = self.client.hub_data() {
            o["hub"] = serde_json::Value::String(h);
        }
        o.to_string()
    }

    /// Load the persisted field (after the host restored the parameters). `None`: a project saved
    /// before ij-link; the fresh id stays.
    pub fn restore(&self, field: Option<&String>) {
        self.core.ov.clear_all();
        let Some(v) = field.and_then(|f| serde_json::from_str::<serde_json::Value>(f).ok()) else {
            self.client.set_hub_data(None);
            return;
        };
        if let Some(id) = v.get("id").and_then(|x| x.as_str()) {
            self.client.set_id(id);
        }
        if let Some(ov) = v.get("ov").and_then(|x| x.as_object()) {
            for (k, e) in ov {
                let (Some(i), Some(n)) = (self.core.ids.iter().position(|id| id == k), e.get("n").and_then(|n| n.as_f64())) else { continue };
                let n = (n as f32).clamp(0.0, 1.0);
                let real = unsafe { self.core.ptr(i).unmodulated_normalized_value() };
                if n.to_bits() != real.to_bits() {
                    self.core.ov.set(i, n, real);
                }
            }
        }
        let hub = v.get("hub").and_then(|x| x.as_str()).map(str::to_string);
        self.client.set_hub_data(hub);
    }
}

/// Audio-thread side of one instance: stream fingerprints and peaks, computed only while a hub is
/// connected. No allocation, no lock, no system call.
pub struct LinkAudio {
    fp: Fingerprinter,
    link: Arc<PluginLink>,
}

fn peak_db<S: AsRef<[f32]>>(chs: &[S]) -> f32 {
    let pk = chs.iter().flat_map(|c| c.as_ref().iter()).fold(0.0f32, |m, x| m.max(x.abs()));
    if pk > 1e-5 {
        20.0 * pk.log10()
    } else {
        -100.0
    }
}

impl LinkAudio {
    /// The block as received (call before processing in place).
    #[inline]
    pub fn input<S: AsRef<[f32]>>(&mut self, chs: &[S]) {
        if self.link.linked() {
            self.link.core.in_peak.store(peak_db(chs));
            self.fp.input(chs);
        } else {
            self.fp.idle();
        }
    }

    /// The block as returned.
    #[inline]
    pub fn output<S: AsRef<[f32]>>(&mut self, chs: &[S]) {
        if self.link.linked() {
            self.link.core.out_peak.store(peak_db(chs));
            self.fp.output(chs);
        }
    }
}

/// Wraps a plugin's params so the link's field is saved and loaded with them. Return it from
/// `Plugin::params()`.
pub struct LinkParams {
    inner: Arc<dyn Params>,
    link: Arc<PluginLink>,
    /// per-dial links and humanize (mods.rs), saved with the project next to the link's field
    mods: Option<Arc<crate::mods::Mods>>,
}

impl LinkParams {
    pub fn new(inner: Arc<dyn Params>, link: Arc<PluginLink>) -> Arc<LinkParams> {
        Arc::new(LinkParams { inner, link, mods: None })
    }
    pub fn with_mods(inner: Arc<dyn Params>, link: Arc<PluginLink>, mods: Arc<crate::mods::Mods>) -> Arc<LinkParams> {
        Arc::new(LinkParams { inner, link, mods: Some(mods) })
    }
}

// SAFETY: every parameter pointer comes from `inner`, which this object keeps alive.
unsafe impl Params for LinkParams {
    fn param_map(&self) -> Vec<(String, ParamPtr, String)> {
        self.inner.param_map()
    }
    fn serialize_fields(&self) -> BTreeMap<String, String> {
        let mut m = self.inner.serialize_fields();
        m.insert(FIELD.to_string(), self.link.persist());
        if let Some(mods) = &self.mods {
            m.insert(crate::mods::FIELD.to_string(), mods.persist());
        }
        m
    }
    fn deserialize_fields(&self, serialized: &BTreeMap<String, String>) {
        self.inner.deserialize_fields(serialized);
        self.link.restore(serialized.get(FIELD));
        if let Some(mods) = &self.mods {
            mods.restore(serialized.get(crate::mods::FIELD));
        }
    }
}

/// Call from `Plugin::filter_state`: hub values saved before the host heard about them become the
/// real parameter values of the loaded state (so the host reads them as the plugin's values).
/// Values that cannot be written that way (an enum stored by name) stay as overrides.
pub fn filter_state(state: &mut PluginState) {
    let Some(text) = state.fields.get(FIELD) else { return };
    let Ok(mut v) = serde_json::from_str::<serde_json::Value>(text) else { return };
    let Some(ov) = v.get_mut("ov").and_then(|x| x.as_object_mut()) else { return };
    let mut done = Vec::new();
    for (k, e) in ov.iter() {
        let Some(p) = e.get("p").and_then(|x| x.as_f64()).filter(|x| x.is_finite()) else { continue };
        let p = p as f32;
        let new = match state.params.get(k) {
            Some(StateValue::F32(_)) => StateValue::F32(p),
            Some(StateValue::I32(_)) => StateValue::I32(p.round() as i32),
            Some(StateValue::Bool(_)) => StateValue::Bool(p >= 0.5),
            _ => continue,
        };
        state.params.insert(k.clone(), new);
        done.push(k.clone());
    }
    for k in done {
        ov.remove(&k);
    }
    if ov.is_empty() {
        v.as_object_mut().unwrap().remove("ov");
    }
    state.fields.insert(FIELD.to_string(), v.to_string());
}

#[cfg(test)]
mod tests {
    use super::*;
    use nih_plug::prelude::*;

    #[derive(Enum, PartialEq, Clone, Copy, Debug)]
    enum Mode {
        A,
        B,
        C,
    }

    #[derive(Params)]
    struct P {
        #[id = "gain"]
        gain: FloatParam,
        #[id = "mode"]
        mode: EnumParam<Mode>,
        #[id = "on"]
        on: BoolParam,
    }

    fn p() -> Arc<P> {
        Arc::new(P {
            gain: FloatParam::new("Gain", 0.0, FloatRange::Linear { min: -12.0, max: 12.0 }).with_unit(" dB"),
            mode: EnumParam::new("Mode", Mode::A),
            on: BoolParam::new("On", true),
        })
    }

    fn link(params: &Arc<P>) -> Arc<PluginLink> {
        let l = PluginLink::new("com.ironjawaudio.test", "Test", "1", params.clone(), None);
        l.set_reads_overrides(true);
        l
    }

    /// Dial smoothing (mods.rs): a jump glides linearly over GLIDE_SECONDS, stepped dials jump,
    /// a settled dial reads exactly as without smoothing, and a snap (initialize, reset) skips the glide.
    #[test]
    fn a_dial_jump_glides_and_settles_on_the_exact_value() {
        let params = p();
        let l = link(&params);
        let mods = crate::mods::Mods::new(params.clone());
        mods.prepare_with(None, 48_000.0, ij_tap::InstanceId::random(), "Test");
        let step = |mods: &crate::mods::Mods| {
            let g = {
                let _s = l.scope();
                mods.glide_begin()
            };
            let v = {
                let _s = l.scope();
                let _m = mods.scope();
                (params.gain.eff(), params.mode.eff())
            };
            if g {
                mods.glide_advance(crate::mods::GLIDE_CHUNK);
            }
            (g, v)
        };
        // the first look snaps, nothing glides at rest
        assert_eq!(step(&mods), (false, (0.0, Mode::A)));
        assert_eq!(step(&mods), (false, (0.0, Mode::A)));
        l.core.set(&[(0, SetValue::Plain(12.0)), (1, SetValue::Text("C".into()))], "t");
        let chunks = (crate::mods::GLIDE_SECONDS * 48_000.0 / crate::mods::GLIDE_CHUNK as f32).ceil() as usize;
        let mut seen = Vec::new();
        for _ in 0..chunks + 2 {
            let (_, (gain, mode)) = step(&mods);
            assert_eq!(mode, Mode::C, "a stepped dial is not smoothed");
            seen.push(gain);
        }
        assert_eq!(seen[0], 0.0, "the first chunk still renders the old value");
        assert!(seen.windows(2).all(|w| w[1] >= w[0]), "rises monotonically: {seen:?}");
        let biggest = seen.windows(2).map(|w| w[1] - w[0]).fold(0.0f32, f32::max);
        assert!(biggest < 12.0 / chunks as f32 * 1.01, "even steps: {biggest}");
        assert_eq!(seen.last().unwrap().to_bits(), 12.0f32.to_bits(), "settles on the exact value");
        assert!(!mods.gliding());
        // after a snap the next value is taken as it is
        l.core.set(&[(0, SetValue::Plain(-6.0))], "t");
        mods.snap();
        assert_eq!(step(&mods), (false, (-6.0, Mode::C)));
    }

    #[test]
    fn eff_is_value_without_overrides_and_the_hub_value_with_one() {
        let params = p();
        let l = link(&params);
        {
            let _s = l.scope();
            assert_eq!(params.gain.eff().to_bits(), params.gain.value().to_bits());
            assert_eq!(params.mode.eff(), Mode::A);
        }
        let out = l.core.set(&[(0, SetValue::Plain(6.0)), (1, SetValue::Text("C".into())), (2, SetValue::Norm { n: 0.2 })], "t");
        assert!(out.pending, "no editor: the host is not told yet");
        let (prev, now) = out.results[0].1.clone().unwrap();
        assert_eq!((prev.v, now.v), (0.0, 6.0));
        assert_eq!(out.results[2].1.clone().unwrap().1.v, 0.0, "a bool snaps");
        {
            let _s = l.scope();
            assert_eq!(params.gain.eff(), 6.0);
            assert_eq!(params.mode.eff(), Mode::C);
            assert!(!params.on.eff());
            assert_eq!(shown_normalized(&params.gain), 0.75);
        }
        // outside a scope nothing changes
        assert_eq!(params.gain.eff(), 0.0);
        let mut pend = Vec::new();
        l.core.pending(&mut pend);
        assert_eq!(pend, vec![0, 1, 2]);
        let mut s = Vec::new();
        l.core.sample(&mut s);
        assert_eq!(s[0], (0.75, 6.0));
        // out-of-range and unparsable values
        let out = l.core.set(&[(0, SetValue::Plain(99.0)), (1, SetValue::Text("Z".into())), (0, SetValue::Norm { n: f64::NAN })], "t");
        assert_eq!(out.results[0].1.clone().unwrap().1.v, 12.0, "clamped");
        assert_eq!(out.results[1].1.clone().unwrap_err(), "bad_text");
        assert_eq!(out.results[2].1.clone().unwrap_err(), "bad_value");
    }

    #[test]
    fn the_scope_and_eff_do_not_allocate() {
        let params = p();
        let l = link(&params);
        l.core.set(&[(0, SetValue::Plain(3.0))], "t");
        // the same check nih-plug runs on the audio thread
        assert_no_alloc::assert_no_alloc(|| {
            let _s = l.scope();
            let mut x = 0.0;
            for _ in 0..100 {
                x += params.gain.eff();
            }
            assert_eq!(x, 300.0);
        });
    }

    #[test]
    fn persisted_overrides_become_real_values_on_load() {
        let params = p();
        let l = link(&params);
        l.client.set_hub_data(Some("{\"role\":\"vocal\"}".into()));
        l.core.set(&[(0, SetValue::Plain(-6.0)), (1, SetValue::Text("B".into()))], "t");
        let field = l.persist();
        let id = l.id();
        // a state as nih-plug saves it: real values plus our field
        let mut st = PluginState {
            version: "1".into(),
            params: [("gain".to_string(), StateValue::F32(0.0)), ("mode".to_string(), StateValue::I32(0)), ("on".to_string(), StateValue::Bool(true))].into(),
            fields: [(FIELD.to_string(), field)].into(),
        };
        filter_state(&mut st);
        assert!(matches!(st.params["gain"], StateValue::F32(v) if v == -6.0));
        assert!(matches!(st.params["mode"], StateValue::I32(1)));
        assert!(!st.fields[FIELD].contains("\"ov\""), "converted overrides leave the field");
        // loading into a fresh instance keeps the id and the hub data
        let params2 = p();
        let l2 = link(&params2);
        l2.restore(st.fields.get(FIELD));
        assert_eq!(l2.id(), id);
        assert_eq!(l2.client.hub_data().as_deref(), Some("{\"role\":\"vocal\"}"));
        // an override that cannot be converted survives the reload as an override
        let mut st2 = PluginState {
            version: "1".into(),
            params: [("mode".to_string(), StateValue::String("b".into()))].into(),
            fields: [(FIELD.to_string(), format!(r#"{{"id":"{id}","ov":{{"mode":{{"n":1.0,"p":2.0}}}}}}"#))].into(),
        };
        filter_state(&mut st2);
        assert!(st2.fields[FIELD].contains("\"mode\""));
        l2.restore(st2.fields.get(FIELD));
        let _s = l2.scope();
        assert_eq!(params2.mode.eff(), Mode::C);
    }

    #[test]
    fn the_host_moving_a_parameter_ends_the_override() {
        let params = p();
        let l = link(&params);
        l.core.set(&[(0, SetValue::Plain(6.0))], "t");
        let slot = &l.core.ov;
        // same real value: still overridden
        assert_eq!(slot.effective_at(0, || 0.5), Some(0.75));
        // the real value moved (host automation, the person, or the host catching up)
        assert_eq!(slot.effective_at(0, || 0.6), None);
        assert_eq!(slot.any.load(Ordering::Relaxed), 0);
        // setting the value it already has is a no-op, not an override
        let out = l.core.set(&[(0, SetValue::Plain(0.0))], "t");
        assert!(!out.pending);
        assert_eq!(slot.any.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_new_set_is_never_lost_to_the_audio_thread_ending_an_old_one() {
        // the audio thread keeps seeing a moved real value and ends overrides; the hub keeps
        // setting new ones with the current real value as baseline. After the last set, its
        // override must be in effect.
        use std::sync::atomic::AtomicU32;
        let params = p();
        let l = link(&params);
        let ov = Arc::new(Overrides::new(l.core.ov.slots.iter().map(|s| s.ptr)));
        let real = Arc::new(AtomicU32::new(0f32.to_bits()));
        let stop = Arc::new(AtomicBool::new(false));
        let started = Arc::new(AtomicBool::new(false));
        let (o2, r2, s2, st2) = (ov.clone(), real.clone(), stop.clone(), started.clone());
        let audio = std::thread::spawn(move || {
            let mut n = 0u64;
            st2.store(true, Ordering::Release);
            while !s2.load(Ordering::Acquire) {
                let _ = o2.effective_at(0, || f32::from_bits(r2.load(Ordering::Acquire)));
                n += 1;
            }
            n
        });
        // the race only exists once the audio thread runs: on a busy machine (a parallel test run) it
        // may not have been scheduled yet, which used to fail the last assert for no fault of the code
        while !started.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
        for k in 1..200_000u32 {
            let r = (k % 1000) as f32 / 1000.0;
            // the host moves the parameter, then the hub sets a value with that as baseline
            real.store(r.to_bits(), Ordering::Release);
            ov.set(0, 0.999, r);
            assert_eq!(ov.effective_at(0, || r), Some(0.999), "set {k} was lost");
        }
        stop.store(true, Ordering::Release);
        assert!(audio.join().unwrap() > 0);
        assert_eq!(ov.any.load(Ordering::Acquire), 1);
    }

    #[test]
    fn schema_comes_from_the_param_map() {
        let params = p();
        let l = link(&params);
        let s = l.core.schema();
        assert_eq!(s.len(), 3);
        assert_eq!((s[0].id.as_str(), s[0].kind, s[0].min, s[0].max, s[0].default_v, s[0].unit.as_str()), ("gain", ParamKind::Float, -12.0, 12.0, 0.0, "dB"));
        assert_eq!(s[1].choices.as_ref().unwrap(), &vec!["A".to_string(), "B".into(), "C".into()]);
        assert_eq!(s[2].kind, ParamKind::Bool);
        assert_eq!(slug_from_clap_id("com.ironjawaudio.fet76"), "fet76");
        assert_eq!(l.core.bypass(), None);
    }
}
