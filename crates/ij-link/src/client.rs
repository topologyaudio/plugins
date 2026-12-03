//! The plugin side of ij-link.
//!
//! One background thread per plugin binary (a [`Runtime`]), shared by all instances of that plugin
//! in the process, started with the first instance and stopped (and joined) with the last.
//!
//! - No hub: the thread wakes every 2.5 s, looks at the discovery folder and sleeps again.
//! - Hub found: one pipe connection per binary carries every instance. The thread sends each
//!   instance's description and schema, then every 50 ms the parameter values that changed, the
//!   meters, the routes when they changed and the stream fingerprints; between ticks it waits on
//!   the pipe, so a `set` from the hub is handled as soon as it arrives.
//! - Stopping: [`Link`] drop unregisters; the last one sets the stop flag, wakes the thread and joins
//!   it. Every wait in the thread has a timeout of at most the tick, and writes give up after 200 ms,
//!   so the join takes milliseconds and no thread outlives the plugin binary.
//!
//! The audio thread only touches [`Link::linked`] (one atomic load) and the [`Fingerprinter`].
use crate::discovery;
use crate::fp::{FpRing, Fingerprinter};
use crate::proto::{self, ClientMsg, HubMsg, ParamInfo, ParamValue, Route, RouteInput, SetValue};
use crate::transport::{self, Connection, ReadStatus, Wake};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// What a plugin instance describes about itself besides parameters (may change at run time).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Description {
    /// "VST3", "CLAP", "standalone", or "" before the host initialised the instance
    pub api: String,
    pub sample_rate: f32,
    pub latency: u32,
    /// track name from the host (no host gives one to nih-plug plugins today)
    pub host_track: Option<String>,
}

/// The outcome of one parameter in a `set` or `restore`.
pub type ParamOutcome = Result<(ParamValue, ParamValue), &'static str>;

/// What a plugin answers to a `set` batch.
#[derive(Debug, Default)]
pub struct SetOutcome {
    /// per requested parameter (index in the schema): (previous, now in effect) or the reason it was refused
    pub results: Vec<(usize, ParamOutcome)>,
    /// the host could not be told yet (see `proto::SetResult::pending`)
    pub pending: bool,
}

/// The plugin, as the link sees it. Every method is called from the link's background thread,
/// never from the audio thread, and never while the link holds a lock.
pub trait Source: Send + Sync + 'static {
    /// Parameters, in a fixed order (indices below refer to it).
    fn schema(&self) -> Vec<ParamInfo>;
    /// Current values the DSP uses, (normalised, real units), in schema order.
    fn sample(&self, out: &mut Vec<(f32, f32)>);
    /// The plugin's display string for a value.
    fn display(&self, index: usize, normalized: f32) -> String;
    /// Indices of parameters whose value came from the hub and has not reached the host yet.
    fn pending(&self, _out: &mut Vec<usize>) {}
    /// Named meter readings (see `proto::MeterItem` for the standard names).
    fn meters(&self, _out: &mut Vec<(String, f32)>) {}
    /// Restart peak hold and averages.
    fn reset_meters(&self) {}
    /// Apply a batch of values as one gesture. Values are already range-checked for finiteness;
    /// clamp, snap and report.
    fn set(&self, values: &[(usize, SetValue)], label: &str) -> SetOutcome;
    /// Show the short "linked" mark.
    fn identify(&self) {}
    fn description(&self) -> Description {
        Description::default()
    }
    /// Id of the bypass parameter, if the plugin has one.
    fn bypass(&self) -> Option<String> {
        None
    }

    /// Routable inputs. Empty (the default) means the plugin takes no routes: it advertises no
    /// "routes" capability and the hub refuses route edits for it.
    fn route_inputs(&self) -> Vec<RouteInput> {
        Vec::new()
    }
    /// The current incoming routes (only asked when `route_inputs` is not empty).
    fn routes(&self) -> Vec<Route> {
        Vec::new()
    }
    /// Replace the incoming routes (already validated against `route_inputs`). The plugin stores
    /// them in its own project state.
    fn set_routes(&self, _routes: Vec<Route>) -> Result<(), String> {
        Err("this plugin takes no routes".into())
    }

    /// True when the plugin keeps extra state for snapshots ("blob" capability).
    fn has_blob(&self) -> bool {
        false
    }
    fn blob(&self) -> Option<serde_json::Value> {
        None
    }
    fn set_blob(&self, _blob: serde_json::Value) -> Result<(), String> {
        Err("this plugin keeps no extra state".into())
    }
}

/// Fixed facts about an instance.
#[derive(Clone, Debug)]
pub struct Info {
    pub slug: String,
    pub name: String,
    pub version: String,
}

const F_ID: u32 = 1;
const F_DESC: u32 = 2;
const F_ROUTES: u32 = 4;
const F_DATA: u32 = 8;

