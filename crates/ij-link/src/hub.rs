//! The hub side of ij-link: a library for IronJaw Cohort (or the `ij-link-monitor` test hub).
//!
//! Ownership: one hub per process. [`Hub::start`] returns the hub that is already running in this
//! process, if any, instead of opening a second pipe; the embedder keeps the `Arc` for as long as
//! it wants the hub (Cohort 2: created by its first strip, dropped with its last). Dropping the last
//! `Arc` (or [`Hub::stop`]) closes every connection, joins every thread and removes the discovery
//! file; plugins drop back to scanning and connect to the next hub that appears.
//!
//! Threads: one accept thread (which also runs the chain matcher about five times a second) and
//! one thread per connected plugin binary. The embedder drives everything from its own thread:
//! it reads cheap snapshots ([`Hub::instances`], [`Hub::chains`]) or drains the change queue
//! ([`Hub::drain_events`], with [`Hub::generation`] as a one-atomic "anything new?" check). No
//! callback ever runs inside the hub, and no hub call blocks for long: requests are queued to the
//! connection's thread and their answers come back as events.
use crate::chain::{Chain, MatchParams, Matcher};
use crate::discovery::{self, HubFile};
use crate::fp::{Entry, Fingerprinter, FpRing};
use crate::proto::{self, ClientMsg, HubMsg, ParamInfo, ParamValue, Route, RouteInput, SetValue};
use crate::transport::{self, Connection, Listener, ReadStatus, Wake};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::thread::JoinHandle;
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct HubOptions {
    /// discovery folder; `None`: `IJ_LINK_DIR` or `%APPDATA%\IronJaw\link`
    pub dir: Option<PathBuf>,
    /// shown to plugins and written into the hub file
    pub app: String,
    pub version: String,
    /// tests only: a hub that is not the process hub (several in one test process), with this tag
    /// in its file name
    pub isolated: Option<String>,
    /// chain matcher settings
    pub matcher: MatchParams,
}

impl Default for HubOptions {
    fn default() -> Self {
        HubOptions { dir: None, app: "IronJaw hub".into(), version: crate::LIB_VERSION.into(), isolated: None, matcher: MatchParams::default() }
    }
}

/// A linked plugin instance, as the hub knows it.
#[derive(Clone, Debug, PartialEq)]
pub struct InstanceInfo {
    /// 32 lowercase hex characters
    pub id: String,
    /// 1-based, given by the hub when the instance first appeared (kept across id changes)
    pub number: u32,
    /// the instance's own number in its plugin binary
    pub serial: u32,
    pub pid: u32,
    pub slug: String,
    pub name: String,
    pub version: String,
    pub api: String,
    pub host_track: Option<String>,
    pub sample_rate: f32,
    pub latency: u32,
    pub bypass: Option<String>,
    pub params: Vec<ParamInfo>,
    pub values: BTreeMap<String, ParamValue>,
    pub pending: Vec<String>,
    pub meters: BTreeMap<String, f32>,
    pub caps: Vec<String>,
    pub inputs: Vec<RouteInput>,
    pub routes: Vec<Route>,
    pub hub_data: Option<String>,
    /// `crate::now_ms` of the last message about this instance
    pub last_seen_ms: u64,
}

impl InstanceInfo {
    pub fn takes_routes(&self) -> bool {
        self.caps.iter().any(|c| c == proto::CAP_ROUTES)
    }
}

/// Where a local participant sits.
#[derive(Clone, Debug, PartialEq)]
pub struct Placement {
    pub node: String,
    /// index in [`ChainView::chains`]
    pub chain: usize,
    /// position in that chain (0 = first in the signal path)
    pub position: usize,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct ChainView {
    /// every participant in exactly one chain
    pub chains: Vec<Chain>,
    pub locals: Vec<Placement>,
}

/// Something changed. Drained with [`Hub::drain_events`].
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Added(String),
    Removed(String),
    IdChanged { old: String, new: String },
    /// latency, sample rate, format, schema or hub data changed
    DescriptionChanged(String),
    /// parameter values (or the pending list) changed: these parameter ids
    StateChanged { id: String, params: Vec<String> },
    RoutesChanged(String),
    DataChanged(String),
    ChainsChanged,
    SetResult(proto::SetResult),
    Snapshot(proto::SnapshotMsg),
    Ack { id: String, req: u64, what: String, ok: bool, error: String },
    Pong { n: u64 },
    /// the queue was full and older events were dropped: read the snapshots again
    Overflow,
}

