//! Per-parameter modulation for every continuous knob of a plugin instance (the engine; no UI here).
//!
//! Two kinds of route can sit on a parameter, any number of them:
//! - **Link**: the knob follows the audio level of another plugin instance's tap (see `docs/tap.md`):
//!   `value = envelope(source audio)` mapped to 0..1, `offset = depth * value`.
//! - **Humanize**: slow smoothed random movement, `offset = amount * r(t)` with `r` in -1..1.
//!
//! The host-visible parameter never moves. The DSP sees `clamp(base + sum of offsets, 0, 1)` (all
//! normalised) through [`crate::link::Eff::eff`] while a [`Mods::scope`] is alive on the thread. Only
//! continuous float parameters take routes (`step_count() == None`).
//!
//! # Wiring it into a plugin
//! ```ignore
//! // Default::default():   let mods = Mods::new(params.clone());
//! // initialize():         mods.prepare(sample_rate, link_id, "FET-76");
//! // save / load:          fields.insert(mods::FIELD, mods.persist());  mods.restore(fields.get(mods::FIELD));
//! // process():
//! mods.publish_in(left, right, time);
//! for each chunk of at most 64 frames {
//!     if mods.active() { mods.advance(frames, chunk_time); }
//!     let p = { let _hub = link.scope(); let _mods = mods.scope(); params.to_dsp(base) };
//!     ...
//! }
//! mods.publish_out(left, right, time - latency);   // see docs/tap.md on stamping TAP_OUT
//! // editor or a timer, a few times a second:  mods.refresh();
//! ```
//!
//! # Threads
//! Audio thread: [`Mods::active`], [`Mods::advance`], [`Mods::publish_in`], [`Mods::publish_out`],
//! [`Mods::scope`] (and `.eff()` inside it). They take no lock that can block (`try_lock` only), do not
//! allocate and make no system call beyond what `ij_tap` documents. Everything else is for
//! `initialize`, the editor or a timer.
//!
//! A change made by the editor is compiled into a new plan off the audio thread and handed over
//! through a `try_lock`ed slot; the audio thread picks it up when the generation counter has moved,
//! carries the follower, filter and random-generator state over by route id, and hands the old plan
//! back so that it is freed off the audio thread.
use crate::AtomicF32;
use ij_tap::envelope::{Band, Envelope};
use ij_tap::{Describe, InstanceId, Publisher, Read, Reader, Taps, Target, NO_TIME, TAP_IN, TAP_OUT};
use nih_plug::params::internals::ParamPtr;
use nih_plug::params::Params;
use serde_json::{json, Value};
use std::cell::Cell;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};

/// Key of the persisted field in the plugin state.
pub const FIELD: &str = "ij-mods";
/// The most routes one instance holds, over all its parameters.
pub const MAX_ROUTES: usize = 64;
/// Depth of a link made with [`Mods::add_link`].
pub const DEFAULT_LINK_DEPTH: f32 = 0.25;

/// `advance` works through its frames in pieces of at most this many.
const CHUNK: usize = 256;
/// A link fades in and out over about this long when its source appears or goes away, seconds.
const PRESENCE_S: f32 = 0.03;
/// The longest saved field `restore` looks at, bytes.
const MAX_FIELD_BYTES: usize = 1 << 20;

// ---------- public types ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RouteId(pub u32);

#[derive(Debug, Clone, PartialEq)]
pub struct Route {
    pub id: RouteId,
    /// nih-plug parameter id
    pub param: String,
    pub enabled: bool,
    /// Link: -1..1, a fraction of the knob's full range. Humanize: the amount, 0..1.
    pub depth: f32,
    pub kind: RouteKind,
}

#[derive(Debug, Clone, PartialEq)]
pub enum RouteKind {
    Link(LinkRoute),
    Humanize(HumanizeRoute),
}

#[derive(Debug, Clone, PartialEq)]
pub struct LinkRoute {
    pub source: InstanceId,
    pub tap: u32,
    /// remembered for display while the source is missing
    pub source_name: String,
    /// gain before the follower, dB
    pub sensitivity_db: f32,
    /// the level that maps to 0, dBFS
    pub floor_db: f32,
    /// the level that maps to 1, dBFS (kept at least 1 dB above the floor)
    pub ceiling_db: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
    /// -1..1, 0 = linear. Above 0 the value stays low until the level is near the ceiling
    /// (`x^(4^curve)`); below 0 it rises early.
    pub curve: f32,
    /// quiet = 1, loud = 0
    pub invert: bool,
    /// detector high-pass, Hz; 0 = off
    pub hp_hz: f32,
    /// detector low-pass, Hz; 0 = off
    pub lp_hz: f32,
}