struct Inst {
    id: Mutex<String>,
    id_gen: AtomicU64,
    info: Info,
    source: Arc<dyn Source>,
    ring: Arc<FpRing>,
    linked: Arc<AtomicBool>,
    hub_data: Mutex<Option<String>>,
    flags: AtomicU32,
    serial: AtomicU32,
    rt: Mutex<Option<Arc<Runtime>>>,
}

/// One plugin instance's link. Cheap to create (no thread); [`Link::start`] registers it.
pub struct Link {
    inner: Arc<Inst>,
}

impl Link {
    pub fn new(info: Info, source: Arc<dyn Source>) -> Link {
        Link {
            inner: Arc::new(Inst {
                id: Mutex::new(crate::new_uuid()),
                id_gen: AtomicU64::new(0),
                info,
                source,
                ring: Arc::new(FpRing::new()),
                linked: Arc::new(AtomicBool::new(false)),
                hub_data: Mutex::new(None),
                flags: AtomicU32::new(0),
                serial: AtomicU32::new(0),
                rt: Mutex::new(None),
            }),
        }
    }

    /// The instance id: 32 lowercase hex characters (a u128), the same form ij-tap uses.
    pub fn id(&self) -> String {
        self.inner.id.lock().unwrap().clone()
    }

    /// Counts id changes (a plugin that mirrors the id elsewhere, such as ij-tap, can watch it).
    pub fn id_generation(&self) -> u64 {
        self.inner.id_gen.load(Ordering::Acquire)
    }

    /// Supply or change the id (from saved state, or from ij-tap after it resolved a duplicate).
    /// Returns false for an id that is not 32 lowercase hex. When the id is already used by another
    /// instance of this plugin in this process (a duplicated track), a fresh one is chosen: read it
    /// back with [`Link::id`]. The hub is told with an `instance` message carrying `prev`.
    pub fn set_id(&self, id: &str) -> bool {
        if !proto::valid_instance_id(id) {
            return false;
        }
        let rt = self.inner.rt.lock().unwrap().clone();
        let taken = rt.as_ref().is_some_and(|rt| rt.id_taken(id, &self.inner));
        let new = if taken { crate::new_uuid() } else { id.to_string() };
        self.replace_id(new);
        true
    }

    fn replace_id(&self, new: String) {
        let mut cur = self.inner.id.lock().unwrap();
        if *cur != new {
            *cur = new;
            self.inner.id_gen.fetch_add(1, Ordering::AcqRel);
            drop(cur);
            self.flag(F_ID);
        }
    }

    /// True when `id` is used by another registered instance of this plugin in this process.
    pub fn id_in_use(&self, id: &str) -> bool {
        let rt = self.inner.rt.lock().unwrap().clone();
        rt.is_some_and(|rt| rt.id_taken(id, &self.inner))
    }

    fn flag(&self, f: u32) {
        flag_inst(&self.inner, f);
    }

    /// Register with this binary's runtime (starts its thread if needed). Does nothing with
    /// `IJ_LINK=0`. Safe to call again.
    pub fn start(&self) {
        let rt = Runtime::global();
        if rt.cfg.enabled {
            self.start_in(rt);
        }
    }

    /// Register with a given runtime (tests run several in one process).
    pub fn start_in(&self, rt: &Arc<Runtime>) {
        let mut slot = self.inner.rt.lock().unwrap();
        if slot.is_some() {
            return;
        }
        *slot = Some(rt.clone());
        drop(slot);
        if let Some(new) = rt.register(&self.inner) {
            self.replace_id(new);
        }
    }

    /// Audio thread: true while a hub is connected (fingerprints and meters are only worth
    /// computing then). One relaxed atomic load.
    #[inline]
    pub fn linked(&self) -> bool {
        self.inner.linked.load(Ordering::Relaxed)
    }

    /// The audio-thread fingerprinter for this instance (create it off the audio thread).
    pub fn fingerprinter(&self) -> Fingerprinter {
        Fingerprinter::new(self.inner.ring.clone())
    }

    /// The description (latency, sample rate, format) changed: the hub gets a fresh `instance`.
    pub fn description_changed(&self) {
        self.flag(F_DESC);
    }

    /// The routes changed: the hub gets a `routes` message.
    pub fn routes_changed(&self) {
        self.flag(F_ROUTES);
    }

    /// The hub data stored in this instance (save it with the project, verbatim).
    pub fn hub_data(&self) -> Option<String> {
        self.inner.hub_data.lock().unwrap().clone()
    }

    /// Put back the hub data from saved state.
    pub fn set_hub_data(&self, data: Option<String>) {
        let data = data.filter(|d| proto::hub_data_size(d) <= proto::MAX_HUB_DATA);
        *self.inner.hub_data.lock().unwrap() = data;
        self.flag(F_DATA);
    }

    /// 1-based number of the instance in this binary (0 before `start`).
    pub fn serial(&self) -> u32 {
        self.inner.serial.load(Ordering::Relaxed)
    }
}

fn flag_inst(inst: &Arc<Inst>, f: u32) {
    inst.flags.fetch_or(f, Ordering::AcqRel);
    if let Some(rt) = inst.rt.lock().unwrap().as_ref() {
        rt.poke();
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        let rt = self.inner.rt.lock().unwrap().take();
        if let Some(rt) = rt {
            rt.unregister(&self.inner);
        }
    }
}