#[derive(Clone, Debug, PartialEq)]
pub enum HubError {
    UnknownInstance(String),
    UnknownParams(Vec<String>),
    BadValue(String),
    /// the plugin did not advertise the "routes" capability
    NoRoutes,
    Invalid(String),
    TooLarge(usize),
    Stopped,
    /// the plugin's queue is full (or it answered "busy"): try again shortly
    Busy,
}
impl std::fmt::Display for HubError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HubError::UnknownInstance(i) => write!(f, "no linked instance {i}"),
            HubError::UnknownParams(p) => write!(f, "unknown parameter(s): {}", p.join(", ")),
            HubError::BadValue(p) => write!(f, "bad value for {p}"),
            HubError::NoRoutes => write!(f, "this plugin takes no routes"),
            HubError::Invalid(e) => write!(f, "{e}"),
            HubError::TooLarge(n) => write!(f, "hub data is {n} bytes, the limit is {}", proto::MAX_HUB_DATA),
            HubError::Stopped => write!(f, "the hub has stopped"),
            HubError::Busy => write!(f, "the plugin is busy, try again"),
        }
    }
}
impl std::error::Error for HubError {}

const MAX_EVENTS: usize = 16384;
/// Messages waiting for one connection's thread.
const MAX_QUEUED: usize = 4096;
/// Plugin binaries connected at once.
pub const MAX_CONNS: usize = 64;
/// Instances one connection may announce.
pub const MAX_INSTANCES_PER_CONN: usize = 512;
/// A connection that has not said hello by then is closed.
const HELLO_TIMEOUT: Duration = Duration::from_secs(2);
/// A plugin that takes no data for this long is disconnected.
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
/// Periodic messages (state, meters, fingerprints) a connection may send per second before the
/// rest are dropped. Answers to requests are never dropped: they are bounded by the requests.
const CONN_RATE: f64 = 4000.0;
/// Malformed or invalid lines before a connection is dropped.
const MAX_BAD: u32 = 50;

struct Inst {
    info: InstanceInfo,
    conn: u64,
}

struct ConnEntry {
    out: VecDeque<Vec<u8>>,
    wake: Arc<Wake>,
    /// set by the writer when a write failed: the reader ends the connection
    #[allow(dead_code)]
    dead: Arc<AtomicBool>,
}

struct State {
    insts: BTreeMap<String, Inst>,
    conns: HashMap<u64, ConnEntry>,
    events: VecDeque<Event>,
    next_req: u64,
    next_number: u32,
    next_conn: u64,
}

/// The matcher and the local nodes: behind their own lock, so matching never delays
/// `instances()` or `drain_events()`.
struct MState {
    matcher: Matcher,
    locals: Vec<(String, Weak<FpRing>)>,
    /// participants changed since the chains were last published
    dirty: bool,
}

/// Matcher work collected under the instance lock and done after it is released.
enum MOp {
    Add(String),
    Remove(String),
    Feed(String, Vec<Entry>),
}

struct Shared {
    st: Mutex<State>,
    mstate: Mutex<MState>,
    /// the chains as last published by the matcher tick
    view: Mutex<Arc<ChainView>>,
    generation: AtomicU64,
    stop: AtomicBool,
    accept_wake: Wake,
    opts: HubOptions,
    conn_threads: Mutex<Vec<JoinHandle<()>>>,
}

impl Shared {
    fn push(&self, st: &mut State, e: Event) {
        if st.events.len() >= MAX_EVENTS {
            // value changes can be read again from the snapshots; answers to requests cannot, so
            // those are kept as long as possible
            st.events.retain(|e| !matches!(e, Event::StateChanged { .. } | Event::Overflow));
            st.events.push_back(Event::Overflow);
            while st.events.len() >= MAX_EVENTS {
                st.events.pop_front();
            }
        }
        st.events.push_back(e);
        self.generation.fetch_add(1, Ordering::Release);
    }

    /// Queue a message for a connection's thread. Fails (never silently) when the message cannot
    /// be encoded in one line, the queue is full, or the connection is gone.
    fn queue(&self, st: &mut State, conn: u64, m: &HubMsg) -> Result<(), HubError> {
        let line = proto::encode(m).map_err(|e| HubError::Invalid(format!("cannot send: {e}")))?;
        match st.conns.get_mut(&conn) {
            Some(c) => {
                if c.out.len() >= MAX_QUEUED {
                    return Err(HubError::Busy);
                }
                c.out.push_back(line);
                c.wake.set();
                Ok(())
            }
            None => Err(HubError::Stopped),
        }
    }