impl Default for LinkRoute {
    fn default() -> Self {
        Self {
            source: InstanceId::NONE,
            tap: TAP_OUT,
            source_name: String::new(),
            sensitivity_db: 0.0,
            floor_db: -48.0,
            ceiling_db: -6.0,
            attack_ms: 5.0,
            release_ms: 120.0,
            curve: 0.0,
            invert: false,
            hp_hz: 0.0,
            lp_hz: 0.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct HumanizeRoute {
    /// how often a new random target is drawn, Hz (0.01..40)
    pub rate_hz: f32,
    /// 0..1: 0 = steps, 1 = a smoothing time constant of one period
    pub smooth: f32,
}

impl Default for HumanizeRoute {
    fn default() -> Self {
        Self { rate_hz: 2.0, smooth: 0.7 }
    }
}

/// One entry of the source picker.
#[derive(Debug, Clone, PartialEq)]
pub struct SourceInfo {
    pub id: InstanceId,
    pub tap: u32,
    /// for display, e.g. "FET-76 · out"
    pub name: String,
    /// one of this instance's own taps
    pub is_self: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteStatus {
    Live,
    /// the source was not found (not loaded, removed, or taps are not available)
    Waiting,
    /// the source is there but is not writing audio
    Stale,
    /// the source runs at another sample rate
    RateMismatch,
    /// the route is switched off
    Off,
}

const ST_LIVE: u8 = 0;
const ST_WAITING: u8 = 1;
const ST_STALE: u8 = 2;
const ST_RATE: u8 = 3;

// ---------- shared pieces ----------

struct Slot {
    id: String,
    ptr: ParamPtr,
    /// the summed offset of this parameter's routes, normalised; written by the audio thread only
    offset: AtomicF32,
    /// Dial smoothing, audio thread only. `glide`: the normalised value the DSP sees while a host
    /// change is being glided to, NaN when settled (then `.eff()` takes its usual, exact path).
    glide: AtomicF32,
    /// the host value (normalised) the last glide step saw, NaN before the first
    target: AtomicF32,
    /// normalised units per sample of the glide in progress
    glide_rate: AtomicF32,
}

/// How long a dial change takes to reach the DSP: long enough that a jump does not click, short
/// enough to feel immediate.
pub const GLIDE_SECONDS: f32 = 0.05;
/// Chunk length while a glide runs.
pub const GLIDE_CHUNK: usize = 16;

/// What the audio thread reports about one route.
struct Shared {
    level: AtomicF32,
    status: AtomicU8,
}

struct Entry {
    route: Route,
    shared: Arc<Shared>,
}

/// Editor-side state, behind `Mods::ui`. The audio thread never touches it.
struct Ui {
    routes: Vec<Entry>,
    next_id: u32,
    seed: u64,
    taps: Option<Taps>,
    /// the id `prepare` was last asked to publish under
    requested: InstanceId,
    /// the id this instance is published under (differs from `requested` for a duplicated instance)
    id: InstanceId,
    /// the "self" id of the state last restored: routes to it are routes to this instance
    saved_self: InstanceId,
    rate: f32,
    /// one per distinct source the link routes name
    targets: Vec<(InstanceId, u32, Arc<Target>)>,
    seen_registry: Option<u32>,
}

#[derive(Default)]
struct Handoff {
    /// a plan the audio thread has not picked up yet
    next: Option<Box<Plan>>,
    /// the plan the audio thread replaced, waiting to be freed off the audio thread
    trash: Option<Box<Plan>>,
}

/// Audio-thread state, behind `Mods::audio` (`try_lock` on the audio thread; `prepare` is the only
/// other user and does not run while the host is processing).
struct Audio {
    pub_in: Option<Publisher>,
    pub_out: Option<Publisher>,
    plan: Box<Plan>,
    seen: u64,
    /// The host is getting through audio much faster than real time, measured over the last tenth
    /// of a second of audio: an offline render. Not every host says so (REAPER does not tell a CLAP
    /// plugin), so this stands in for it, as in Spacemaker's link.
    fast: bool,
    speed_since: Option<std::time::Instant>,
    speed_frames: u64,
    /// chunks to go before an offline read may wait again, after a wait that ran out
    no_wait_for: u32,
}

/// How long an offline read waits for the source's track to render the samples it needs.
const OFFLINE_WAIT: std::time::Duration = std::time::Duration::from_millis(25);
/// "Much faster than real time": this many times.
const FAST_FACTOR: f64 = 2.5;

// ---------- the compiled plan ----------

struct Src {
    id: InstanceId,
    tap: u32,
    target: Arc<Target>,
    reader: Option<Reader>,
    buf: Vec<f32>,
    read: Read,
}

struct LinkRt {
    id: RouteId,
    src: usize,
    acc: usize,
    depth: f32,
    gain: f32,
    floor_db: f32,
    inv_span: f32,
    exponent: f32,
    invert: bool,
    attack_ms: f32,
    release_ms: f32,
    hp_hz: f32,
    lp_hz: f32,
    band: Option<Band>,
    env: Envelope,
    /// 0..1: fades the route in when its source is there and out when it is not
    presence: f32,
    shared: Arc<Shared>,
}

struct HumRt {
    id: RouteId,
    acc: usize,
    amount: f32,
    /// samples between two targets
    period: f64,
    /// smoothing time constant, samples; 0 = steps
    tau: f64,
    rng: u32,
    target: f32,
    y: f32,
    /// samples until the next target
    left: f64,
    shared: Arc<Shared>,
}

/// The enabled routes, ready to run, with every buffer they need.
struct Plan {
    rate: f32,
    sources: Vec<Src>,
    links: Vec<LinkRt>,
    hums: Vec<HumRt>,
    /// (slot, this chunk's sum) for each parameter with an enabled route
    sums: Vec<(usize, f32)>,
    scratch: Vec<f32>,
}

impl Plan {
    fn empty(rate: f32) -> Box<Plan> {
        Box::new(Plan { rate, sources: Vec::new(), links: Vec::new(), hums: Vec::new(), sums: Vec::new(), scratch: Vec::new() })
    }

    /// Takes the running state of the plan this one replaces, route by route. No allocation: state
    /// is swapped, and `old` is freed later, off the audio thread.
    fn adopt(&mut self, old: &mut Plan) {
        let same_rate = self.rate.to_bits() == old.rate.to_bits();
        let Plan { sources, links, hums, .. } = self;
        let Plan { sources: old_sources, links: old_links, hums: old_hums, .. } = old;
        for l in links.iter_mut() {
            let Some(o) = old_links.iter_mut().find(|o| o.id == l.id) else { continue };
            let (s, os) = (&sources[l.src], &old_sources[o.src]);
            if !same_rate || s.id != os.id || s.tap != os.tap {
                continue;
            }
            std::mem::swap(&mut l.env, &mut o.env);
            l.env.set_times(l.attack_ms, l.release_ms);
            l.presence = o.presence;
            if l.hp_hz.to_bits() == o.hp_hz.to_bits() && l.lp_hz.to_bits() == o.lp_hz.to_bits() {
                std::mem::swap(&mut l.band, &mut o.band);
            }
        }
        for s in sources.iter_mut() {
            let Some(o) = old_sources.iter_mut().find(|o| o.id == s.id && o.tap == s.tap) else { continue };
            if s.reader.is_some() && o.reader.is_some() {
                // keeps the reader's place in the source's stream
                std::mem::swap(&mut s.reader, &mut o.reader);
                if let Some(r) = s.reader.as_mut() {
                    r.set_sample_rate(self.rate);
                }
            }
            s.read = o.read;
        }
        for h in hums.iter_mut() {
            let Some(o) = old_hums.iter().find(|o| o.id == h.id) else { continue };
            h.rng = o.rng;
            h.target = o.target;
            h.y = o.y;
            h.left = if same_rate { o.left.min(h.period) } else { 0.0 };
        }
    }

    /// `n` frames (at most `CHUNK`) starting at host position `time`.
    /// `wait`: in an offline render, the moment by which every wait in this block must be over (a
    /// read may wait briefly for the source's track to get this far; never in real time). Returns
    /// true when such a wait ran out.
    fn step(&mut self, n: usize, time: i64, wait: Option<std::time::Instant>) -> bool {
        let Plan { rate, sources, links, hums, sums, scratch } = self;
        for s in sums.iter_mut() {
            s.1 = 0.0;
        }
        let mut timed_out = false;
        for s in sources.iter_mut() {
            s.read = match s.reader.as_mut() {
                Some(reader) => {
                    reader.follow(&s.target);
                    let left = wait.map(|d| d.saturating_duration_since(std::time::Instant::now())).unwrap_or_default();
                    if !left.is_zero() && time != NO_TIME {
                        let (read, out) = reader.read_waiting(&mut s.buf[..n], time, left);
                        timed_out |= out;
                        read
                    } else {
                        reader.read(&mut s.buf[..n], time)
                    }
                }
                None => Read::Gone,
            };
        }
        let fade = 1.0 - (-(n as f32) / (PRESENCE_S * *rate)).exp();
        for l in links.iter_mut() {
            let src = &sources[l.src];
            let key: &[f32] = match l.band.as_mut() {
                Some(band) => {
                    let key = &mut scratch[..n];
                    key.copy_from_slice(&src.buf[..n]);
                    band.process(key);
                    key
                }
                None => &src.buf[..n],
            };
            for k in key {
                l.env.next(*k * l.gain);
            }
            let db = 20.0 * l.env.value().max(1e-9).log10();
            let mut v = ((db - l.floor_db) * l.inv_span).clamp(0.0, 1.0);
            if l.exponent != 1.0 {
                v = v.powf(l.exponent);
            }
            if l.invert {
                v = 1.0 - v;
            }
            // A source that is registered but silent (stale) counts as silence; one that is not there
            // (or cannot be read) takes the route out altogether, whatever `invert` says.
            let (status, there) = match src.read {
                Read::Aligned | Read::Latest => (ST_LIVE, 1.0),
                Read::Stale => (ST_STALE, 1.0),
                Read::RateMismatch => (ST_RATE, 0.0),
                Read::Gone => (ST_WAITING, 0.0),
            };
            l.presence += (there - l.presence) * fade;
            if (there - l.presence).abs() < 1e-4 {
                l.presence = there;
            }
            let v = v * l.presence;
            l.shared.level.store(v);
            l.shared.status.store(status, Ordering::Relaxed);
            sums[l.acc].1 += l.depth * v;
        }
        for h in hums.iter_mut() {
            let mut todo = n as f64;
            while todo > 0.0 {
                if h.left <= 0.0 {
                    h.target = next_random(&mut h.rng);
                    h.left += h.period;
                }
                let run = todo.min(h.left);
                h.y = if h.tau > 0.0 { h.target + (h.y - h.target) * (-run / h.tau).exp() as f32 } else { h.target };
                h.left -= run;
                todo -= run;
            }
            h.shared.level.store(h.y);
            sums[h.acc].1 += h.amount * h.y;
        }
        timed_out
    }
}

/// xorshift32, mapped to -1..1.
#[inline]
fn next_random(state: &mut u32) -> f32 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    *state = x;
    (x >> 8) as f32 / (1u32 << 23) as f32 - 1.0
}

/// A generator state for one route: never zero, different for every (seed, route).
fn route_seed(seed: u64, id: RouteId) -> u32 {
    let mut z = seed ^ (id.0 as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    ((z ^ (z >> 31)) as u32) | 1
}

// ---------- the thread-local scope ----------

thread_local! {
    static SCOPE: Cell<*const Mods> = const { Cell::new(std::ptr::null()) };
}

/// While alive, `.eff()` on this thread adds the instance's modulation offsets.
pub struct ModScope<'a> {
    prev: *const Mods,
    _mods: PhantomData<&'a Mods>,
}

impl Drop for ModScope<'_> {
    fn drop(&mut self) {
        let prev = self.prev;
        SCOPE.with(|s| s.set(prev));
    }
}

/// The offset `.eff()` adds for this parameter: 0 outside a [`Mods::scope`], for a parameter without
/// routes, and for an instance with nothing enabled. No allocation, no lock.
#[inline]
pub(crate) fn scoped_offset(ptr: ParamPtr) -> f32 {
    let p = SCOPE.with(|s| s.get());
    if p.is_null() {
        return 0.0;
    }
    // SAFETY: the pointer was set by a live `ModScope`, which borrows the `Mods` for its lifetime
    unsafe { &*p }.raw_offset(ptr)
}

/// The glided normalised value `.eff()` uses for this parameter while a dial glide runs (inside a
/// [`Mods::scope`]); None when settled or outside a scope.
#[inline]
pub(crate) fn scoped_glide(ptr: ParamPtr) -> Option<f32> {
    let p = SCOPE.with(|s| s.get());
    if p.is_null() {
        return None;
    }
    // SAFETY: as in `scoped_offset`
    unsafe { &*p }.raw_glide(ptr)
}

/// The address of a float parameter, the key of `Mods::by_addr`.
#[inline]
fn addr(ptr: ParamPtr) -> Option<usize> {
    match ptr {
        ParamPtr::FloatParam(p) => Some(p as usize),
        _ => None,
    }
}

// ---------- Mods ----------

/// The modulation engine of one plugin instance. Use it as `Arc<Mods>`.
pub struct Mods {
    /// keeps the parameter objects (and so the pointers in `slots`) alive
    _params: Arc<dyn Params>,
    slots: Box<[Slot]>,
    /// (address of the parameter, slot index), sorted by address: `.eff()` finds a parameter's
    /// slot in a few steps however many parameters a plugin has (Pulsar has hundreds)
    by_addr: Box<[(usize, usize)]>,
    /// The audio thread has work to do: a plan with enabled routes is running or waiting. Set by
    /// the editor side when it hands over such a plan, cleared by the audio thread when it has
    /// taken a plan without any and zeroed the offsets.
    active: AtomicBool,
    /// a dial glide is in progress (see `glide_begin`)
    gliding: AtomicBool,
    /// the next glide step takes every host value as it is (after initialize and reset)
    snap_next: AtomicBool,
    glide_sr: AtomicF32,
    /// the host said it renders offline (see `set_offline`)
    offline: AtomicBool,
    generation: AtomicU64,
    ui: Mutex<Ui>,
    handoff: Mutex<Handoff>,
    audio: Mutex<Audio>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// For the audio thread: the lock if nobody holds it, never a wait.
#[inline]
fn try_lock<T>(m: &Mutex<T>) -> Option<MutexGuard<'_, T>> {
    match m.try_lock() {
        Ok(g) => Some(g),
        Err(TryLockError::Poisoned(e)) => Some(e.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

impl Mods {
    // ----- not the audio thread -----

    /// One per plugin instance. The slot table comes from `param_map()`: continuous float
    /// parameters only.
    pub fn new(params: Arc<dyn Params>) -> Arc<Mods> {
        let slots: Box<[Slot]> = params
            .param_map()
            .into_iter()
            // SAFETY: `params` is kept alive by the `Mods`, and with it every parameter
            // continuous floats only, and never a setting the plugin marked not automatable (it
            // usually moves the latency, like a lookahead): a link would change it every chunk
            .filter(|(_, ptr, _)| {
                matches!(ptr, ParamPtr::FloatParam(_))
                    && unsafe { ptr.step_count() }.is_none()
                    && !unsafe { ptr.flags() }.contains(nih_plug::params::ParamFlags::NON_AUTOMATABLE)
            })
            .map(|(id, ptr, _)| Slot { id, ptr, offset: AtomicF32::new(0.0), glide: AtomicF32::new(f32::NAN), target: AtomicF32::new(f32::NAN), glide_rate: AtomicF32::new(0.0) })
            .collect();
        let mut by_addr: Vec<(usize, usize)> = slots.iter().enumerate().filter_map(|(i, s)| addr(s.ptr).map(|a| (a, i))).collect();
        by_addr.sort_unstable();
        Arc::new(Mods {
            _params: params,
            slots,
            by_addr: by_addr.into_boxed_slice(),
            active: AtomicBool::new(false),
            gliding: AtomicBool::new(false),
            snap_next: AtomicBool::new(true),
            glide_sr: AtomicF32::new(48_000.0),
            offline: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            ui: Mutex::new(Ui {
                routes: Vec::new(),
                next_id: 1,
                seed: InstanceId::random().0 as u64,
                taps: None,
                requested: InstanceId::NONE,
                id: InstanceId::NONE,
                saved_self: InstanceId::NONE,
                rate: 48_000.0,
                targets: Vec::new(),
                seen_registry: None,
            }),
            handoff: Mutex::new(Handoff::default()),
            audio: Mutex::new(Audio { pub_in: None, pub_out: None, plan: Plan::empty(48_000.0), seen: 0, fast: false, speed_since: None, speed_frames: 0, no_wait_for: 0 }),
        })
    }

    /// From `initialize`. Publishes this instance's `TAP_IN` and `TAP_OUT` (so every plugin can be
    /// picked as a source) under `id`, once: later calls only pass on a new sample rate, unless `id`
    /// changed (a project was loaded into the instance), in which case the taps move to the new id.
    /// Without taps (`Taps::global()` is `None`) links report `Waiting` and humanize still works.
    ///
    /// A duplicated instance gets a new id (see [`Mods::id`]); its routes to itself follow.
    pub fn prepare(&self, sample_rate: f32, id: InstanceId, product_name: &str) {
        self.prepare_with(Taps::global(), sample_rate, id, product_name);
    }

    /// As [`Mods::prepare`] on a given segment (`Taps::private` in tests and offline tools). The
    /// first segment an instance is given is the one it keeps.
    pub fn prepare_with(&self, taps: Option<&Taps>, sample_rate: f32, id: InstanceId, product_name: &str) {
        let mut ui = lock(&self.ui);
        ui.rate = if sample_rate.is_finite() { sample_rate.max(1.0) } else { 48_000.0 };
        self.glide_sr.store(ui.rate);
        self.snap_next.store(true, Ordering::Release);
        if ui.taps.is_none() {
            ui.taps = taps.cloned();
        }
        let rate = ui.rate;
        if let Some(taps) = ui.taps.clone() {
            let mut audio = lock(&self.audio);
            if audio.pub_in.is_none() || audio.pub_out.is_none() || id != ui.requested {
                // release the old slots first: they must not count as another instance below
                audio.pub_in = None;
                audio.pub_out = None;
                let name = unique_name(&taps, product_name);
                let kind = product_kind(product_name);
                let (name_in, name_out) = (format!("{name} · in"), format!("{name} · out"));
                let mut want = id;
                for _ in 0..3 {
                    let Ok(p_in) = taps.claim(&Describe { id: want, tap: TAP_IN, kind, name: &name_in, sample_rate: rate }) else { break };
                    let Ok(p_out) = taps.claim(&Describe { id: p_in.id(), tap: TAP_OUT, kind, name: &name_out, sample_rate: rate }) else { break };
                    if p_out.id() == p_in.id() {
                        audio.pub_in = Some(p_in);
                        audio.pub_out = Some(p_out);
                        break;
                    }
                    // somebody else publishes this id's other tap: both taps under a new id
                    want = InstanceId::random();
                }
                ui.requested = id;
                ui.id = audio.pub_in.as_ref().map_or(id, |p| p.id());
            } else {
                for p in [&audio.pub_in, &audio.pub_out].into_iter().flatten() {
                    p.set_sample_rate(rate);
                }
            }
        } else {
            ui.requested = id;
            ui.id = id;
        }
        // routes to "this instance" stay routes to this instance when the id had to change
        let (own, was) = (ui.id, [ui.requested, ui.saved_self]);
        if !own.is_none() {
            for e in ui.routes.iter_mut() {
                if let RouteKind::Link(l) = &mut e.route.kind {
                    if l.source != own && !l.source.is_none() && was.contains(&l.source) {
                        l.source = own;
                    }
                }
            }
            ui.saved_self = InstanceId::NONE;
        }
        self.publish(&mut ui);
    }

    /// The id this instance's taps are published under (`InstanceId::NONE` before `prepare`). Differs
    /// from the id given to `prepare` when another running instance already had it.
    pub fn id(&self) -> InstanceId {
        lock(&self.ui).id
    }

    /// True when this parameter can take routes (a continuous float parameter of this plugin).
    pub fn can_modulate(&self, param_id: &str) -> bool {
        self.slot_of(param_id).is_some()
    }

    /// Every live tap, by name, for a source picker.
    pub fn sources(&self) -> Vec<SourceInfo> {
        let ui = lock(&self.ui);
        let Some(taps) = &ui.taps else { return Vec::new() };
        let mut list: Vec<SourceInfo> =
            taps.sources().into_iter().map(|s| SourceInfo { id: s.id, tap: s.tap, name: s.name, is_self: s.id == ui.id }).collect();
        // by name, an instance's taps together and "FET-76" before "FET-76 2"
        let key = |s: &SourceInfo| s.name.to_lowercase().replace(" · ", "\u{1}");
        list.sort_by(|a, b| key(a).cmp(&key(b)).then(a.id.0.cmp(&b.id.0)).then(a.tap.cmp(&b.tap)));
        list
    }

    pub fn routes(&self) -> Vec<Route> {
        lock(&self.ui).routes.iter().map(|e| e.route.clone()).collect()
    }

    pub fn routes_for(&self, param_id: &str) -> Vec<Route> {
        lock(&self.ui).routes.iter().filter(|e| e.route.param == param_id).map(|e| e.route.clone()).collect()
    }

    /// A new link at depth +0.25 with the default follower. `None` when the parameter cannot be
    /// modulated (stepped, not a float, unknown), the source is `InstanceId::NONE`, or the instance
    /// already holds [`MAX_ROUTES`].
    pub fn add_link(&self, param_id: &str, source: InstanceId, tap: u32, name: &str) -> Option<RouteId> {
        self.slot_of(param_id)?;
        if source.is_none() {
            return None;
        }
        let mut ui = lock(&self.ui);
        if ui.routes.len() >= MAX_ROUTES {
            return None;
        }
        let id = ui.new_id();
        let mut route = Route {
            id,
            param: param_id.to_string(),
            enabled: true,
            depth: DEFAULT_LINK_DEPTH,
            kind: RouteKind::Link(LinkRoute { source, tap, source_name: name.to_string(), ..LinkRoute::default() }),
        };
        sanitize(&mut route);
        ui.routes.push(Entry { shared: new_shared(&route), route });
        self.publish(&mut ui);
        Some(id)
    }

    /// One humanize route per parameter: `Some(amount)` (0..1) makes it or changes its amount,
    /// `None` removes it. Returns the route's id, `None` when there is none afterwards.
    pub fn set_humanize(&self, param_id: &str, amount: Option<f32>) -> Option<RouteId> {
        let mut ui = lock(&self.ui);
        let is_humanize = |e: &Entry| e.route.param == param_id && matches!(e.route.kind, RouteKind::Humanize(_));
        let id = match amount {
            None => {
                ui.routes.retain(|e| !is_humanize(e));
                None
            }
            Some(amount) => {
                if let Some(e) = ui.routes.iter_mut().find(|e| is_humanize(e)) {
                    e.route.depth = amount;
                    sanitize(&mut e.route);
                    Some(e.route.id)
                } else {
                    self.slot_of(param_id)?;
                    if ui.routes.len() >= MAX_ROUTES {
                        return None;
                    }
                    let id = ui.new_id();
                    let mut route =
                        Route { id, param: param_id.to_string(), enabled: true, depth: amount, kind: RouteKind::Humanize(HumanizeRoute::default()) };
                    sanitize(&mut route);
                    ui.routes.push(Entry { shared: new_shared(&route), route });
                    Some(id)
                }
            }
        };
        self.publish(&mut ui);
        id
    }

    /// Changes a route. Its id and its kind (link or humanize) stay; a parameter that cannot be
    /// modulated is not taken; numbers are brought into range.
    pub fn update(&self, id: RouteId, change: impl FnOnce(&mut Route)) {
        let mut ui = lock(&self.ui);
        let Some(i) = ui.routes.iter().position(|e| e.route.id == id) else { return };
        let before = ui.routes[i].route.clone();
        let mut route = before.clone();
        change(&mut route);
        route.id = id;
        if std::mem::discriminant(&route.kind) != std::mem::discriminant(&before.kind) {
            route.kind = before.kind.clone();
        }
        let second_humanize = matches!(route.kind, RouteKind::Humanize(_))
            && ui.routes.iter().any(|e| e.route.id != id && e.route.param == route.param && matches!(e.route.kind, RouteKind::Humanize(_)));
        if route.param != before.param && (self.slot_of(&route.param).is_none() || second_humanize) {
            route.param = before.param.clone();
        }
        sanitize(&mut route);
        if route != before {
            ui.routes[i].route = route;
            self.publish(&mut ui);
        }
    }

    pub fn remove(&self, id: RouteId) {
        let mut ui = lock(&self.ui);
        let before = ui.routes.len();
        ui.routes.retain(|e| e.route.id != id);
        if ui.routes.len() != before {
            self.publish(&mut ui);
        }
    }

    /// Removes the parameter's link routes; a humanize route stays.
    pub fn clear_links(&self, param_id: &str) {
        let mut ui = lock(&self.ui);
        let before = ui.routes.len();
        ui.routes.retain(|e| !(e.route.param == param_id && matches!(e.route.kind, RouteKind::Link(_))));
        if ui.routes.len() != before {
            self.publish(&mut ui);
        }
    }

    /// The parameter's current summed offset, normalised (what `.eff()` adds before clamping).
    pub fn offset_of(&self, ptr: ParamPtr) -> f32 {
        self.raw_offset(ptr)
    }

    /// The most negative and the most positive offset the parameter's enabled routes can produce,
    /// normalised, each within -1..1. (0, 0) without routes.
    pub fn span_of(&self, param_id: &str) -> (f32, f32) {
        let ui = lock(&self.ui);
        let (mut lo, mut hi) = (0.0f32, 0.0f32);
        for e in ui.routes.iter().filter(|e| e.route.enabled && e.route.param == param_id) {
            match e.route.kind {
                RouteKind::Link(_) => {
                    lo += e.route.depth.min(0.0);
                    hi += e.route.depth.max(0.0);
                }
                RouteKind::Humanize(_) => {
                    lo -= e.route.depth.abs();
                    hi += e.route.depth.abs();
                }
            }
        }
        (lo.max(-1.0), hi.min(1.0))
    }

    /// The route's current value as the audio thread last computed it: 0..1 for a link (after curve
    /// and invert), -1..1 for humanize. 0 for a route that is off or unknown.
    pub fn level(&self, id: RouteId) -> f32 {
        let ui = lock(&self.ui);
        ui.routes.iter().find(|e| e.route.id == id).filter(|e| e.route.enabled).map_or(0.0, |e| e.shared.level.load())
    }

    /// How the route is doing, as the audio thread last saw it (`Off` for an unknown id).
    pub fn status(&self, id: RouteId) -> RouteStatus {
        let ui = lock(&self.ui);
        let Some(e) = ui.routes.iter().find(|e| e.route.id == id) else { return RouteStatus::Off };
        if !e.route.enabled {
            return RouteStatus::Off;
        }
        let RouteKind::Link(l) = &e.route.kind else { return RouteStatus::Live };
        // not found is known here even while the host is not processing
        let found = ui.targets.iter().any(|t| t.0 == l.source && t.1 == l.tap && t.2.current().is_some());
        if !found {
            return RouteStatus::Waiting;
        }
        match e.shared.status.load(Ordering::Relaxed) {
            ST_LIVE => RouteStatus::Live,
            ST_STALE => RouteStatus::Stale,
            ST_RATE => RouteStatus::RateMismatch,
            _ => RouteStatus::Waiting,
        }
    }

    /// Looks every route's source up again: it may have loaded after this plugin, or come back in
    /// another slot. Also takes over a source's new name. Cheap; call it a few times a second from
    /// the editor or a timer.
    pub fn refresh(&self) {
        let mut ui = lock(&self.ui);
        let Some(taps) = ui.taps.clone() else { return };
        for (_, _, target) in ui.targets.iter() {
            target.refresh(&taps);
        }
        let seq = taps.registry_seq();
        if ui.seen_registry != Some(seq) {
            ui.seen_registry = Some(seq);
            let live = taps.sources();
            for e in ui.routes.iter_mut() {
                let RouteKind::Link(l) = &mut e.route.kind else { continue };
                if let Some(s) = live.iter().find(|s| s.id == l.source && s.tap == l.tap) {
                    if l.source_name != s.name {
                        l.source_name = s.name.clone();
                    }
                }
            }
        }
    }

    /// Fixes the random sequences of the humanize routes (saved with the routes). Each route draws
    /// its own sequence from this seed and its id.
    pub fn set_seed(&self, seed: u64) {
        let mut ui = lock(&self.ui);
        ui.seed = seed;
        self.publish(&mut ui);
    }

    /// The persisted field: every route, the humanize seed, and this instance's id (so routes to
    /// itself can be told apart). Source ids are 32 hex characters, tap codes 8.
    pub fn persist(&self) -> String {
        let ui = lock(&self.ui);
        let routes: Vec<Value> = ui.routes.iter().map(|e| route_to_json(&e.route)).collect();
        let own = if ui.id.is_none() { ui.saved_self } else { ui.id };
        json!({ "v": 1, "self": own.to_string(), "seed": format!("{:016x}", ui.seed), "routes": routes }).to_string()
    }

    /// Loads the persisted field, replacing every route. `None`, or anything that is not a saved
    /// field, leaves the instance without routes. Unknown fields are ignored, routes for parameters
    /// this plugin does not have (or cannot modulate) are dropped, numbers are brought into range.
    /// Call `prepare` afterwards when the instance id came from the same state (nih-plug runs
    /// `initialize` after a state load, so the macro's plugins do).
    pub fn restore(&self, field: Option<&String>) {
        let mut ui = lock(&self.ui);
        ui.routes.clear();
        ui.next_id = 1;
        ui.saved_self = InstanceId::NONE;
        let parsed = field.filter(|f| f.len() <= MAX_FIELD_BYTES).and_then(|f| serde_json::from_str::<Value>(f).ok());
        if let Some(v) = parsed.as_ref().filter(|v| v.is_object()) {
            if let Some(seed) = v.get("seed").and_then(Value::as_str).and_then(|s| u64::from_str_radix(s, 16).ok()) {
                ui.seed = seed;
            }
            if let Some(own) = v.get("self").and_then(Value::as_str).and_then(|s| s.parse::<InstanceId>().ok()) {
                ui.saved_self = own;
            }
            for item in v.get("routes").and_then(Value::as_array).map(|a| a.as_slice()).unwrap_or(&[]) {
                if ui.routes.len() >= MAX_ROUTES {
                    break;
                }
                let Some(mut route) = route_from_json(item) else { continue };
                if self.slot_of(&route.param).is_none() {
                    continue;
                }
                let is_humanize = matches!(route.kind, RouteKind::Humanize(_));
                if is_humanize && ui.routes.iter().any(|e| e.route.param == route.param && matches!(e.route.kind, RouteKind::Humanize(_))) {
                    continue;
                }
                if route.id.0 == 0 || ui.routes.iter().any(|e| e.route.id == route.id) {
                    route.id = ui.new_id();
                }
                sanitize(&mut route);
                ui.routes.push(Entry { shared: new_shared(&route), route });
            }
            ui.next_id = ui.routes.iter().map(|e| e.route.id.0).max().unwrap_or(0).wrapping_add(1).max(1);
        }
        self.publish(&mut ui);
    }

    // ----- the audio thread -----

    /// True while there is modulation to run: call [`Mods::advance`] only then. One atomic load.
    #[inline]
    pub fn active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    /// Publishes the block as received on this instance's `TAP_IN` (the mid signal). `time` is the
    /// host position of the first frame while playing, `ij_tap::NO_TIME` otherwise.
    #[inline]
    pub fn publish_in(&self, l: &[f32], r: &[f32], time: i64) {
        if let Some(mut audio) = try_lock(&self.audio) {
            if let Some(p) = audio.pub_in.as_mut() {
                p.write_stereo(l, r, time);
            }
        }
    }

    /// Publishes the block as returned on this instance's `TAP_OUT`. A plugin with latency passes
    /// the position its samples belong to: block position minus its reported latency.
    #[inline]
    pub fn publish_out(&self, l: &[f32], r: &[f32], time: i64) {
        if let Some(mut audio) = try_lock(&self.audio) {
            if let Some(p) = audio.pub_out.as_mut() {
                p.write_stereo(l, r, time);
            }
        }
    }

    /// Tell the engine the host renders offline (`ProcessMode::Offline` in `initialize`). A host that
    /// does not say is recognised by how fast it gets through audio.
    pub fn set_offline(&self, offline: bool) {
        self.offline.store(offline, Ordering::Relaxed);
    }

    /// Runs the routes over `frames` samples starting at host position `time` (`ij_tap::NO_TIME`
    /// when stopped) and stores every parameter's summed offset: each distinct source is read once,
    /// then the detector filters, followers and humanize generators run. Call it once per chunk (at
    /// most 64 samples for smooth movement) before reading the parameters.
    pub fn advance(&self, frames: usize, time: i64) {
        let Some(mut audio) = try_lock(&self.audio) else { return };
        let audio = &mut *audio;
        self.take_plan(audio);
        if audio.plan.sums.is_empty() {
            return;
        }
        // how fast is the host going? (a clock read, no system call)
        let now = std::time::Instant::now();
        match audio.speed_since {
            None => {
                audio.speed_since = Some(now);
                audio.speed_frames = 0;
            }
            Some(since) => {
                audio.speed_frames += frames as u64;
                let rate = audio.plan.rate.max(1.0);
                if audio.speed_frames as f32 >= rate * 0.1 {
                    let seconds = audio.speed_frames as f64 / rate as f64;
                    audio.fast = seconds > FAST_FACTOR * now.duration_since(since).as_secs_f64();
                    audio.speed_since = Some(now);
                    audio.speed_frames = 0;
                }
            }
        }
        let offline = audio.fast || self.offline.load(Ordering::Relaxed);
        // one budget for the whole block, however many chunks and sources it has
        let deadline = (offline && audio.no_wait_for == 0).then(|| now + OFFLINE_WAIT);
        let plan = &mut *audio.plan;
        let mut done = 0;
        while done < frames {
            let n = (frames - done).min(CHUNK);
            // In an offline render the source's track may simply not have been rendered this far
            // yet: wait for it, briefly, and not again for a while if it does not come.
            let wait = if audio.no_wait_for == 0 { deadline } else { None };
            if plan.step(n, if time == NO_TIME { NO_TIME } else { time.wrapping_add(done as i64) }, wait) {
                audio.no_wait_for = 200;
            } else {
                audio.no_wait_for = audio.no_wait_for.saturating_sub(1);
            }
            done += n;
        }
        for &(slot, sum) in plan.sums.iter() {
            self.slots[slot].offset.store(if sum.is_finite() { sum.clamp(-1.0, 1.0) } else { 0.0 });
        }
    }

    /// While the returned value is alive, `.eff()` on this thread adds this instance's offset for
    /// each parameter (audio thread: around `to_dsp`, next to the link's scope). No allocation.
    #[inline]
    pub fn scope(&self) -> ModScope<'_> {
        let this: *const Mods = if self.active() || self.gliding() { self } else { std::ptr::null() };
        let prev = SCOPE.with(|s| s.replace(this));
        ModScope { prev, _mods: PhantomData }
    }

    // ----- internals -----

    fn slot_of(&self, param_id: &str) -> Option<usize> {
        self.slots.iter().position(|s| s.id == param_id)
    }

    // ----- dial smoothing (audio thread) -----

    /// A dial glide is in progress: process in chunks of `GLIDE_CHUNK` and call `glide_advance`.
    #[inline]
    pub fn gliding(&self) -> bool {
        self.gliding.load(Ordering::Acquire)
    }

    /// The next `glide_begin` takes every host value as it is, without gliding. Call it from
    /// `initialize` and `reset`: settings that arrive before audio (a project loading, a render
    /// starting) must be in effect from the first sample.
    pub fn snap(&self) {
        self.snap_next.store(true, Ordering::Release);
    }

    /// Audio thread, once per chunk, inside the instance's link scope (so hub values count): looks
    /// at every continuous automatable dial and starts a glide where the host value moved. A glide
    /// is linear in normalised units and takes `GLIDE_SECONDS` whatever the distance. The chunk then
    /// renders with the glided values; `glide_advance` moves them on. Returns `gliding()`.
    /// Settled dials are not touched: `.eff()` reads them exactly as before, so static settings
    /// render bit for bit as without smoothing. Link and humanize offsets stay on top, unsmoothed.
    pub fn glide_begin(&self) -> bool {
        let snap = self.snap_next.swap(false, Ordering::AcqRel);
        let span = (GLIDE_SECONDS * self.glide_sr.load()).max(1.0);
        let mut any = false;
        for s in self.slots.iter() {
            let t = crate::link::base_normalized(s.ptr);
            let last = s.target.load();
            if snap || last.is_nan() || !t.is_finite() {
                s.target.store(t);
                s.glide.store(f32::NAN);
                continue;
            }
            let mut cur = s.glide.load();
            if t != last {
                if cur.is_nan() {
                    cur = last;
                    s.glide.store(cur);
                }
                s.glide_rate.store(((t - cur).abs() / span).max(1e-9));
                s.target.store(t);
            }
            any |= !cur.is_nan();
        }
        self.gliding.store(any, Ordering::Release);
        any
    }

    /// Audio thread, after rendering a chunk of `frames`: every glide moves on; one that reaches
    /// its target settles (and `.eff()` goes back to the exact value).
    pub fn glide_advance(&self, frames: usize) {
        let mut any = false;
        for s in self.slots.iter() {
            let cur = s.glide.load();
            if cur.is_nan() {
                continue;
            }
            let t = s.target.load();
            let d = s.glide_rate.load() * frames as f32;
            let next = if (t - cur).abs() <= d { f32::NAN } else if t > cur { cur + d } else { cur - d };
            s.glide.store(next);
            any |= !next.is_nan();
        }
        self.gliding.store(any, Ordering::Release);
    }

    #[inline]
    fn raw_glide(&self, ptr: ParamPtr) -> Option<f32> {
        if !self.gliding() {
            return None;
        }
        let a = addr(ptr)?;
        let k = self.by_addr.binary_search_by_key(&a, |e| e.0).ok()?;
        let g = self.slots[self.by_addr[k].1].glide.load();
        (!g.is_nan()).then_some(g)
    }

    #[inline]
    fn raw_offset(&self, ptr: ParamPtr) -> f32 {
        if !matches!(ptr, ParamPtr::FloatParam(_)) || !self.active() {
            return 0.0;
        }
        let Some(a) = addr(ptr) else { return 0.0 };
        match self.by_addr.binary_search_by_key(&a, |e| e.0) {
            Ok(k) => self.slots[self.by_addr[k].1].offset.load(),
            Err(_) => 0.0,
        }
    }

    /// Audio thread: takes the plan the editor side left, if any.
    #[inline]
    fn take_plan(&self, audio: &mut Audio) {
        if self.generation.load(Ordering::Acquire) == audio.seen {
            return;
        }
        // the editor side holds this only to store a pointer; if it does right now, next chunk
        let Some(mut handoff) = try_lock(&self.handoff) else { return };
        audio.seen = self.generation.load(Ordering::Acquire);
        let Some(mut next) = handoff.next.take() else { return };
        next.adopt(&mut audio.plan);
        std::mem::swap(&mut audio.plan, &mut next);
        // `publish` empties the trash every time it leaves a plan, so nothing is freed here
        debug_assert!(handoff.trash.is_none());
        handoff.trash = Some(next);
        for slot in self.slots.iter() {
            slot.offset.store(0.0);
        }
        if audio.plan.sums.is_empty() {
            self.active.store(false, Ordering::Release);
        }
    }

    /// Editor side: compiles the routes and leaves the plan for the audio thread.
    fn publish(&self, ui: &mut Ui) {
        ui.sync_targets();
        let plan = self.build(ui);
        let has_work = !plan.sums.is_empty();
        let old = {
            let mut handoff = lock(&self.handoff);
            let old = (handoff.next.replace(plan), handoff.trash.take());
            self.generation.fetch_add(1, Ordering::AcqRel);
            if has_work {
                self.active.store(true, Ordering::Release);
            }
            old
        };
        drop(old); // freed here, not under the lock and not on the audio thread
    }

    fn build(&self, ui: &Ui) -> Box<Plan> {
        let rate = ui.rate;
        let mut plan = Plan::empty(rate);
        for e in ui.routes.iter().filter(|e| e.route.enabled) {
            let route = &e.route;
            let Some(slot) = self.slot_of(&route.param) else { continue };
            let acc = match plan.sums.iter().position(|s| s.0 == slot) {
                Some(acc) => acc,
                None => {
                    plan.sums.push((slot, 0.0));
                    plan.sums.len() - 1
                }
            };
            match &route.kind {
                RouteKind::Link(l) => {
                    let Some(target) = ui.targets.iter().find(|t| t.0 == l.source && t.1 == l.tap).map(|t| t.2.clone()) else { continue };
                    let src = match plan.sources.iter().position(|s| s.id == l.source && s.tap == l.tap) {
                        Some(src) => src,
                        None => {
                            plan.sources.push(Src {
                                id: l.source,
                                tap: l.tap,
                                target,
                                reader: ui.taps.as_ref().map(|taps| Reader::new(taps, rate)),
                                buf: vec![0.0; CHUNK],
                                read: Read::Gone,
                            });
                            plan.sources.len() - 1
                        }
                    };
                    let mut env = Envelope::new(rate);
                    env.set_times(l.attack_ms, l.release_ms);
                    let band = (l.hp_hz > 0.0 || l.lp_hz > 0.0)
                        .then(|| Band::new(rate, (l.hp_hz > 0.0).then_some(l.hp_hz), (l.lp_hz > 0.0).then_some(l.lp_hz)));
                    plan.links.push(LinkRt {
                        id: route.id,
                        src,
                        acc,
                        depth: route.depth,
                        gain: 10f32.powf(l.sensitivity_db / 20.0),
                        floor_db: l.floor_db,
                        inv_span: 1.0 / (l.ceiling_db - l.floor_db).max(1.0),
                        exponent: 4f32.powf(l.curve),
                        invert: l.invert,
                        attack_ms: l.attack_ms,
                        release_ms: l.release_ms,
                        hp_hz: l.hp_hz,
                        lp_hz: l.lp_hz,
                        band,
                        env,
                        presence: 0.0,
                        shared: e.shared.clone(),
                    });
                }
                RouteKind::Humanize(h) => {
                    let period = (rate as f64 / h.rate_hz as f64).max(1.0);
                    plan.hums.push(HumRt {
                        id: route.id,
                        acc,
                        amount: route.depth.abs(),
                        period,
                        tau: h.smooth as f64 * period,
                        rng: route_seed(ui.seed, route.id),
                        target: 0.0,
                        y: 0.0,
                        left: 0.0,
                        shared: e.shared.clone(),
                    });
                }
            }
        }
        if plan.links.iter().any(|l| l.band.is_some()) {
            plan.scratch = vec![0.0; CHUNK];
        }
        plan
    }
}

impl Ui {
    /// An id no route has, counting up from the last one given out (never 0).
    fn new_id(&mut self) -> RouteId {
        let mut id = self.next_id.max(1);
        while self.routes.iter().any(|e| e.route.id.0 == id) {
            id = id.wrapping_add(1).max(1);
        }
        self.next_id = id.wrapping_add(1).max(1);
        RouteId(id)
    }

    /// One `Target` per distinct source the link routes name, looked up now.
    fn sync_targets(&mut self) {
        let mut wanted: Vec<(InstanceId, u32)> = Vec::new();
        for e in self.routes.iter() {
            if let RouteKind::Link(l) = &e.route.kind {
                if !wanted.contains(&(l.source, l.tap)) {
                    wanted.push((l.source, l.tap));
                }
            }
        }
        self.targets.retain(|t| wanted.contains(&(t.0, t.1)));
        for (id, tap) in wanted {
            if !self.targets.iter().any(|t| t.0 == id && t.1 == tap) {
                let target = Arc::new(Target::new());
                target.set(id, tap);
                self.targets.push((id, tap, target));
            }
        }
        if let Some(taps) = &self.taps {
            for (_, _, target) in self.targets.iter() {
                target.refresh(taps);
            }
        }
    }
}

fn new_shared(route: &Route) -> Arc<Shared> {
    let status = if matches!(route.kind, RouteKind::Link(_)) { ST_WAITING } else { ST_LIVE };
    Arc::new(Shared { level: AtomicF32::new(0.0), status: AtomicU8::new(status) })
}

/// The name this instance's taps go by: the product name, with a number when another running
/// instance already uses it ("FET-76", "FET-76 2", ...).
fn unique_name(taps: &Taps, product_name: &str) -> String {
    let product: String = product_name.trim().chars().take(40).collect();
    let product = if product.is_empty() { "Plugin".to_string() } else { product };
    // the caller holds no taps at this point, so every name in the list is another instance's
    let others: Vec<String> = taps.sources().into_iter().map(|s| s.name).collect();
    let taken = |base: &str| others.iter().any(|n| n.strip_prefix(base).is_some_and(|rest| rest == " · in" || rest == " · out"));
    if !taken(&product) {
        return product;
    }
    (2..1000).map(|n| format!("{product} {n}")).find(|name| !taken(name)).unwrap_or(product)
}

/// A four-character product code from the name ("FET-76" -> "FET7").
fn product_kind(product_name: &str) -> u32 {
    let mut code = *b"    ";
    let letters = product_name.bytes().filter(u8::is_ascii_alphanumeric).map(|b| b.to_ascii_uppercase());
    for (c, b) in code.iter_mut().zip(letters) {
        *c = b;
    }
    if code == *b"    " {
        code = *b"TOPO";
    }
    ij_tap::kind(&code)
}

// ---------- ranges and JSON ----------

fn within(x: f32, default: f32, lo: f32, hi: f32) -> f32 {
    if x.is_finite() {
        x.clamp(lo, hi)
    } else {
        default
    }
}

fn detector_hz(x: f32) -> f32 {
    if x.is_finite() && x > 0.0 {
        x.clamp(10.0, 20_000.0)
    } else {
        0.0
    }
}

fn clip(text: &mut String, chars: usize) {
    if text.chars().count() > chars {
        *text = text.chars().take(chars).collect();
    }
}

/// Brings every number of a route into the range the engine works with.
fn sanitize(route: &mut Route) {
    clip(&mut route.param, 128);
    match &mut route.kind {
        RouteKind::Link(l) => {
            route.depth = within(route.depth, DEFAULT_LINK_DEPTH, -1.0, 1.0);
            l.sensitivity_db = within(l.sensitivity_db, 0.0, -48.0, 48.0);
            l.floor_db = within(l.floor_db, -48.0, -120.0, 12.0);
            l.ceiling_db = within(l.ceiling_db, -6.0, -119.0, 24.0).max(l.floor_db + 1.0);
            l.attack_ms = within(l.attack_ms, 5.0, 0.0, 2_000.0);
            l.release_ms = within(l.release_ms, 120.0, 0.0, 10_000.0);
            l.curve = within(l.curve, 0.0, -1.0, 1.0);
            l.hp_hz = detector_hz(l.hp_hz);
            l.lp_hz = detector_hz(l.lp_hz);
            clip(&mut l.source_name, 64);
        }
        RouteKind::Humanize(h) => {
            route.depth = within(route.depth.abs(), 0.0, 0.0, 1.0);
            h.rate_hz = within(h.rate_hz, 2.0, 0.01, 40.0);
            h.smooth = within(h.smooth, 0.7, 0.0, 1.0);
        }
    }
}

fn route_to_json(route: &Route) -> Value {
    let mut o = json!({ "id": route.id.0, "param": route.param, "on": route.enabled, "depth": route.depth });
    match &route.kind {
        RouteKind::Link(l) => {
            o["kind"] = json!("link");
            o["source"] = json!(l.source.to_string());
            o["tap"] = json!(format!("{:08x}", l.tap));
            o["name"] = json!(l.source_name);
            o["sens"] = json!(l.sensitivity_db);
            o["floor"] = json!(l.floor_db);
            o["ceil"] = json!(l.ceiling_db);
            o["attack"] = json!(l.attack_ms);
            o["release"] = json!(l.release_ms);
            o["curve"] = json!(l.curve);
            o["invert"] = json!(l.invert);
            o["hp"] = json!(l.hp_hz);
            o["lp"] = json!(l.lp_hz);
        }
        RouteKind::Humanize(h) => {
            o["kind"] = json!("humanize");
            o["rate"] = json!(h.rate_hz);
            o["smooth"] = json!(h.smooth);
        }
    }
    o
}

/// `None` for anything that is not a route. Numbers that are missing or not finite get their
/// defaults; ranges are applied by `sanitize`.
fn route_from_json(v: &Value) -> Option<Route> {
    let o = v.as_object()?;
    let number = |key: &str, default: f32| o.get(key).and_then(Value::as_f64).map(|x| x as f32).filter(|x| x.is_finite()).unwrap_or(default);
    let flag = |key: &str, default: bool| o.get(key).and_then(Value::as_bool).unwrap_or(default);
    let param = o.get("param")?.as_str()?;
    if param.is_empty() || param.len() > 128 {
        return None;
    }
    let (kind, depth) = match o.get("kind")?.as_str()? {
        "link" => {
            let source = o.get("source")?.as_str()?.parse::<InstanceId>().ok().filter(|id| !id.is_none())?;
            let tap = o.get("tap")?.as_str().filter(|t| t.len() == 8).and_then(|t| u32::from_str_radix(t, 16).ok())?;
            let d = LinkRoute::default();
            let link = LinkRoute {
                source,
                tap,
                source_name: o.get("name").and_then(Value::as_str).unwrap_or("").chars().take(64).collect(),
                sensitivity_db: number("sens", d.sensitivity_db),
                floor_db: number("floor", d.floor_db),
                ceiling_db: number("ceil", d.ceiling_db),
                attack_ms: number("attack", d.attack_ms),
                release_ms: number("release", d.release_ms),
                curve: number("curve", d.curve),
                invert: flag("invert", d.invert),
                hp_hz: number("hp", d.hp_hz),
                lp_hz: number("lp", d.lp_hz),
            };
            (RouteKind::Link(link), number("depth", DEFAULT_LINK_DEPTH))
        }
        "humanize" => {
            let d = HumanizeRoute::default();
            (RouteKind::Humanize(HumanizeRoute { rate_hz: number("rate", d.rate_hz), smooth: number("smooth", d.smooth) }), number("depth", 0.0))
        }
        _ => return None,
    };
    let id = o.get("id").and_then(Value::as_u64).filter(|id| *id <= u32::MAX as u64).unwrap_or(0) as u32;
    Some(Route { id: RouteId(id), param: param.to_string(), enabled: flag("on", true), depth, kind })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::{Eff, PluginLink};
    use ij_tap::Config;
    use nih_plug::prelude::*;

    #[derive(Enum, PartialEq, Clone, Copy, Debug)]
    enum Mode {
        A,
        B,
    }

    #[derive(Params)]
    struct P {
        #[id = "gain"]
        gain: FloatParam,
        #[id = "mix"]
        mix: FloatParam,
        #[id = "steps"]
        steps: IntParam,
        #[id = "mode"]
        mode: EnumParam<Mode>,
        #[id = "on"]
        on: BoolParam,
    }

    fn params() -> Arc<P> {
        Arc::new(P {
            gain: FloatParam::new("Gain", 0.0, FloatRange::Linear { min: -12.0, max: 12.0 }),
            mix: FloatParam::new("Mix", 100.0, FloatRange::Linear { min: 0.0, max: 100.0 }),
            steps: IntParam::new("Steps", 2, IntRange::Linear { min: 0, max: 8 }),
            mode: EnumParam::new("Mode", Mode::A),
            on: BoolParam::new("On", true),
        })
    }

    const RATE: f32 = 48_000.0;
    const BLOCK: usize = 64;

    fn taps() -> Taps {
        Taps::private(Config { slots: 16, ring_frames: 1 << 13 }).unwrap()
    }

    fn source(taps: &Taps, name: &str, rate: f32) -> Publisher {
        taps.claim(&Describe { id: InstanceId::random(), tap: TAP_OUT, kind: ij_tap::kind(b"TEST"), name, sample_rate: rate }).unwrap()
    }

    /// A plugin instance under test, a second "plugin" that only publishes, and a clock.
    struct Rig {
        taps: Taps,
        params: Arc<P>,
        mods: Arc<Mods>,
        src: Publisher,
        time: i64,
    }

    impl Rig {
        fn new() -> Rig {
            let taps = taps();
            let params = params();
            let mods = Mods::new(params.clone());
            mods.prepare_with(Some(&taps), RATE, InstanceId::random(), "Test");
            let src = source(&taps, "Source · out", RATE);
            Rig { taps, params, mods, src, time: 0 }
        }
        fn link(&self, param: &str) -> RouteId {
            self.mods.add_link(param, self.src.id(), TAP_OUT, "Source · out").expect("a link")
        }
        /// The source plays a constant `level` for `seconds`; the instance follows in 64-frame chunks.
        fn run(&mut self, level: f32, seconds: f32) {
            let block = [level; BLOCK];
            for _ in 0..(seconds * RATE) as usize / BLOCK {
                self.src.write(&block, self.time);
                self.mods.advance(BLOCK, self.time);
                self.time += BLOCK as i64;
            }
        }
        fn gain(&self) -> f32 {
            let _scope = self.mods.scope();
            self.params.gain.eff()
        }
        fn offset(&self) -> f32 {
            self.mods.offset_of(self.params.gain.as_ptr())
        }
    }

    /// The mapping the module documents, written out again.
    fn mapped(level: f32, floor: f32, ceiling: f32, curve: f32, invert: bool) -> f32 {
        let db = 20.0 * level.max(1e-9).log10();
        let v = ((db - floor) / (ceiling - floor)).clamp(0.0, 1.0).powf(4f32.powf(curve));
        if invert {
            1.0 - v
        } else {
            v
        }
    }

    fn close(a: f32, b: f32, tolerance: f32) -> bool {
        (a - b).abs() <= tolerance
    }

    #[test]
    fn a_link_follows_the_source_level_through_eff() {
        let mut rig = Rig::new();
        let id = rig.link("gain");
        assert!(rig.mods.active());
        rig.run(0.25, 0.5);
        // 0.25 = -12.04 dBFS, between the default floor (-48) and ceiling (-6)
        let value = mapped(0.25, -48.0, -6.0, 0.0, false);
        assert!(close(value, 0.8562, 1e-3));
        assert!(close(rig.mods.level(id), value, 1e-3), "level {}", rig.mods.level(id));
        assert!(close(rig.offset(), 0.25 * value, 1e-3), "offset {}", rig.offset());
        assert_eq!(rig.mods.status(id), RouteStatus::Live);
        // the knob sits at 0 dB (normalised 0.5) of -12..12: the DSP sees 0.5 + offset
        assert!(close(rig.gain(), -12.0 + 24.0 * (0.5 + 0.25 * value), 0.03), "gain {}", rig.gain());
        // the host-visible value has not moved, and outside the scope neither has `.eff()`
        assert_eq!(rig.params.gain.value(), 0.0);
        assert_eq!(rig.params.gain.eff(), 0.0);
        // a parameter without routes is untouched inside the scope, to the bit
        let _scope = rig.mods.scope();
        assert_eq!(rig.params.mix.eff().to_bits(), rig.params.mix.value().to_bits());
        assert_eq!(rig.params.steps.eff(), 2);
        assert_eq!(rig.params.mode.eff(), Mode::A);
    }

    #[test]
    fn the_source_is_followed_without_a_timeline_too() {
        let mut rig = Rig::new();
        let id = rig.link("gain");
        let block = [0.25f32; BLOCK];
        for _ in 0..300 {
            rig.src.write(&block, NO_TIME);
            rig.mods.advance(BLOCK, NO_TIME);
        }
        assert!(close(rig.mods.level(id), mapped(0.25, -48.0, -6.0, 0.0, false), 1e-3));
        assert_eq!(rig.mods.status(id), RouteStatus::Live);
    }

    #[test]
    fn floor_ceiling_curve_invert_and_sensitivity_shape_the_value() {
        let mut rig = Rig::new();
        let id = rig.link("gain");
        let check = |rig: &mut Rig, level: f32, expected: f32, what: &str| {
            rig.run(level, 1.5);
            let got = rig.mods.level(id);
            assert!(close(got, expected, 2e-3), "{what}: {got} instead of {expected}");
        };
        // below the floor, above the ceiling
        check(&mut rig, 0.001, 0.0, "below the floor");
        check(&mut rig, 0.9, 1.0, "above the ceiling");
        // a narrower window: -30..-10 dB, the source at -20 dB is half way
        rig.mods.update(id, |r| {
            let RouteKind::Link(l) = &mut r.kind else { unreachable!() };
            l.floor_db = -30.0;
            l.ceiling_db = -10.0;
        });
        check(&mut rig, 0.1, 0.5, "half way");
        // curve: +1 is x^4, -1 is x^(1/4)
        for (curve, expected) in [(1.0, 0.0625), (-1.0, 0.5f32.powf(0.25)), (0.5, 0.25)] {
            rig.mods.update(id, |r| {
                let RouteKind::Link(l) = &mut r.kind else { unreachable!() };
                l.curve = curve;
            });
            check(&mut rig, 0.1, expected, "curve");
            assert!(close(expected, mapped(0.1, -30.0, -10.0, curve, false), 1e-4));
        }
        // invert turns the value over, after the curve
        rig.mods.update(id, |r| {
            let RouteKind::Link(l) = &mut r.kind else { unreachable!() };
            l.curve = 0.0;
            l.invert = true;
        });
        check(&mut rig, 0.1, 0.5, "inverted, half way");
        check(&mut rig, 0.9, 0.0, "inverted, loud");
        check(&mut rig, 0.0, 1.0, "inverted, silent");
        // sensitivity is gain before the follower: +10 dB lifts -20 dB to the ceiling
        rig.mods.update(id, |r| {
            let RouteKind::Link(l) = &mut r.kind else { unreachable!() };
            l.invert = false;
            l.sensitivity_db = 10.0;
        });
        check(&mut rig, 0.1, 1.0, "sensitivity");
        // a ceiling under the floor is pushed above it instead of dividing by zero
        rig.mods.update(id, |r| {
            let RouteKind::Link(l) = &mut r.kind else { unreachable!() };
            l.ceiling_db = -90.0;
            l.attack_ms = f32::NAN;
        });
        let RouteKind::Link(l) = rig.mods.routes()[0].kind.clone() else { unreachable!() };
        assert_eq!((l.floor_db, l.ceiling_db, l.attack_ms), (-30.0, -29.0, 5.0));
    }

    #[test]
    fn the_detector_filters_limit_what_the_follower_hears() {
        let mut rig = Rig::new();
        let id = rig.link("gain");
        // a constant (0 Hz) signal does not pass a 200 Hz high-pass
        rig.mods.update(id, |r| {
            let RouteKind::Link(l) = &mut r.kind else { unreachable!() };
            l.hp_hz = 200.0;
        });
        rig.run(0.5, 1.0);
        assert!(rig.mods.level(id) < 0.01, "level {}", rig.mods.level(id));
        // and passes a low-pass
        rig.mods.update(id, |r| {
            let RouteKind::Link(l) = &mut r.kind else { unreachable!() };
            l.hp_hz = 0.0;
            l.lp_hz = 500.0;
        });
        rig.run(0.5, 1.0);
        assert!(close(rig.mods.level(id), mapped(0.5, -48.0, -6.0, 0.0, false), 5e-3), "level {}", rig.mods.level(id));
    }

    #[test]
    fn the_sign_of_the_depth_is_the_direction() {
        let mut rig = Rig::new();
        let id = rig.link("gain");
        rig.run(0.9, 0.5);
        assert!(close(rig.offset(), 0.25, 1e-3));
        assert!(close(rig.gain(), 6.0, 0.03));
        assert_eq!(rig.mods.span_of("gain"), (0.0, 0.25));
        rig.mods.update(id, |r| r.depth = -0.4);
        rig.run(0.9, 0.1);
        assert!(close(rig.offset(), -0.4, 1e-3), "offset {}", rig.offset());
        assert!(close(rig.gain(), -12.0 + 24.0 * 0.1, 0.03), "gain {}", rig.gain());
        assert_eq!(rig.mods.span_of("gain"), (-0.4, 0.0));
        // out of range depths are brought in
        rig.mods.update(id, |r| r.depth = -7.0);
        assert_eq!(rig.mods.routes()[0].depth, -1.0);
    }

    #[test]
    fn a_change_keeps_the_follower_where_it_was() {
        let mut rig = Rig::new();
        let id = rig.link("gain");
        rig.run(0.9, 0.5);
        rig.mods.update(id, |r| r.depth = 0.1);
        // one chunk later the new depth is in effect at the full value: no fade in from zero
        rig.run(0.9, BLOCK as f32 / RATE);
        assert!(close(rig.offset(), 0.1, 1e-3), "offset {}", rig.offset());
    }

    #[test]
    fn routes_on_one_parameter_sum_and_the_result_is_clamped() {
        let mut rig = Rig::new();
        let other = source(&rig.taps, "Other · out", RATE);
        let a = rig.link("gain");
        let b = rig.mods.add_link("gain", other.id(), TAP_OUT, "Other · out").unwrap();
        rig.mods.update(a, |r| r.depth = 0.2);
        rig.mods.update(b, |r| r.depth = 0.1);
        let block = [0.9f32; BLOCK];
        for _ in 0..400 {
            rig.src.write(&block, rig.time);
            other.source(); // (still claimed)
            rig.mods.advance(BLOCK, rig.time);
            rig.time += BLOCK as i64;
        }
        // only the first source is playing: the second is registered but has never written
        assert!(close(rig.offset(), 0.2, 1e-3), "offset {}", rig.offset());
        assert_eq!(rig.mods.status(b), RouteStatus::Stale);
        let mut other = other;
        for _ in 0..400 {
            rig.src.write(&block, rig.time);
            other.write(&block, rig.time);
            rig.mods.advance(BLOCK, rig.time);
            rig.time += BLOCK as i64;
        }
        assert!(close(rig.offset(), 0.3, 1e-3), "offset {}", rig.offset());
        assert!(close(rig.gain(), -12.0 + 24.0 * 0.8, 0.03));
        assert_eq!(rig.mods.span_of("gain"), (0.0, 0.2 + 0.1));
        // more than the knob has left: the DSP value stops at the end of the range
        rig.mods.update(a, |r| r.depth = 0.4);
        rig.mods.update(b, |r| r.depth = 0.4);
        rig.run(0.9, 0.01);
        for _ in 0..8 {
            rig.src.write(&block, rig.time);
            other.write(&block, rig.time);
            rig.mods.advance(BLOCK, rig.time);
            rig.time += BLOCK as i64;
        }
        assert!(close(rig.offset(), 0.8, 2e-3), "offset {}", rig.offset());
        assert_eq!(rig.gain(), 12.0);
        // and the other way
        rig.mods.update(a, |r| r.depth = -0.4);
        rig.mods.update(b, |r| r.depth = -0.4);
        for _ in 0..8 {
            rig.src.write(&block, rig.time);
            other.write(&block, rig.time);
            rig.mods.advance(BLOCK, rig.time);
            rig.time += BLOCK as i64;
        }
        assert_eq!(rig.gain(), -12.0);
        assert_eq!(rig.mods.span_of("gain"), (-0.8, 0.0));
    }

    #[test]
    fn two_routes_from_one_source_share_one_read() {
        let mut rig = Rig::new();
        let a = rig.link("gain");
        let b = rig.link("mix");
        rig.mods.update(b, |r| r.depth = -0.5);
        rig.run(0.9, 0.5);
        assert!(close(rig.mods.level(a), 1.0, 1e-3) && close(rig.mods.level(b), 1.0, 1e-3));
        let audio = lock(&rig.mods.audio);
        assert_eq!((audio.plan.sources.len(), audio.plan.links.len()), (1, 2));
        drop(audio);
        let _scope = rig.mods.scope();
        assert!(close(rig.params.mix.eff(), 50.0, 0.1), "mix {}", rig.params.mix.eff());
    }

    #[test]
    fn humanize_stays_within_its_amount_and_repeats_for_a_seed() {
        let run = |seed: u64, chunk: usize| -> Vec<f32> {
            let params = params();
            let mods = Mods::new(params.clone());
            mods.prepare_with(None, RATE, InstanceId::NONE, "Test");
            mods.set_seed(seed);
            let id = mods.set_humanize("gain", Some(0.2)).unwrap();
            mods.update(id, |r| {
                let RouteKind::Humanize(h) = &mut r.kind else { unreachable!() };
                h.rate_hz = 20.0;
            });
            assert!(mods.active());
            assert_eq!(mods.status(id), RouteStatus::Live);
            assert_eq!(mods.span_of("gain"), (-0.2, 0.2));
            let mut out = Vec::new();
            // 20 seconds: 400 targets
            for _ in 0..(20.0 * RATE) as usize / chunk {
                mods.advance(chunk, NO_TIME);
                let offset = mods.offset_of(params.gain.as_ptr());
                assert!(offset.abs() <= 0.2, "offset {offset}");
                assert!(close(mods.level(id) * 0.2, offset, 1e-6));
                out.push(offset);
            }
            let _scope = mods.scope();
            let expected = -12.0 + 24.0 * (0.5 + out[out.len() - 1]);
            assert!(close(params.gain.eff(), expected, 1e-3));
            out
        };
        let a = run(7, 64);
        assert_eq!(a, run(7, 64), "the same seed gives the same movement");
        assert_ne!(a, run(8, 64), "another seed gives another");
        // it moves, both ways, and uses a good part of the amount
        let (lo, hi) = a.iter().fold((0.0f32, 0.0f32), |(lo, hi), x| (lo.min(*x), hi.max(*x)));
        assert!(lo < -0.08 && hi > 0.08, "range {lo}..{hi}");
        // smoothed: no jumps from one 64-frame chunk to the next (a step would be up to 0.4)
        let jump = a.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max);
        assert!(jump < 0.03, "largest step {jump}");
        // continuous across chunk boundaries: other chunk sizes trace the same curve
        let b = run(7, 16);
        let c = run(7, 256);
        for (i, x) in a.iter().enumerate() {
            assert!(close(*x, b[i * 4 + 3], 1e-4), "chunk 16 at {i}: {x} vs {}", b[i * 4 + 3]);
        }
        for (i, x) in c.iter().enumerate() {
            assert!(close(*x, a[i * 4 + 3], 1e-4), "chunk 256 at {i}");
        }
    }

    #[test]
    fn humanize_without_smoothing_steps_once_per_period() {
        let params = params();
        let mods = Mods::new(params.clone());
        mods.set_seed(3);
        let id = mods.set_humanize("gain", Some(1.0)).unwrap();
        mods.update(id, |r| {
            let RouteKind::Humanize(h) = &mut r.kind else { unreachable!() };
            h.rate_hz = 10.0; // 4800 frames = 75 chunks
            h.smooth = 0.0;
        });
        let mut values = Vec::new();
        for _ in 0..750 {
            mods.advance(BLOCK, NO_TIME);
            values.push(mods.level(id));
        }
        let changes = values.windows(2).filter(|w| w[0] != w[1]).count();
        assert_eq!(changes, 9, "ten targets in one second");
        assert!(values.iter().all(|v| (-1.0..=1.0).contains(v)));
        // one humanize route per parameter: setting it again changes the amount
        assert_eq!(mods.set_humanize("gain", Some(0.5)), Some(id));
        assert_eq!(mods.routes().len(), 1);
        assert_eq!(mods.routes()[0].depth, 0.5);
        // `None` removes it
        assert_eq!(mods.set_humanize("gain", None), None);
        assert!(mods.routes().is_empty());
    }

    #[test]
    fn a_disabled_route_gives_exactly_zero() {
        let mut rig = Rig::new();
        let id = rig.link("gain");
        let hum = rig.mods.set_humanize("gain", Some(0.3)).unwrap();
        rig.run(0.9, 0.3);
        assert!(rig.offset() != 0.0);
        rig.mods.update(id, |r| r.enabled = false);
        rig.mods.update(hum, |r| r.enabled = false);
        // still "active" until the audio thread has taken the change and zeroed the offsets
        assert!(rig.mods.active());
        rig.run(0.9, 0.01);
        assert!(!rig.mods.active());
        assert_eq!(rig.offset().to_bits(), 0.0f32.to_bits());
        assert_eq!(rig.gain().to_bits(), rig.params.gain.value().to_bits());
        assert_eq!((rig.mods.status(id), rig.mods.status(hum)), (RouteStatus::Off, RouteStatus::Off));
        assert_eq!((rig.mods.level(id), rig.mods.level(hum)), (0.0, 0.0));
        assert_eq!(rig.mods.span_of("gain"), (0.0, 0.0));
        // on again
        rig.mods.update(id, |r| r.enabled = true);
        assert!(rig.mods.active());
        rig.run(0.9, 0.3);
        assert!(close(rig.offset(), 0.25, 1e-3));
        // removing the routes ends it the same way
        rig.mods.remove(id);
        rig.mods.remove(hum);
        rig.run(0.9, 0.01);
        assert!(!rig.mods.active());
        assert_eq!(rig.gain().to_bits(), rig.params.gain.value().to_bits());
    }

    #[test]
    fn an_instance_without_routes_changes_nothing() {
        let rig = Rig::new();
        assert!(!rig.mods.active());
        rig.mods.advance(BLOCK, 0);
        let _scope = rig.mods.scope();
        assert_eq!(rig.params.gain.eff().to_bits(), rig.params.gain.value().to_bits());
        assert_eq!(rig.params.mix.eff().to_bits(), rig.params.mix.value().to_bits());
    }

    #[test]
    fn the_offset_goes_on_top_of_a_hub_override() {
        let mut rig = Rig::new();
        let link = PluginLink::new("com.ironjawaudio.test", "Test", "1", rig.params.clone(), None);
        rig.link("gain");
        rig.run(0.9, 0.5);
        // the hub's value is 0.75 normalised (6 dB) in the saved field; the offset is +0.25
        link.restore(Some(&r#"{"id":"00000000000000000000000000000001","ov":{"gain":{"n":0.625,"p":3.0}}}"#.to_string()));
        let _hub = link.scope();
        assert_eq!(rig.params.gain.eff(), 3.0);
        let _mods = rig.mods.scope();
        assert!(close(rig.params.gain.eff(), -12.0 + 24.0 * (0.625 + 0.25), 0.03), "gain {}", rig.params.gain.eff());
    }

    #[test]
    fn stepped_parameters_are_refused() {
        let rig = Rig::new();
        let src = rig.src.id();
        for param in ["steps", "mode", "on", "nope", ""] {
            assert!(!rig.mods.can_modulate(param));
            assert_eq!(rig.mods.add_link(param, src, TAP_OUT, "x"), None, "{param}");
            assert_eq!(rig.mods.set_humanize(param, Some(0.5)), None, "{param}");
        }
        assert!(rig.mods.can_modulate("gain") && rig.mods.can_modulate("mix"));
        assert_eq!(rig.mods.add_link("gain", InstanceId::NONE, TAP_OUT, "x"), None, "no source");
        assert!(rig.mods.routes().is_empty());
        assert!(!rig.mods.active());
        // a route cannot be moved onto one either
        let id = rig.link("gain");
        rig.mods.update(id, |r| r.param = "mode".into());
        assert_eq!(rig.mods.routes()[0].param, "gain");
        rig.mods.update(id, |r| r.param = "mix".into());
        assert_eq!(rig.mods.routes_for("mix").len(), 1);
        // nor turned into another kind, nor given another id
        rig.mods.update(id, |r| {
            r.kind = RouteKind::Humanize(HumanizeRoute::default());
            r.id = RouteId(99);
        });
        assert!(matches!(rig.mods.routes()[0].kind, RouteKind::Link(_)));
        assert_eq!(rig.mods.routes()[0].id, id);
        // the instance holds a bounded number of routes
        for _ in 0..MAX_ROUTES * 2 {
            rig.mods.add_link("gain", src, TAP_OUT, "x");
        }
        assert_eq!(rig.mods.routes().len(), MAX_ROUTES);
        rig.mods.clear_links("gain");
        assert_eq!(rig.mods.routes().len(), 1, "the link on mix stays");
    }

    #[test]
    fn clear_links_leaves_humanize() {
        let rig = Rig::new();
        rig.link("gain");
        rig.link("gain");
        let hum = rig.mods.set_humanize("gain", Some(0.1)).unwrap();
        let other = rig.link("mix");
        rig.mods.clear_links("gain");
        let left: Vec<RouteId> = rig.mods.routes().iter().map(|r| r.id).collect();
        assert_eq!(left, vec![hum, other]);
    }

    #[test]
    fn routes_survive_a_save_and_a_load() {
        let rig = Rig::new();
        let a = rig.link("gain");
        rig.mods.update(a, |r| {
            r.depth = -0.35;
            let RouteKind::Link(l) = &mut r.kind else { unreachable!() };
            *l = LinkRoute {
                sensitivity_db: 3.5,
                floor_db: -40.0,
                ceiling_db: -12.5,
                attack_ms: 1.5,
                release_ms: 333.0,
                curve: -0.3,
                invert: true,
                hp_hz: 80.0,
                lp_hz: 5000.0,
                ..l.clone()
            };
        });
        let b = rig.link("mix");
        rig.mods.update(b, |r| r.enabled = false);
        let h = rig.mods.set_humanize("mix", Some(0.1)).unwrap();
        rig.mods.update(h, |r| {
            let RouteKind::Humanize(h) = &mut r.kind else { unreachable!() };
            h.rate_hz = 0.5;
            h.smooth = 0.25;
        });
        rig.mods.set_seed(0xDEAD_BEEF_0123_4567);
        let saved = rig.mods.persist();
        let routes = rig.mods.routes();
        assert_eq!(routes.len(), 3);

        // the format: ids as 32 hex characters, tap codes as 8
        let v: Value = serde_json::from_str(&saved).unwrap();
        assert_eq!(v["routes"][0]["source"].as_str().unwrap(), rig.src.id().to_string());
        assert_eq!(v["routes"][0]["source"].as_str().unwrap().len(), 32);
        assert_eq!(v["routes"][0]["tap"].as_str().unwrap(), format!("{TAP_OUT:08x}"));
        assert_eq!(v["self"].as_str().unwrap(), rig.mods.id().to_string());
        assert_eq!(v["seed"].as_str().unwrap(), "deadbeef01234567");

        let loaded = Mods::new(params());
        loaded.restore(Some(&saved));
        assert_eq!(loaded.routes(), routes);
        assert_eq!(loaded.persist().replace(&rig.mods.id().to_string(), ""), saved.replace(&rig.mods.id().to_string(), ""));
        assert!(loaded.active());
        // new routes get ids after the loaded ones
        let next = loaded.add_link("gain", rig.src.id(), TAP_IN, "x").unwrap();
        assert!(routes.iter().all(|r| r.id < next));

        // unknown fields are ignored; routes for parameters that are gone or stepped are dropped
        let mut v: Value = serde_json::from_str(&saved).unwrap();
        v["future"] = json!({"a": [1, 2, 3]});
        v["routes"][0]["future"] = json!("x");
        v["routes"][1]["param"] = json!("removed_in_v2");
        v["routes"][2]["param"] = json!("mode");
        loaded.restore(Some(&v.to_string()));
        assert_eq!(loaded.routes(), routes[..1].to_vec());

        // a project saved before this module: no routes
        loaded.restore(None);
        assert!(loaded.routes().is_empty());
    }

    #[test]
    fn bad_saved_fields_never_panic() {
        let mods = Mods::new(params());
        let id = "0123456789abcdef0123456789abcdef";
        let garbage = [
            String::new(),
            "not json".into(),
            "null".into(),
            "[]".into(),
            "42".into(),
            "{".into(),
            "{}".into(),
            r#"{"routes":7}"#.into(),
            r#"{"routes":[1,"x",null,[],{}]}"#.into(),
            r#"{"seed":12,"self":false,"routes":{"a":1}}"#.into(),
            r#"{"seed":"zz","self":"short","routes":[{"param":"gain"}]}"#.into(),
            r#"{"routes":[{"param":"gain","kind":"lfo"}]}"#.into(),
            r#"{"routes":[{"param":7,"kind":"link"}]}"#.into(),
            format!(r#"{{"routes":[{{"param":"gain","kind":"link","source":"{id}"}}]}}"#),
            format!(r#"{{"routes":[{{"param":"gain","kind":"link","source":"{id}","tap":"xyz"}}]}}"#),
            format!(r#"{{"routes":[{{"param":"gain","kind":"link","source":"{id}","tap":7}}]}}"#),
            r#"{"routes":[{"param":"gain","kind":"link","source":"00000000000000000000000000000000","tap":"206e6920"}]}"#.into(),
            r#"{"routes":[{"param":"gain","kind":"link","source":"zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz","tap":"206e6920"}]}"#.into(),
            "\u{0}\u{1}\u{2}".into(),
            "[".repeat(100_000),
            "9".repeat(MAX_FIELD_BYTES + 1),
        ];
        for text in &garbage {
            mods.restore(Some(text));
            assert!(mods.routes().is_empty(), "{}", &text[..text.len().min(80)]);
            assert!(!mods.active());
            mods.advance(BLOCK, 0);
        }
        // wild numbers in an otherwise good route are brought into range
        let wild = format!(
            r#"{{"routes":[
                {{"id":4294967295,"param":"gain","kind":"link","source":"{id}","tap":"206e6920","depth":1e30,"sens":-1e9,"floor":"x","ceil":-500,
                  "attack":-3,"release":1e300,"curve":9,"hp":-4,"lp":1e9,"invert":"yes","on":1,"name":"{}"}},
                {{"id":4294967295,"param":"gain","kind":"humanize","depth":-0.5,"rate":0,"smooth":77}},
                {{"id":-3,"param":"gain","kind":"humanize","depth":0.1}},
                {{"id":1.5,"param":"mix","kind":"humanize","depth":null}}
            ]}}"#,
            "n".repeat(500)
        );
        mods.restore(Some(&wild));
        let routes = mods.routes();
        assert_eq!(routes.len(), 3, "the second humanize route on gain is dropped");
        let RouteKind::Link(l) = &routes[0].kind else { panic!() };
        assert_eq!(routes[0].depth, 1.0);
        assert!(routes[0].enabled);
        assert_eq!((l.sensitivity_db, l.floor_db, l.ceiling_db), (-48.0, -48.0, -47.0));
        assert_eq!((l.attack_ms, l.release_ms, l.curve, l.hp_hz, l.lp_hz, l.invert), (0.0, 120.0, 1.0, 0.0, 20_000.0, false));
        assert_eq!(l.source_name.len(), 64);
        let RouteKind::Humanize(h) = &routes[1].kind else { panic!() };
        assert_eq!((routes[1].depth, h.rate_hz, h.smooth), (0.5, 0.01, 1.0));
        assert_eq!(routes[2].depth, 0.0);
        // ids are unique whatever the field said
        assert!(routes[0].id != routes[1].id && routes[1].id != routes[2].id && routes[0].id != routes[2].id);
        for _ in 0..100 {
            mods.advance(BLOCK, NO_TIME);
        }
        assert!(mods.offset_of(mods.slots[0].ptr).is_finite());
    }

    #[test]
    fn a_missing_source_waits_and_adds_nothing() {
        let mut rig = Rig::new();
        let missing = InstanceId::random();
        let id = rig.mods.add_link("gain", missing, TAP_OUT, "Gone · out").unwrap();
        // inverted, so "silence" would be the full depth: a source that is not there must still add nothing
        rig.mods.update(id, |r| {
            let RouteKind::Link(l) = &mut r.kind else { unreachable!() };
            l.invert = true;
        });
        rig.run(0.9, 0.2);
        assert_eq!(rig.mods.status(id), RouteStatus::Waiting);
        assert_eq!(rig.offset(), 0.0);
        assert_eq!(rig.mods.level(id), 0.0);
        assert_eq!(rig.gain().to_bits(), rig.params.gain.value().to_bits());
        assert_eq!(rig.mods.routes()[0].kind, RouteKind::Link(LinkRoute { source: missing, source_name: "Gone · out".into(), invert: true, ..LinkRoute::default() }));

        // the source loads later under that id: `refresh` finds it, the route comes alive and learns its name
        let mut late =
            rig.taps.claim(&Describe { id: missing, tap: TAP_OUT, kind: ij_tap::kind(b"TEST"), name: "Late · out", sample_rate: RATE }).unwrap();
        assert_eq!(late.id(), missing);
        rig.mods.refresh();
        let block = [0.0f32; BLOCK];
        for _ in 0..200 {
            late.write(&block, rig.time);
            rig.mods.advance(BLOCK, rig.time);
            rig.time += BLOCK as i64;
        }
        assert_eq!(rig.mods.status(id), RouteStatus::Live);
        assert!(close(rig.offset(), 0.25, 1e-3), "a silent source, inverted: {}", rig.offset());
        let RouteKind::Link(l) = rig.mods.routes()[0].kind.clone() else { panic!() };
        assert_eq!(l.source_name, "Late · out");

        // it goes away again: back to waiting, and the offset fades out to exactly zero
        drop(late);
        rig.run(0.9, 0.5);
        assert_eq!(rig.mods.status(id), RouteStatus::Waiting);
        assert_eq!(rig.offset(), 0.0);
    }

    #[test]
    fn without_taps_links_wait_and_humanize_works() {
        let params = params();
        let mods = Mods::new(params.clone());
        mods.prepare_with(None, RATE, InstanceId::random(), "Test");
        assert!(mods.sources().is_empty());
        let link = mods.add_link("gain", InstanceId::random(), TAP_OUT, "Somewhere").unwrap();
        let hum = mods.set_humanize("mix", Some(0.5)).unwrap();
        mods.refresh();
        let silence = [0.0f32; BLOCK];
        let mut moved = false;
        for _ in 0..2000 {
            mods.publish_in(&silence, &silence, NO_TIME);
            mods.advance(BLOCK, NO_TIME);
            mods.publish_out(&silence, &silence, NO_TIME);
            moved |= mods.offset_of(params.mix.as_ptr()) != 0.0;
        }
        assert!(moved);
        assert_eq!(mods.offset_of(params.gain.as_ptr()), 0.0);
        assert_eq!((mods.status(link), mods.status(hum)), (RouteStatus::Waiting, RouteStatus::Live));
    }

    #[test]
    fn a_source_at_another_sample_rate_is_reported_and_adds_nothing() {
        let mut rig = Rig::new();
        let mut other = source(&rig.taps, "Other · out", 44_100.0);
        let id = rig.mods.add_link("gain", other.id(), TAP_OUT, "Other · out").unwrap();
        let block = [0.9f32; BLOCK];
        for _ in 0..200 {
            other.write(&block, rig.time);
            rig.mods.advance(BLOCK, rig.time);
            rig.time += BLOCK as i64;
        }
        assert_eq!(rig.mods.status(id), RouteStatus::RateMismatch);
        assert_eq!(rig.offset(), 0.0);
        // the host changes this instance's rate to match: prepare again, and it is live
        let own = rig.mods.id();
        rig.mods.prepare_with(Some(&rig.taps), 44_100.0, own, "Test");
        assert_eq!(rig.mods.id(), own, "the taps are claimed once");
        for _ in 0..400 {
            other.write(&block, rig.time);
            rig.mods.advance(BLOCK, rig.time);
            rig.time += BLOCK as i64;
        }
        assert_eq!(rig.mods.status(id), RouteStatus::Live);
        assert!(close(rig.offset(), 0.25, 1e-3));
    }

    #[test]
    fn a_source_that_stops_writing_goes_stale() {
        let mut rig = Rig::new();
        let id = rig.link("gain");
        let block = [0.9f32; BLOCK];
        for _ in 0..200 {
            rig.src.write(&block, NO_TIME);
            rig.mods.advance(BLOCK, NO_TIME);
        }
        assert_eq!(rig.mods.status(id), RouteStatus::Live);
        // ij-tap calls a source without a timeline stale after a quarter of a second
        std::thread::sleep(std::time::Duration::from_millis(400));
        for _ in 0..2000 {
            rig.mods.advance(BLOCK, NO_TIME);
        }
        assert_eq!(rig.mods.status(id), RouteStatus::Stale);
        assert!(rig.offset() < 0.01, "a stale source is silence: {}", rig.offset());
    }

    #[test]
    fn every_instance_is_a_source_and_knows_itself() {
        let taps = taps();
        let (pa, pb) = (params(), params());
        let (a, b) = (Mods::new(pa.clone()), Mods::new(pb.clone()));
        let saved = InstanceId::random();
        a.prepare_with(Some(&taps), RATE, saved, "FET-76");
        assert_eq!(a.id(), saved);
        // a duplicated track: the second instance comes up with the same saved id and the same routes
        let own_in = a.add_link("gain", saved, TAP_IN, "FET-76 · in").unwrap();
        b.restore(Some(&a.persist()));
        b.prepare_with(Some(&taps), RATE, saved, "FET-76");
        assert!(b.id() != saved && !b.id().is_none(), "the duplicate gets its own id");
        let RouteKind::Link(l) = b.routes()[0].kind.clone() else { panic!() };
        assert_eq!(l.source, b.id(), "its route to itself follows");

        let list = a.sources();
        let names: Vec<(&str, bool)> = list.iter().map(|s| (s.name.as_str(), s.is_self)).collect();
        assert_eq!(names, vec![("FET-76 · in", true), ("FET-76 · out", true), ("FET-76 2 · in", false), ("FET-76 2 · out", false)]);
        assert_eq!((list[0].id, list[0].tap, list[1].tap), (saved, TAP_IN, TAP_OUT));
        assert!(b.sources().iter().all(|s| s.is_self == s.name.starts_with("FET-76 2")));

        // A follows its own input, B follows A's output
        let a_out = b.add_link("mix", saved, TAP_OUT, "FET-76 · out").unwrap();
        b.update(a_out, |r| r.depth = -1.0);
        let (loud, quiet) = ([0.9f32; BLOCK], [0.0f32; BLOCK]);
        let mut time = 0;
        for _ in 0..400 {
            a.publish_in(&loud, &loud, time);
            a.advance(BLOCK, time);
            a.publish_out(&quiet, &loud, time); // mid = 0.45
            b.publish_in(&quiet, &quiet, time);
            b.advance(BLOCK, time);
            b.publish_out(&quiet, &quiet, time);
            time += BLOCK as i64;
        }
        assert_eq!((a.status(own_in), b.status(a_out)), (RouteStatus::Live, RouteStatus::Live));
        assert!(close(a.offset_of(pa.gain.as_ptr()), 0.25, 1e-3));
        let expected = mapped(0.45, -48.0, -6.0, 0.0, false);
        assert!(close(b.offset_of(pb.mix.as_ptr()), -expected, 2e-3), "{}", b.offset_of(pb.mix.as_ptr()));
        assert_eq!(b.offset_of(pb.gain.as_ptr()), 0.0, "B's copy of the self route hears B's silent input");

        // a project is loaded into A: it moves to the id in that state, once
        let loaded = InstanceId::random();
        a.prepare_with(Some(&taps), RATE, loaded, "FET-76");
        assert_eq!(a.id(), loaded);
        assert!(a.sources().iter().filter(|s| s.is_self).all(|s| s.id == loaded && s.name.starts_with("FET-76 ·")));
        assert_eq!(a.sources().len(), 4);
        // dropping an instance takes its taps out of the list
        drop(b);
        assert_eq!(a.sources().len(), 2);
    }

    #[test]
    fn the_audio_thread_calls_do_not_allocate() {
        let mut rig = Rig::new();
        let a = rig.link("gain");
        let b = rig.link("mix");
        rig.mods.update(b, |r| {
            let RouteKind::Link(l) = &mut r.kind else { unreachable!() };
            l.hp_hz = 100.0;
            l.lp_hz = 4000.0;
        });
        rig.mods.set_humanize("gain", Some(0.1));
        rig.mods.add_link("mix", InstanceId::random(), TAP_IN, "missing");
        rig.run(0.5, 0.05);
        // changes the audio thread has to pick up inside the checked region: an edit, a new route, a removed one
        rig.mods.update(a, |r| r.depth = 0.5);
        let block = [0.5f32; BLOCK];
        let big = [0.5f32; 1000];
        let (mods, params) = (rig.mods.clone(), rig.params.clone());
        let (src, mut time) = (&mut rig.src, rig.time);
        // the same check nih-plug runs on the audio thread
        assert_no_alloc::assert_no_alloc(|| {
            for i in 0..200 {
                src.write(&block, time);
                mods.publish_in(&block, &block, time);
                if mods.active() {
                    mods.advance(BLOCK, time);
                }
                let _scope = mods.scope();
                let _ = (params.gain.eff(), params.mix.eff(), params.mode.eff());
                mods.publish_out(&block, &block, time);
                time += BLOCK as i64;
                if i == 100 {
                    // a block longer than the internal chunk
                    mods.advance(big.len(), NO_TIME);
                }
            }
        });
        rig.mods.remove(b);
        rig.mods.set_humanize("mix", Some(0.2));
        assert_no_alloc::assert_no_alloc(|| {
            for _ in 0..10 {
                mods.advance(BLOCK, NO_TIME);
            }
        });
        // taking the last route away is picked up (and the offsets zeroed) without allocating too
        for route in rig.mods.routes() {
            rig.mods.remove(route.id);
        }
        assert_no_alloc::assert_no_alloc(|| {
            assert!(mods.active());
            mods.advance(BLOCK, NO_TIME);
            assert!(!mods.active());
            let _scope = mods.scope();
            assert_eq!(params.gain.eff().to_bits(), params.gain.value().to_bits());
        });
    }

    #[test]
    fn the_editor_can_change_routes_while_the_audio_thread_runs() {
        let mut rig = Rig::new();
        let id = rig.link("gain");
        rig.mods.set_humanize("mix", Some(0.2));
        let mods = rig.mods.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let editor = std::thread::spawn(move || {
            let mut n = 0u32;
            while !stop2.load(Ordering::Acquire) {
                mods.update(id, |r| r.depth = (n % 100) as f32 / 100.0);
                if n % 7 == 0 {
                    let extra = mods.add_link("mix", InstanceId::random(), TAP_IN, "x");
                    mods.refresh();
                    let _ = (mods.routes(), mods.sources(), mods.persist(), mods.status(id), mods.level(id));
                    extra.map(|e| mods.remove(e));
                }
                n += 1;
            }
            mods.update(id, |r| r.depth = 0.5);
            n
        });
        let block = [0.9f32; BLOCK];
        for _ in 0..20_000 {
            rig.src.write(&block, rig.time);
            rig.mods.publish_in(&block, &block, rig.time);
            rig.mods.advance(BLOCK, rig.time);
            let offset = rig.offset();
            assert!((0.0..=1.0).contains(&offset), "offset {offset}");
            let _ = rig.gain();
            rig.time += BLOCK as i64;
        }
        stop.store(true, Ordering::Release);
        assert!(editor.join().unwrap() > 0);
        // the last change wins
        rig.run(0.9, 0.1);
        assert!(close(rig.offset(), 0.5, 1e-3), "offset {}", rig.offset());
    }

    #[test]
    fn mods_can_be_shared_between_threads() {
        fn shared<T: Send + Sync>() {}
        shared::<Mods>();
    }
}