// ---------- runtime ----------

#[derive(Clone, Debug)]
pub struct RuntimeConfig {
    /// discovery folder (`None`: nowhere to look, the thread only idles)
    pub dir: Option<PathBuf>,
    /// false: `Link::start` does nothing (`IJ_LINK=0`)
    pub enabled: bool,
    /// how often to look for a hub while not connected
    pub scan_interval: Duration,
    /// state / meter / fingerprint period while connected
    pub tick: Duration,
}

impl RuntimeConfig {
    /// From the environment: `IJ_LINK_DIR` / `%APPDATA%\IronJaw\link`, and `IJ_LINK=0`.
    pub fn from_env() -> RuntimeConfig {
        RuntimeConfig { dir: discovery::link_dir(), enabled: discovery::enabled(), scan_interval: Duration::from_millis(2500), tick: Duration::from_millis(50) }
    }
}

struct Worker {
    shared: Arc<Shared>,
    handle: JoinHandle<()>,
    exit: Arc<Exit>,
}

const RUNNING: u8 = 0;
const FINISHED: u8 = 1;
const DETACHED: u8 = 2;

/// How the link thread and the thread that stops it agree on who releases the module pin.
struct Exit {
    state: AtomicU8,
    done: Mutex<bool>,
    cv: Condvar,
    /// this module, pinned for as long as the thread may run (0: could not pin)
    module: usize,
}

/// How long `Link` drop waits for the link thread before leaving it to finish on its own.
pub const JOIN_WAIT: Duration = Duration::from_millis(150);

struct Ctl {
    worker: Option<Worker>,
    next_serial: u32,
}

/// One per plugin binary in normal use ([`Runtime::global`]).
pub struct Runtime {
    cfg: RuntimeConfig,
    ctl: Mutex<Ctl>,
    stall_ms: Arc<AtomicU64>,
    live_threads: Arc<AtomicUsize>,
    /// the running worker's shared state, for pokes without the control lock
    live: Mutex<Option<Arc<Shared>>>,
}

struct Shared {
    insts: Mutex<Vec<Arc<Inst>>>,
    stop: AtomicBool,
    wake: Wake,
    cfg: RuntimeConfig,
    stall_ms: Arc<AtomicU64>,
}

impl Runtime {
    pub fn new(cfg: RuntimeConfig) -> Arc<Runtime> {
        Arc::new(Runtime {
            cfg,
            ctl: Mutex::new(Ctl { worker: None, next_serial: 0 }),
            stall_ms: Arc::new(AtomicU64::new(0)),
            live_threads: Arc::new(AtomicUsize::new(0)),
            live: Mutex::new(None),
        })
    }

    /// Tests: make every folder scan of this runtime take `ms` (a stalled network folder).
    #[doc(hidden)]
    pub fn test_stall_scans(&self, ms: u64) {
        self.stall_ms.store(ms, Ordering::Relaxed);
    }

    /// Tests: link threads of this runtime that have not exited yet (including detached ones).
    #[doc(hidden)]
    pub fn live_threads(&self) -> usize {
        self.live_threads.load(Ordering::Acquire)
    }