    fn apply(&self, ops: Vec<MOp>) {
        if ops.is_empty() {
            return;
        }
        let now = crate::now_ms();
        let mut ms = self.mstate.lock().unwrap();
        for op in ops {
            match op {
                MOp::Add(id) => {
                    ms.matcher.add_node(&id, false);
                    ms.dirty = true;
                }
                MOp::Remove(id) => {
                    ms.matcher.remove_node(&id);
                    ms.dirty = true;
                }
                MOp::Feed(id, entries) => {
                    for e in entries {
                        ms.matcher.feed(&id, e, now);
                    }
                }
            }
        }
    }
}

pub struct Hub {
    sh: Arc<Shared>,
    accept: Mutex<Option<JoinHandle<()>>>,
    file: Option<PathBuf>,
    address: String,
}

static PROCESS_HUB: Mutex<Weak<Hub>> = Mutex::new(Weak::new());

impl Hub {
    /// Start the process hub, or return the one already running in this process (one pipe per
    /// process, never two). With `opts.isolated` set, always starts a separate hub (tests).
    pub fn start(opts: HubOptions) -> std::io::Result<Arc<Hub>> {
        if opts.isolated.is_some() {
            return Self::start_new(opts).map(Arc::new);
        }
        let mut g = PROCESS_HUB.lock().unwrap();
        if let Some(h) = g.upgrade() {
            if !h.sh.stop.load(Ordering::Acquire) {
                return Ok(h);
            }
        }
        let h = Arc::new(Self::start_new(opts)?);
        *g = Arc::downgrade(&h);
        Ok(h)
    }

    fn start_new(opts: HubOptions) -> std::io::Result<Hub> {
        let t = transport::platform();
        let pid = std::process::id();
        let address = t.new_address(pid);
        let listener = t.listen(&address)?;
        let sh = Arc::new(Shared {
            st: Mutex::new(State {
                insts: BTreeMap::new(),
                conns: HashMap::new(),
                events: VecDeque::new(),
                next_req: 1,
                next_number: 1,
                next_conn: 1,
            }),
            mstate: Mutex::new(MState { matcher: Matcher::new(opts.matcher.clone()), locals: Vec::new(), dirty: false }),
            view: Mutex::new(Arc::new(ChainView::default())),
            generation: AtomicU64::new(0),
            stop: AtomicBool::new(false),
            accept_wake: Wake::new()?,
            opts: opts.clone(),
            conn_threads: Mutex::new(Vec::new()),
        });
        let s2 = sh.clone();
        let accept = std::thread::Builder::new().name("ij-link-hub".into()).spawn(move || accept_loop(s2, listener))?;
        // the pipe exists before the file says so
        let dir = opts.dir.clone().or_else(discovery::link_dir);
        let file = dir.and_then(|d| {
            discovery::remove_stale(&d);
            let f = HubFile { v: proto::VERSION, pid, pipe: address.clone(), app: opts.app.clone(), version: opts.version.clone(), started: crate::unix_time() };
            discovery::write_hub_file(&d, &discovery::file_name(pid, opts.isolated.as_deref()), &f).ok()
        });
        Ok(Hub { sh, accept: Mutex::new(Some(accept)), file, address })
    }

    /// The pipe plugins connect to.
    pub fn address(&self) -> &str {
        &self.address
    }

    /// The discovery file, when one could be written.
    pub fn file(&self) -> Option<&PathBuf> {
        self.file.as_ref()
    }

    /// Close everything and join every thread (also done on drop).
    pub fn stop(&self) {
        if self.sh.stop.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Some(f) = &self.file {
            let _ = std::fs::remove_file(f);
        }
        self.sh.accept_wake.set();
        {
            let st = self.sh.st.lock().unwrap();
            for c in st.conns.values() {
                c.wake.set();
            }
        }
        if let Some(h) = self.accept.lock().unwrap().take() {
            let _ = h.join();
        }
        let threads = std::mem::take(&mut *self.sh.conn_threads.lock().unwrap());
        for t in threads {
            let _ = t.join();
        }
    }

    pub fn is_running(&self) -> bool {
        !self.sh.stop.load(Ordering::Acquire)
    }

    /// Increases with every event: a cheap "anything new?" check.
    pub fn generation(&self) -> u64 {
        self.sh.generation.load(Ordering::Acquire)
    }

    /// Everything that happened since the last call, oldest first.
    pub fn drain_events(&self) -> Vec<Event> {
        self.sh.st.lock().unwrap().events.drain(..).collect()
    }