    /// This binary's runtime, configured from the environment on first use.
    pub fn global() -> &'static Arc<Runtime> {
        static G: OnceLock<Arc<Runtime>> = OnceLock::new();
        G.get_or_init(|| Runtime::new(RuntimeConfig::from_env()))
    }

    /// True while the background thread exists.
    pub fn running(&self) -> bool {
        self.ctl.lock().unwrap().worker.is_some()
    }

    fn poke(&self) {
        if let Some(s) = self.live.lock().unwrap().as_ref() {
            s.wake.set();
        }
    }

    fn id_taken(&self, id: &str, except: &Arc<Inst>) -> bool {
        let live = self.live.lock().unwrap().clone();
        live.is_some_and(|s| s.insts.lock().unwrap().iter().any(|i| !Arc::ptr_eq(i, except) && *i.id.lock().unwrap() == id))
    }

    /// Returns a replacement id when the instance's id was already taken in this process.
    fn register(&self, inst: &Arc<Inst>) -> Option<String> {
        let mut ctl = self.ctl.lock().unwrap();
        ctl.next_serial += 1;
        inst.serial.store(ctl.next_serial, Ordering::Relaxed);
        if ctl.worker.is_none() {
            let shared = Arc::new(Shared {
                insts: Mutex::new(Vec::new()),
                stop: AtomicBool::new(false),
                wake: Wake::new().ok()?,
                cfg: self.cfg.clone(),
                stall_ms: self.stall_ms.clone(),
            });
            // the module stays loaded while the thread may run, even if the host unloads the
            // plugin binary while the thread is stuck in a slow folder (see `unregister`)
            let exit = Arc::new(Exit { state: AtomicU8::new(RUNNING), done: Mutex::new(false), cv: Condvar::new(), module: module::pin() });
            let (s2, e2, live) = (shared.clone(), exit.clone(), self.live_threads.clone());
            live.fetch_add(1, Ordering::AcqRel);
            let spawned = std::thread::Builder::new().name("ij-link".into()).spawn(move || {
                run(s2);
                live.fetch_sub(1, Ordering::AcqRel);
                if e2.state.compare_exchange(RUNNING, FINISHED, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                    *e2.done.lock().unwrap() = true;
                    e2.cv.notify_all();
                    return; // the thread that stopped us joins and releases the pin
                }
                // nobody waits any more: release the pin and end the thread in one call that does
                // not return here, so no code of this module runs after it may be unloaded
                module::release_and_exit(e2.module);
            });
            let handle = match spawned {
                Ok(h) => h,
                Err(_) => {
                    self.live_threads.fetch_sub(1, Ordering::AcqRel);
                    module::release(exit.module);
                    return None;
                }
            };
            *self.live.lock().unwrap() = Some(shared.clone());
            ctl.worker = Some(Worker { shared, handle, exit });
        }
        let shared = ctl.worker.as_ref().unwrap().shared.clone();
        let mut insts = shared.insts.lock().unwrap();
        let taken = insts.iter().any(|i| *i.id.lock().unwrap() == *inst.id.lock().unwrap());
        insts.push(inst.clone());
        drop(insts);
        shared.wake.set();
        taken.then(crate::new_uuid)
    }

    /// Remove an instance; the last one stops the thread. Called from `Link` drop on a host
    /// thread, so it never blocks for long: no lock is held while waiting, the wait is at most
    /// [`JOIN_WAIT`], and a thread still stuck after that (a folder on a stalled network share) is
    /// left to finish by itself, holding its own pin on the module.
    fn unregister(&self, inst: &Arc<Inst>) {
        let w = {
            let mut ctl = self.ctl.lock().unwrap();
            let Some(w) = ctl.worker.as_ref() else { return };
            let empty = {
                let mut insts = w.shared.insts.lock().unwrap();
                insts.retain(|i| !Arc::ptr_eq(i, inst));
                insts.is_empty()
            };
            inst.linked.store(false, Ordering::Relaxed);
            if !empty {
                w.shared.wake.set();
                return;
            }
            *self.live.lock().unwrap() = None;
            ctl.worker.take().unwrap()
        };
        w.shared.stop.store(true, Ordering::Release);
        w.shared.wake.set();
        if w.handle.thread().id() == std::thread::current().id() {
            // cannot wait for ourselves: the thread releases the pin when it ends
            let _ = w.exit.state.compare_exchange(RUNNING, DETACHED, Ordering::AcqRel, Ordering::Acquire);
            return;
        }
        let finished = {
            let g = w.exit.done.lock().unwrap();
            let (g, _) = w.exit.cv.wait_timeout_while(g, JOIN_WAIT, |done| !*done).unwrap();
            *g
        };
        if !finished && w.exit.state.compare_exchange(RUNNING, DETACHED, Ordering::AcqRel, Ordering::Acquire).is_ok() {
            // still stuck: let it go (the handle is dropped, the thread frees the pin on exit)
            return;
        }
        // it finished (now or just before we gave up): the join returns at once
        let _ = w.handle.join();
        module::release(w.exit.module);
    }
}

// ---------- the background thread ----------

fn run(sh: Arc<Shared>) {
    let me = std::process::id();
    let mut ancestors: Option<Vec<u32>> = None;
    let mut next_scan = Instant::now();
    while !sh.stop.load(Ordering::Acquire) {
        if Instant::now() >= next_scan {
            next_scan = Instant::now() + sh.cfg.scan_interval;
            if let Some(dir) = &sh.cfg.dir {
                let stall = sh.stall_ms.load(Ordering::Relaxed);
                if stall > 0 {
                    // tests: a folder scan that hangs, as on a stalled network share
                    std::thread::sleep(Duration::from_millis(stall));
                }
                if sh.stop.load(Ordering::Acquire) {
                    break;
                }
                let hubs = discovery::scan(dir);
                if !hubs.is_empty() {
                    // the process tree is only read when there is a hub to choose
                    let anc = ancestors.get_or_insert_with(|| discovery::ancestors(me));
                    if let Some(h) = discovery::choose(&hubs, me, anc) {
                        if let Ok(conn) = transport::platform().connect(&h.pipe) {
                            // the pipe must belong to the process that wrote the file; a pipe
                            // whose owner cannot be read is refused (fail closed)
                            if !sh.stop.load(Ordering::Acquire) && conn.peer_pid() == Some(h.pid) {
                                Session::new(conn, &sh).run();
                                // back to scanning soon: the hub may have restarted
                                next_scan = Instant::now() + Duration::from_millis(300);
                            }
                        }
                    }
                }
            }
        }
        if sh.stop.load(Ordering::Acquire) {
            break;
        }
        let left = next_scan.saturating_duration_since(Instant::now());
        sh.wake.wait(left);
        sh.wake.reset();
    }
}