    /// Every linked instance, ordered by hub number.
    pub fn instances(&self) -> Vec<InstanceInfo> {
        let mut v: Vec<InstanceInfo> = self.sh.st.lock().unwrap().insts.values().map(|i| i.info.clone()).collect();
        v.sort_by_key(|i| i.number);
        v
    }

    pub fn instance(&self, id: &str) -> Option<InstanceInfo> {
        self.sh.st.lock().unwrap().insts.get(id).map(|i| i.info.clone())
    }

    /// Find an instance by id, id prefix (at least 4 characters), hub number ("3" or "#3") or slug
    /// when only one instance has it.
    pub fn resolve(&self, reference: &str) -> Option<String> {
        let list = self.instances();
        let r = reference.trim().trim_start_matches('#');
        if let Ok(n) = r.parse::<u32>() {
            if let Some(i) = list.iter().find(|i| i.number == n) {
                return Some(i.id.clone());
            }
        }
        let by = |f: &dyn Fn(&InstanceInfo) -> bool| {
            let m: Vec<&InstanceInfo> = list.iter().filter(|i| f(i)).collect();
            (m.len() == 1).then(|| m[0].id.clone())
        };
        by(&|i| i.id == r).or_else(|| if r.len() >= 4 { by(&|i| i.id.starts_with(r)) } else { None }).or_else(|| by(&|i| i.slug == r))
    }

    /// Entries the chain matcher holds (diagnostics and tests).
    #[doc(hidden)]
    pub fn matcher_size(&self) -> usize {
        self.sh.mstate.lock().unwrap().matcher.size()
    }

    /// The chains as last worked out (about five times a second). Never waits on the matcher.
    pub fn chains(&self) -> ChainView {
        (**self.sh.view.lock().unwrap()).clone()
    }

    fn with_inst<T>(&self, id: &str, f: impl FnOnce(&Shared, &mut State, u64, &InstanceInfo) -> Result<T, HubError>) -> Result<T, HubError> {
        if !self.is_running() {
            return Err(HubError::Stopped);
        }
        let mut st = self.sh.st.lock().unwrap();
        let (conn, info) = match st.insts.get(id) {
            Some(i) => (i.conn, i.info.clone()),
            None => return Err(HubError::UnknownInstance(proto::clip_text(id, 40))),
        };
        f(&self.sh, &mut st, conn, &info)
    }

    fn req(st: &mut State) -> u64 {
        let r = st.next_req;
        st.next_req += 1;
        r
    }

    /// Change parameters (one gesture). Values: [`SetValue::Plain`] in real units,
    /// [`SetValue::Norm`] normalised, [`SetValue::Text`] parsed by the plugin. The answer arrives
    /// as [`Event::SetResult`] with the same request number.
    pub fn set(&self, id: &str, values: &[(String, SetValue)], label: &str) -> Result<u64, HubError> {
        self.with_inst(id, |sh, st, conn, info| {
            let unknown: Vec<String> = values.iter().filter(|(p, _)| !info.params.iter().any(|x| &x.id == p)).map(|(p, _)| p.clone()).collect();
            if !unknown.is_empty() {
                return Err(HubError::UnknownParams(unknown));
            }
            let req = Self::req(st);
            let mut m = HubMsg::Set { id: id.to_string(), req, values: values.iter().cloned().collect(), label: label.to_string() };
            m.validate().map_err(|e| HubError::Invalid(e.to_string()))?;
            sh.queue(st, conn, &m)?;
            Ok(req)
        })
    }

    /// Put a snapshot back (same path as `set`, plus the blob for plugins that keep one).
    pub fn restore(&self, id: &str, values: &BTreeMap<String, f64>, blob: Option<serde_json::Value>, label: &str) -> Result<u64, HubError> {
        self.with_inst(id, |sh, st, conn, _| {
            let req = Self::req(st);
            let mut m = HubMsg::Restore { id: id.to_string(), req, values: values.clone(), blob, label: label.to_string() };
            m.validate().map_err(|e| HubError::Invalid(e.to_string()))?;
            sh.queue(st, conn, &m)?;
            Ok(req)
        })
    }

    fn simple(&self, id: &str, make: impl FnOnce(u64) -> HubMsg) -> Result<u64, HubError> {
        self.with_inst(id, |sh, st, conn, _| {
            let req = Self::req(st);
            sh.queue(st, conn, &make(req))?;
            Ok(req)
        })
    }