struct Ann {
    inst: Arc<Inst>,
    id: String,
    ids: HashMap<String, usize>,
    names: Vec<String>,
    last: Vec<(f32, f32)>,
    pending: Vec<usize>,
    meters: Vec<(String, f32)>,
    routes: Option<Vec<Route>>,
    desc: Description,
    inputs: Vec<RouteInput>,
}

struct Session<'a> {
    conn: Box<dyn Connection>,
    sh: &'a Shared,
    anns: Vec<Ann>,
    lines: proto::LineBuf,
    rbuf: Vec<u8>,
    tokens: f64,
    last_refill: Instant,
    scratch: Vec<(f32, f32)>,
}

const WRITE_TIMEOUT: Duration = Duration::from_millis(200);
/// Hub messages handled per second, with bursts of twice that (the rest get a "busy" answer).
/// A preset applied to tens of instances is one `set` per instance, far under this.
const MSG_RATE: f64 = 1000.0;

impl<'a> Session<'a> {
    fn new(conn: Box<dyn Connection>, sh: &'a Shared) -> Session<'a> {
        Session {
            conn,
            sh,
            anns: Vec::new(),
            lines: proto::LineBuf::default(),
            rbuf: Vec::with_capacity(64 * 1024),
            tokens: MSG_RATE * 2.0,
            last_refill: Instant::now(),
            scratch: Vec::new(),
        }
    }

    fn send(&mut self, m: &ClientMsg) -> bool {
        match proto::encode(m) {
            Ok(line) => self.conn.write_all(&line, WRITE_TIMEOUT).is_ok(),
            Err(_) => match m {
                // an instance with a very large schema and hub data: send the data on its own
                ClientMsg::Instance(i) if i.hub_data.is_some() => {
                    let mut lean = i.clone();
                    let data = lean.hub_data.take();
                    let id = lean.id.clone();
                    self.send(&ClientMsg::Instance(lean)) && self.send(&ClientMsg::Data { id, data })
                }
                // nothing else can exceed a line (batches are split well under it)
                _ => true,
            },
        }
    }

    /// Send items batched into lines of about `SOFT_LINE` bytes.
    fn send_batched<T: serde::Serialize>(&mut self, items: Vec<T>, wrap: fn(Vec<T>) -> ClientMsg) -> bool {
        let mut batch = Vec::new();
        let mut size = 0;
        for it in items {
            let n = serde_json::to_vec(&it).map(|v| v.len()).unwrap_or(0) + 1;
            if size + n > proto::SOFT_LINE && !batch.is_empty() {
                if !self.send(&wrap(std::mem::take(&mut batch))) {
                    return false;
                }
                size = 0;
            }
            size += n;
            batch.push(it);
        }
        batch.is_empty() || self.send(&wrap(batch))
    }

    fn run(mut self) {
        let insts = self.sh.insts.lock().unwrap().clone();
        for i in &insts {
            i.linked.store(true, Ordering::Relaxed);
        }
        let ok = self.send(&ClientMsg::Hello(proto::Hello { v: proto::VERSION, pid: std::process::id(), lib: crate::LIB_VERSION.into() }));
        let mut next_tick = Instant::now();
        let mut alive = ok;
        while alive && !self.sh.stop.load(Ordering::Acquire) {
            alive = self.sync_instances();
            if !alive {
                break;
            }
            if Instant::now() >= next_tick {
                alive = self.tick();
                next_tick += self.sh.cfg.tick;
                if next_tick < Instant::now() {
                    next_tick = Instant::now() + self.sh.cfg.tick;
                }
                continue;
            }
            let left = next_tick.saturating_duration_since(Instant::now());
            self.rbuf.clear();
            match self.conn.read_some(&mut self.rbuf, left, Some(&self.sh.wake)) {
                Ok(ReadStatus::Data(_)) => {
                    let data = std::mem::take(&mut self.rbuf);
                    self.lines.push(&data);
                    self.rbuf = data;
                    alive = self.handle_lines();
                }
                Ok(ReadStatus::Woken) => self.sh.wake.reset(),
                Ok(ReadStatus::Timeout) => {}
                Err(_) => alive = false,
            }
        }
        for i in self.sh.insts.lock().unwrap().iter() {
            i.linked.store(false, Ordering::Relaxed);
        }
        for a in &self.anns {
            a.inst.linked.store(false, Ordering::Relaxed);
        }
    }

    fn instance_msg(a: &Ann, schema: Vec<ParamInfo>, prev: Option<String>) -> ClientMsg {
        let src = &a.inst.source;
        let mut caps = Vec::new();
        if !a.inputs.is_empty() {
            caps.push(proto::CAP_ROUTES.to_string());
        }
        if src.has_blob() {
            caps.push(proto::CAP_BLOB.to_string());
        }
        ClientMsg::Instance(proto::InstanceMsg {
            id: a.id.clone(),
            serial: a.inst.serial.load(Ordering::Relaxed),
            slug: a.inst.info.slug.clone(),
            name: a.inst.info.name.clone(),
            version: a.inst.info.version.clone(),
            api: a.desc.api.clone(),
            host_track: a.desc.host_track.clone(),
            sample_rate: a.desc.sample_rate,
            latency: a.desc.latency,
            bypass: src.bypass(),
            params: schema,
            caps,
            inputs: a.inputs.clone(),
            prev,
            hub_data: a.inst.hub_data.lock().unwrap().clone(),
        })
    }

    /// Announce new instances, retire gone ones, re-announce changed ones.
    fn sync_instances(&mut self) -> bool {
        let insts = self.sh.insts.lock().unwrap().clone();
        // gone
        let mut i = 0;
        while i < self.anns.len() {
            if insts.iter().any(|x| Arc::ptr_eq(x, &self.anns[i].inst)) {
                i += 1;
                continue;
            }
            let a = self.anns.remove(i);
            a.inst.linked.store(false, Ordering::Relaxed);
            if !self.send(&ClientMsg::Gone { id: a.id }) {
                return false;
            }
        }
        // new
        for inst in insts {
            if self.anns.iter().any(|a| Arc::ptr_eq(&a.inst, &inst)) {
                continue;
            }
            inst.linked.store(true, Ordering::Relaxed);
            inst.flags.store(0, Ordering::Release);
            let schema = inst.source.schema();
            let id = inst.id.lock().unwrap().clone();
            let a = Ann {
                ids: schema.iter().enumerate().map(|(k, p)| (p.id.clone(), k)).collect(),
                names: schema.iter().map(|p| p.id.clone()).collect(),
                id,
                last: Vec::new(),
                pending: Vec::new(),
                meters: Vec::new(),
                routes: None,
                desc: inst.source.description(),
                inputs: inst.source.route_inputs(),
                inst,
            };
            let msg = Self::instance_msg(&a, schema, None);
            self.anns.push(a);
            if !self.send(&msg) {
                return false;
            }
            let k = self.anns.len() - 1;
            if !self.send_state(k, true) || !self.send_routes(k, true) {
                return false;
            }
        }
        // changed
        for k in 0..self.anns.len() {
            let f = self.anns[k].inst.flags.swap(0, Ordering::AcqRel);
            let desc = self.anns[k].inst.source.description();
            let desc_changed = desc != self.anns[k].desc;
            if f == 0 && !desc_changed {
                continue;
            }
            let cur = self.anns[k].inst.id.lock().unwrap().clone();
            let prev = (f & F_ID != 0 && cur != self.anns[k].id).then(|| self.anns[k].id.clone());
            if prev.is_some() || f & (F_DESC | F_DATA) != 0 || desc_changed {
                self.anns[k].id = cur;
                self.anns[k].desc = desc;
                let schema = self.anns[k].inst.source.schema();
                let msg = Self::instance_msg(&self.anns[k], schema, prev);
                if !self.send(&msg) {
                    return false;
                }
            }
            if f & F_ROUTES != 0 && !self.send_routes(k, false) {
                return false;
            }
        }
        true
    }

    fn send_routes(&mut self, k: usize, force: bool) -> bool {
        if self.anns[k].inputs.is_empty() {
            return true;
        }
        let routes = self.anns[k].inst.source.routes();
        if !force && self.anns[k].routes.as_ref() == Some(&routes) {
            return true;
        }
        self.anns[k].routes = Some(routes.clone());
        let id = self.anns[k].id.clone();
        self.send(&ClientMsg::Routes { id, routes })
    }

    fn state_item(&mut self, k: usize, full: bool) -> Option<proto::StateItem> {
        let a = &mut self.anns[k];
        self.scratch.clear();
        a.inst.source.sample(&mut self.scratch);
        let mut pending = Vec::new();
        a.inst.source.pending(&mut pending);
        let mut values = BTreeMap::new();
        for (i, &(n, v)) in self.scratch.iter().enumerate() {
            if i >= a.names.len() {
                break;
            }
            let changed = a.last.get(i).is_none_or(|&(ln, lv)| ln.to_bits() != n.to_bits() || lv.to_bits() != v.to_bits());
            if full || changed {
                values.insert(a.names[i].clone(), ParamValue { n, v, s: a.inst.source.display(i, n) });
            }
        }
        let pending_changed = pending != a.pending;
        a.last.clone_from(&self.scratch);
        if values.is_empty() && !pending_changed && !full {
            return None;
        }
        let names = pending.iter().filter_map(|&i| a.names.get(i).cloned()).collect();
        a.pending = pending;
        Some(proto::StateItem { id: a.id.clone(), full, values, pending: names })
    }

    fn send_state(&mut self, k: usize, full: bool) -> bool {
        match self.state_item(k, full) {
            Some(it) => self.send(&ClientMsg::State { items: vec![it] }),
            None => true,
        }
    }

    fn tick(&mut self) -> bool {
        let mut states = Vec::new();
        let mut meters = Vec::new();
        let mut fps = Vec::new();
        for k in 0..self.anns.len() {
            if let Some(it) = self.state_item(k, false) {
                states.push(it);
            }
            let a = &mut self.anns[k];
            let mut m = Vec::new();
            a.inst.source.meters(&mut m);
            m.retain(|(name, v)| v.is_finite() && proto::valid_param_id(name));
            m.truncate(proto::MAX_METERS);
            if m != a.meters {
                a.meters = m.clone();
                meters.push(proto::MeterItem { id: a.id.clone(), m: m.into_iter().collect() });
            }
            let mut b = Vec::new();
            a.inst.ring.drain(|e| {
                if b.len() < proto::MAX_FP_ENTRIES {
                    b.push(proto::FpEntry(e.seq, proto::hex16(e.hash), e.len, e.flags));
                }
            });
            if !b.is_empty() {
                fps.push(proto::FpItem { id: a.id.clone(), b });
            }
        }
        for k in 0..self.anns.len() {
            if !self.send_routes(k, false) {
                return false;
            }
        }
        self.send_batched(states, |items| ClientMsg::State { items })
            && self.send_batched(meters, |items| ClientMsg::Meters { items })
            && self.send_batched(fps, |items| ClientMsg::Fp { items })
    }

    fn handle_lines(&mut self) -> bool {
        loop {
            let line = match self.lines.next_line() {
                Ok(Some(l)) => l,
                Ok(None) => return true,
                Err(_) => return false, // over-long line: drop the hub
            };
            let now = Instant::now();
            self.tokens = (self.tokens + now.duration_since(self.last_refill).as_secs_f64() * MSG_RATE).min(MSG_RATE * 2.0);
            self.last_refill = now;
            let over = self.tokens < 1.0;
            if !over {
                self.tokens -= 1.0;
            }
            let mut msg = match proto::decode::<HubMsg>(&line) {
                Ok(proto::Decoded::Msg(m)) => m,
                _ => continue,
            };
            if msg.validate().is_err() {
                continue;
            }
            if over {
                // over the rate: not done, and the hub is told so it can retry
                if let Some((id, req)) = msg.target() {
                    if !self.send(&ClientMsg::Ack { id, req, what: "busy".into(), ok: false, error: "busy, retry".into() }) {
                        return false;
                    }
                }
                continue;
            }
            if !self.handle(msg) {
                return false;
            }
        }
    }

    fn find(&self, id: &str) -> Option<usize> {
        self.anns.iter().position(|a| a.id == id)
    }

    fn ack(&mut self, id: String, req: u64, what: &str, r: Result<(), String>) -> bool {
        let (ok, error) = match r {
            Ok(()) => (true, String::new()),
            Err(e) => (false, e),
        };
        self.send(&ClientMsg::Ack { id, req, what: what.into(), ok, error })
    }

    fn apply(&mut self, k: usize, id: String, req: u64, values: Vec<(String, SetValue)>, label: &str) -> bool {
        let mut known = Vec::new();
        let mut refused = BTreeMap::new();
        for (p, v) in values {
            match self.anns[k].ids.get(&p) {
                Some(&i) => known.push((i, v)),
                None => {
                    refused.insert(p, "unknown".to_string());
                }
            }
        }
        let out = if known.is_empty() { SetOutcome::default() } else { self.anns[k].inst.source.set(&known, label) };
        let mut applied = BTreeMap::new();
        for (i, r) in out.results {
            let Some(name) = self.anns[k].names.get(i).cloned() else { continue };
            match r {
                Ok((prev, now)) => {
                    applied.insert(name, proto::Applied { prev, now });
                }
                Err(e) => {
                    refused.insert(name, e.to_string());
                }
            }
        }
        let res = ClientMsg::Result(proto::SetResult { id, req, applied, refused, pending: out.pending });
        // the new values reach the hub at once, not on the next tick
        self.send(&res) && self.send_state(k, false)
    }

    fn handle(&mut self, msg: HubMsg) -> bool {
        match msg {
            HubMsg::Welcome { v, .. } => v == proto::VERSION,
            HubMsg::Ping { n } => self.send(&ClientMsg::Pong { n }),
            HubMsg::Get { id } => match self.find(&id) {
                Some(k) => self.send_state(k, true),
                None => true,
            },
            HubMsg::Set { id, req, values, label } => match self.find(&id) {
                Some(k) => self.apply(k, id, req, values.into_iter().collect(), &label),
                None => true,
            },
            HubMsg::Restore { id, req, values, blob, label } => match self.find(&id) {
                Some(k) => {
                    if let Some(b) = blob {
                        if let Err(e) = self.anns[k].inst.source.set_blob(b) {
                            let mut refused = BTreeMap::new();
                            refused.insert("blob".to_string(), proto::clip_text(&e, 64));
                            if !self.send(&ClientMsg::Result(proto::SetResult { id: id.clone(), req, refused, ..Default::default() })) {
                                return false;
                            }
                        }
                    }
                    let vals = values.into_iter().map(|(p, v)| (p, SetValue::Plain(v))).collect();
                    self.apply(k, id, req, vals, &label)
                }
                None => true,
            },
            HubMsg::Snapshot { id, req } => match self.find(&id) {
                Some(k) => {
                    self.scratch.clear();
                    let a = &self.anns[k];
                    a.inst.source.sample(&mut self.scratch);
                    let values = self.scratch.iter().zip(&a.names).map(|(&(_, v), n)| (n.clone(), v as f64)).collect();
                    let blob = if a.inst.source.has_blob() { a.inst.source.blob() } else { None };
                    self.send(&ClientMsg::Snapshot(proto::SnapshotMsg { id, req, values, blob }))
                }
                None => true,
            },
            HubMsg::Identify { id } => match self.find(&id) {
                Some(k) => {
                    self.anns[k].inst.source.identify();
                    self.ack(id, 0, "identify", Ok(()))
                }
                None => true,
            },
            HubMsg::ResetMeters { id, req } => match self.find(&id) {
                Some(k) => {
                    self.anns[k].inst.source.reset_meters();
                    self.ack(id, req, "reset_meters", Ok(()))
                }
                None => true,
            },
            HubMsg::Clash { id } => {
                if let Some(k) = self.find(&id) {
                    let inst = self.anns[k].inst.clone();
                    let mut cur = inst.id.lock().unwrap();
                    if *cur == id {
                        *cur = crate::new_uuid();
                        inst.id_gen.fetch_add(1, Ordering::AcqRel);
                        drop(cur);
                        inst.flags.fetch_or(F_ID, Ordering::AcqRel);
                    }
                }
                true
            }
            HubMsg::RoutesGet { id } => match self.find(&id) {
                Some(k) => self.send_routes(k, true),
                None => true,
            },
            HubMsg::RoutesSet { id, req, routes } => self.route_edit(id, req, routes),
            HubMsg::RoutesClear { id, req } => self.route_edit(id, req, Vec::new()),
            HubMsg::DataSet { id, req, data } => self.data_edit(id, req, Some(data)),
            HubMsg::DataClear { id, req } => self.data_edit(id, req, None),
            HubMsg::DataGet { id } => match self.find(&id) {
                Some(k) => {
                    let data = self.anns[k].inst.hub_data.lock().unwrap().clone();
                    self.send(&ClientMsg::Data { id, data })
                }
                None => true,
            },
        }
    }

    fn route_edit(&mut self, id: String, req: u64, routes: Vec<Route>) -> bool {
        let Some(k) = self.find(&id) else { return true };
        let r = if self.anns[k].inputs.is_empty() {
            Err("this plugin takes no routes".to_string())
        } else {
            match proto::validate_routes(&routes, Some(&self.anns[k].inputs)) {
                Ok(()) => self.anns[k].inst.source.set_routes(routes),
                Err(e) => Err(e.to_string()),
            }
        };
        let ok = r.is_ok();
        self.ack(id, req, "routes", r) && (!ok || self.send_routes(k, true))
    }

    fn data_edit(&mut self, id: String, req: u64, data: Option<String>) -> bool {
        let Some(k) = self.find(&id) else { return true };
        if data.as_ref().is_some_and(|d| proto::hub_data_size(d) > proto::MAX_HUB_DATA) {
            return self.ack(id, req, "data", Err(format!("hub data larger than {} bytes encoded", proto::MAX_HUB_DATA)));
        }
        *self.anns[k].inst.hub_data.lock().unwrap() = data.clone();
        self.ack(id.clone(), req, "data", Ok(())) && self.send(&ClientMsg::Data { id, data })
    }
}

/// Keeping this module (the plugin DLL, or the program) loaded while the link thread runs.
mod module {
    #[cfg(windows)]
    pub fn pin() -> usize {
        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS};
        let mut h = std::ptr::null_mut();
        // the address of this function lies in this module; the call adds a reference to it
        let ok = unsafe { GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, pin as *const u16, &mut h) };
        if ok != 0 {
            h as usize
        } else {
            0
        }
    }

    #[cfg(windows)]
    pub fn release(m: usize) {
        if m != 0 {
            unsafe { windows_sys::Win32::Foundation::FreeLibrary(m as _) };
        }
    }

    /// Drop the module reference and end the calling thread; never returns.
    #[cfg(windows)]
    pub fn release_and_exit(m: usize) -> ! {
        if m != 0 {
            unsafe { windows_sys::Win32::System::LibraryLoader::FreeLibraryAndExitThread(m as _, 0) };
        }
        unsafe { windows_sys::Win32::System::Threading::ExitThread(0) };
        #[allow(unreachable_code)]
        loop {}
    }

    #[cfg(not(windows))]
    pub fn pin() -> usize {
        0
    }
    #[cfg(not(windows))]
    pub fn release(_m: usize) {}
    #[cfg(not(windows))]
    pub fn release_and_exit(_m: usize) -> ! {
        // no module pinning outside Windows yet: end the thread normally
        loop {
            std::thread::park();
        }
    }
}