    /// Ask for a snapshot; it arrives as [`Event::Snapshot`].
    pub fn snapshot(&self, id: &str) -> Result<u64, HubError> {
        let i = id.to_string();
        self.simple(id, move |req| HubMsg::Snapshot { id: i, req })
    }
    /// Show the "linked" mark in the instance's editor.
    pub fn identify(&self, id: &str) -> Result<u64, HubError> {
        let i = id.to_string();
        self.simple(id, move |_| HubMsg::Identify { id: i })
    }
    /// Ask for the full state again.
    pub fn refresh(&self, id: &str) -> Result<u64, HubError> {
        let i = id.to_string();
        self.simple(id, move |_| HubMsg::Get { id: i })
    }
    pub fn reset_meters(&self, id: &str) -> Result<u64, HubError> {
        let i = id.to_string();
        self.simple(id, move |req| HubMsg::ResetMeters { id: i, req })
    }
    pub fn ping(&self, id: &str, n: u64) -> Result<u64, HubError> {
        self.simple(id, move |_| HubMsg::Ping { n })
    }

    /// The instance's incoming routes, as last reported.
    pub fn routes(&self, id: &str) -> Result<Vec<Route>, HubError> {
        self.with_inst(id, |_, _, _, info| if info.takes_routes() { Ok(info.routes.clone()) } else { Err(HubError::NoRoutes) })
    }

    /// Replace the incoming routes of a destination. Refused for a plugin without the "routes"
    /// capability, and for routes that are malformed or name an input the plugin does not have.
    pub fn set_routes(&self, id: &str, routes: Vec<Route>) -> Result<u64, HubError> {
        self.with_inst(id, |sh, st, conn, info| {
            if !info.takes_routes() {
                return Err(HubError::NoRoutes);
            }
            proto::validate_routes(&routes, Some(&info.inputs)).map_err(|e| HubError::Invalid(e.to_string()))?;
            let req = Self::req(st);
            sh.queue(st, conn, &HubMsg::RoutesSet { id: id.to_string(), req, routes })?;
            Ok(req)
        })
    }

    pub fn clear_routes(&self, id: &str) -> Result<u64, HubError> {
        self.with_inst(id, |sh, st, conn, info| {
            if !info.takes_routes() {
                return Err(HubError::NoRoutes);
            }
            let req = Self::req(st);
            sh.queue(st, conn, &HubMsg::RoutesClear { id: id.to_string(), req })?;
            Ok(req)
        })
    }

    /// The hub's own data stored in the instance, as last reported.
    pub fn hub_data(&self, id: &str) -> Result<Option<String>, HubError> {
        self.with_inst(id, |_, _, _, info| Ok(info.hub_data.clone()))
    }

    /// Store data in the instance (saved with its project, never interpreted; at most 64 KB).
    pub fn set_hub_data(&self, id: &str, data: &str) -> Result<u64, HubError> {
        let n = proto::hub_data_size(data);
        if n > proto::MAX_HUB_DATA {
            return Err(HubError::TooLarge(n));
        }
        let (i, d) = (id.to_string(), data.to_string());
        self.simple(id, move |req| HubMsg::DataSet { id: i, req, data: d })
    }

    pub fn clear_hub_data(&self, id: &str) -> Result<u64, HubError> {
        let i = id.to_string();
        self.simple(id, move |req| HubMsg::DataClear { id: i, req })
    }

    /// Add an in-process participant (a Cohort strip) under its own instance id. Its audio thread
    /// feeds the returned node's [`Fingerprinter`]; dropping the node removes it.
    pub fn local_node(&self, id: &str) -> Result<LocalNode, HubError> {
        if !proto::valid_instance_id(id) {
            return Err(HubError::Invalid("a local node id is 32 lowercase hex characters".into()));
        }
        let ring = Arc::new(FpRing::new());
        let mut ms = self.sh.mstate.lock().unwrap();
        ms.matcher.add_node(id, true);
        ms.locals.retain(|(n, _)| n != id);
        ms.locals.push((id.to_string(), Arc::downgrade(&ring)));
        ms.dirty = true;
        Ok(LocalNode { id: id.to_string(), ring, hub: Arc::downgrade(&self.sh) })
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.stop();
    }
}

/// An in-process chain participant. Not tied to a connection; lives until dropped.
pub struct LocalNode {
    id: String,
    ring: Arc<FpRing>,
    hub: Weak<Shared>,
}

impl LocalNode {
    pub fn id(&self) -> &str {
        &self.id
    }
    /// The audio-thread side (create it off the audio thread; `input`/`output` never allocate).
    pub fn fingerprinter(&self) -> Fingerprinter {
        Fingerprinter::new(self.ring.clone())
    }
}

impl Drop for LocalNode {
    fn drop(&mut self) {
        if let Some(sh) = self.hub.upgrade() {
            let mut ms = sh.mstate.lock().unwrap();
            ms.matcher.remove_node(&self.id);
            ms.locals.retain(|(n, _)| n != &self.id);
            ms.dirty = true;
        }
    }
}

// ---------- threads ----------

fn accept_loop(sh: Arc<Shared>, mut listener: Box<dyn Listener>) {
    let mut next_match = crate::now_ms();
    while !sh.stop.load(Ordering::Acquire) {
        match listener.accept(Duration::from_millis(200), Some(&sh.accept_wake)) {
            Ok(Some(conn)) => {
                let id;
                let wake = match Wake::new() {
                    Ok(w) => Arc::new(w),
                    Err(_) => continue,
                };
                let Ok(writer) = conn.writer() else { continue };
                let dead = Arc::new(AtomicBool::new(false));
                {
                    let mut st = sh.st.lock().unwrap();
                    if st.conns.len() >= MAX_CONNS {
                        // too many plugin binaries connected: this one is closed at once
                        continue;
                    }
                    id = st.next_conn;
                    st.next_conn += 1;
                    st.conns.insert(id, ConnEntry { out: VecDeque::new(), wake: wake.clone(), dead: dead.clone() });
                    let welcome = HubMsg::Welcome { v: proto::VERSION, app: sh.opts.app.clone(), version: sh.opts.version.clone() };
                    let _ = sh.queue(&mut st, id, &welcome);
                }
                let (s2, s3, d2) = (sh.clone(), sh.clone(), dead.clone());
                let reader = std::thread::Builder::new().name("ij-link-conn".into()).spawn(move || conn_loop(s2, conn, id, d2));
                let writer = std::thread::Builder::new().name("ij-link-send".into()).spawn(move || write_loop(s3, writer, id, wake, dead));
                let mut threads = sh.conn_threads.lock().unwrap();
                threads.retain(|t| !t.is_finished());
                threads.extend(reader.ok());
                threads.extend(writer.ok());
            }
            Ok(None) => {}
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
        let now = crate::now_ms();
        if now >= next_match {
            next_match = now + 200;
            let view = {
                let mut ms = sh.mstate.lock().unwrap();
                let locals: Vec<(String, Arc<FpRing>)> = ms.locals.iter().filter_map(|(n, w)| w.upgrade().map(|r| (n.clone(), r))).collect();
                for (n, ring) in locals {
                    ring.drain(|e| ms.matcher.feed(&n, e, now));
                }
                let changed = ms.matcher.update(now) | std::mem::take(&mut ms.dirty);
                changed.then(|| view_of(&ms.matcher))
            };
            if let Some(v) = view {
                *sh.view.lock().unwrap() = Arc::new(v);
                let mut st = sh.st.lock().unwrap();
                sh.push(&mut st, Event::ChainsChanged);
            }
        }
    }
}

/// Sends what is queued for one connection. Ends when the connection is gone or a write fails.
fn write_loop(sh: Arc<Shared>, mut conn: Box<dyn Connection>, cid: u64, wake: Arc<Wake>, dead: Arc<AtomicBool>) {
    while !sh.stop.load(Ordering::Acquire) && !dead.load(Ordering::Acquire) {
        let out: Vec<Vec<u8>> = {
            let mut st = sh.st.lock().unwrap();
            match st.conns.get_mut(&cid) {
                Some(c) => c.out.drain(..).collect(),
                None => return,
            }
        };
        if out.is_empty() {
            wake.wait(Duration::from_millis(250));
            wake.reset();
            continue;
        }
        for line in out {
            if conn.write_all(&line, WRITE_TIMEOUT).is_err() {
                dead.store(true, Ordering::Release);
                return;
            }
        }
    }
}

fn conn_loop(sh: Arc<Shared>, mut conn: Box<dyn Connection>, cid: u64, dead: Arc<AtomicBool>) {
    let pid = conn.peer_pid().unwrap_or(0);
    let mut lines = proto::LineBuf::default();
    let mut buf = Vec::with_capacity(64 * 1024);
    let mut tokens = CONN_RATE;
    let mut last = std::time::Instant::now();
    let mut bad = 0u32;
    let mut hello = false;
    let opened = std::time::Instant::now();
    'outer: while !sh.stop.load(Ordering::Acquire) {
        if !hello && opened.elapsed() > HELLO_TIMEOUT {
            break;
        }
        if dead.load(Ordering::Acquire) {
            break;
        }
        // writes happen on the connection's writer thread, so this thread only ever reads
        buf.clear();
        match conn.read_some(&mut buf, Duration::from_millis(250), None) {
            Ok(ReadStatus::Data(_)) => lines.push(&buf),
            Ok(ReadStatus::Woken) => continue,
            Ok(ReadStatus::Timeout) => continue,
            Err(_) => break,
        }
        loop {
            let line = match lines.next_line() {
                Ok(Some(l)) => l,
                Ok(None) => break,
                Err(_) => break 'outer,
            };
            let mut msg = match proto::decode::<ClientMsg>(&line) {
                Ok(proto::Decoded::Msg(m)) => m,
                Ok(proto::Decoded::Unknown(_)) => continue,
                Err(_) => {
                    bad += 1;
                    if bad > MAX_BAD {
                        break 'outer;
                    }
                    continue;
                }
            };
            if matches!(msg, ClientMsg::State { .. } | ClientMsg::Meters { .. } | ClientMsg::Fp { .. }) {
                let now = std::time::Instant::now();
                tokens = (tokens + now.duration_since(last).as_secs_f64() * CONN_RATE).min(CONN_RATE * 2.0);
                last = now;
                if tokens < 1.0 {
                    continue; // far above what a plugin sends (its own limit is 1000 requests a second)
                }
                tokens -= 1.0;
            }
            if msg.validate().is_err() {
                bad += 1;
                if bad > MAX_BAD {
                    break 'outer;
                }
                continue;
            }
            match &msg {
                ClientMsg::Hello(h) => {
                    if h.v != proto::VERSION {
                        break 'outer;
                    }
                    hello = true;
                    continue;
                }
                _ if !hello => break 'outer,
                _ => {}
            }
            let ops = handle(&sh, cid, pid, msg);
            sh.apply(ops);
        }
    }
    // the plugin binary went away: every instance it carried is removed
    let mut ops = Vec::new();
    {
        let mut st = sh.st.lock().unwrap();
        st.conns.remove(&cid);
        let gone: Vec<String> = st.insts.iter().filter(|(_, i)| i.conn == cid).map(|(k, _)| k.clone()).collect();
        for id in gone {
            st.insts.remove(&id);
            sh.push(&mut st, Event::Removed(id.clone()));
            ops.push(MOp::Remove(id));
        }
    }
    sh.apply(ops);
}

/// Update the instance list for one message; returns the matcher work to do after the lock.
fn handle(sh: &Shared, cid: u64, pid: u32, msg: ClientMsg) -> Vec<MOp> {
    let mut ops = Vec::new();
    let now = crate::now_ms();
    let mut st = sh.st.lock().unwrap();
    let st = &mut *st;
    let mine = |st: &State, id: &str| st.insts.get(id).is_some_and(|i| i.conn == cid);
    match msg {
        ClientMsg::Hello(_) => {}
        ClientMsg::Instance(m) => {
            // an id change: rename in place (same connection, same instance)
            if let Some(prev) = m.prev.clone().filter(|p| *p != m.id && mine(st, p)) {
                if st.insts.contains_key(&m.id) {
                    let _ = sh.queue(st, cid, &HubMsg::Clash { id: m.id.clone() });
                    return ops;
                }
                let mut inst = st.insts.remove(&prev).unwrap();
                describe(&mut inst.info, &m, pid, now);
                st.insts.insert(m.id.clone(), inst);
                ops.push(MOp::Remove(prev.clone()));
                ops.push(MOp::Add(m.id.clone()));
                sh.push(st, Event::IdChanged { old: prev, new: m.id.clone() });
                return ops;
            }
            let mine_count = st.insts.values().filter(|i| i.conn == cid).count();
            match st.insts.get_mut(&m.id) {
                Some(i) if i.conn == cid => {
                    describe(&mut i.info, &m, pid, now);
                    sh.push(st, Event::DescriptionChanged(m.id.clone()));
                }
                Some(_) => {
                    // another plugin already has this id (a copied track in another process)
                    let _ = sh.queue(st, cid, &HubMsg::Clash { id: m.id.clone() });
                }
                None if mine_count >= MAX_INSTANCES_PER_CONN => {
                    // over the cap: ignored
                }
                None => {
                    let number = st.next_number;
                    st.next_number += 1;
                    let mut info = InstanceInfo {
                        id: m.id.clone(),
                        number,
                        serial: 0,
                        pid,
                        slug: String::new(),
                        name: String::new(),
                        version: String::new(),
                        api: String::new(),
                        host_track: None,
                        sample_rate: 0.0,
                        latency: 0,
                        bypass: None,
                        params: Vec::new(),
                        values: BTreeMap::new(),
                        pending: Vec::new(),
                        meters: BTreeMap::new(),
                        caps: Vec::new(),
                        inputs: Vec::new(),
                        routes: Vec::new(),
                        hub_data: None,
                        last_seen_ms: now,
                    };
                    describe(&mut info, &m, pid, now);
                    st.insts.insert(m.id.clone(), Inst { info, conn: cid });
                    ops.push(MOp::Add(m.id.clone()));
                    sh.push(st, Event::Added(m.id.clone()));
                }
            }
        }
        ClientMsg::Gone { id } => {
            if mine(st, &id) {
                st.insts.remove(&id);
                sh.push(st, Event::Removed(id.clone()));
                ops.push(MOp::Remove(id));
            }
        }
        ClientMsg::State { items } => {
            for it in items {
                let Some(i) = st.insts.get_mut(&it.id).filter(|i| i.conn == cid) else { continue };
                let mut params: Vec<String> = Vec::new();
                for (k, v) in it.values {
                    if i.info.params.iter().any(|p| p.id == k) && i.info.values.get(&k) != Some(&v) {
                        params.push(k.clone());
                        i.info.values.insert(k, v);
                    }
                }
                let pending_changed = i.info.pending != it.pending;
                i.info.pending = it.pending;
                i.info.last_seen_ms = now;
                if !params.is_empty() || pending_changed {
                    sh.push(st, Event::StateChanged { id: it.id, params });
                }
            }
        }
        ClientMsg::Meters { items } => {
            for it in items {
                if let Some(i) = st.insts.get_mut(&it.id).filter(|i| i.conn == cid) {
                    i.info.meters = it.m;
                    i.info.last_seen_ms = now;
                }
            }
        }
        ClientMsg::Fp { items } => {
            for it in items {
                if !mine(st, &it.id) {
                    continue;
                }
                let entries = it.b.iter().filter_map(|e| proto::parse_hex16(&e.1).map(|hash| Entry { seq: e.0, hash, len: e.2, flags: e.3 })).collect();
                ops.push(MOp::Feed(it.id, entries));
            }
        }
        ClientMsg::Pong { n } => sh.push(st, Event::Pong { n }),
        ClientMsg::Result(r) => {
            if mine(st, &r.id) {
                sh.push(st, Event::SetResult(r));
            }
        }
        ClientMsg::Snapshot(s) => {
            if mine(st, &s.id) {
                sh.push(st, Event::Snapshot(s));
            }
        }
        ClientMsg::Routes { id, routes } => {
            if let Some(i) = st.insts.get_mut(&id).filter(|i| i.conn == cid) {
                i.info.routes = routes;
                sh.push(st, Event::RoutesChanged(id));
            }
        }
        ClientMsg::Data { id, data } => {
            if let Some(i) = st.insts.get_mut(&id).filter(|i| i.conn == cid) {
                i.info.hub_data = data;
                sh.push(st, Event::DataChanged(id));
            }
        }
        ClientMsg::Ack { id, req, what, ok, error } => {
            if mine(st, &id) {
                sh.push(st, Event::Ack { id, req, what, ok, error });
            }
        }
    }
    ops
}

fn view_of(m: &Matcher) -> ChainView {
    let chains = m.chains();
    let locals = m
        .local_nodes()
        .into_iter()
        .filter_map(|n| chains.iter().enumerate().find_map(|(c, ch)| ch.nodes.iter().position(|x| *x == n).map(|p| Placement { node: n.clone(), chain: c, position: p })))
        .collect();
    ChainView { chains, locals }
}

fn describe(info: &mut InstanceInfo, m: &proto::InstanceMsg, pid: u32, now: u64) {
    info.id = m.id.clone();
    info.serial = m.serial;
    info.pid = pid;
    info.slug = m.slug.clone();
    info.name = m.name.clone();
    info.version = m.version.clone();
    info.api = m.api.clone();
    info.host_track = m.host_track.clone();
    info.sample_rate = m.sample_rate;
    info.latency = m.latency;
    info.bypass = m.bypass.clone();
    info.caps = m.caps.clone();
    info.inputs = m.inputs.clone();
    info.hub_data = m.hub_data.clone();
    if info.params != m.params {
        info.params = m.params.clone();
        info.values.retain(|k, _| m.params.iter().any(|p| &p.id == k));
    }
    info.last_seen_ms = now;
}
