//! The ij-link protocol: one JSON object per line, UTF-8, each with a `"t"` field naming the message.
//!
//! Version 1. Every line is at most [`MAX_LINE`] bytes including the newline; a peer that sends a
//! longer line is disconnected. Unknown message types are ignored (so a newer peer can add
//! messages); malformed lines are counted and dropped. Every id, name and number is checked with
//! the `validate` methods before anything acts on it. `docs/link.md` has an example of each message.
//!
//! ij-link carries control data only: instances, parameters, meters, state, routes and block hashes
//! for the chain matcher. Audio itself never goes over ij-link (that is ij-tap's job).
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Protocol version. A peer with another version is disconnected.
pub const VERSION: u32 = 1;
/// Longest line, newline included. Large enough for an `instance` or `data_set` carrying the
/// 64 KB hub data; every other message is built to stay under [`SOFT_LINE`].
pub const MAX_LINE: usize = 128 * 1024;
/// Size the senders aim for when batching (state, meters, fingerprints).
pub const SOFT_LINE: usize = 32 * 1024;
/// Largest hub data, in bytes once JSON-encoded (quotes, backslashes and control characters
/// escaped, without the surrounding quotes), so the largest allowed value always fits a line.
pub const MAX_HUB_DATA: usize = 64 * 1024;

/// The size [`MAX_HUB_DATA`] is checked against: the string's JSON-encoded length, without quotes.
pub fn hub_data_size(data: &str) -> usize {
    serde_json::to_string(data).map(|s| s.len() - 2).unwrap_or(usize::MAX)
}
/// Most values in one `set`.
pub const MAX_SET_VALUES: usize = 256;
/// Longest text value in a `set` (parsed by the plugin's own value parser).
pub const MAX_TEXT: usize = 64;
/// Most parameters an instance may declare.
pub const MAX_PARAMS: usize = 1024;
/// Most fingerprint entries per instance in one `fp` message.
pub const MAX_FP_ENTRIES: usize = 512;
/// Longest name / unit / display string kept from a peer (longer ones are cut).
pub const MAX_NAME: usize = 128;
/// Capability name for incoming routes.
pub const CAP_ROUTES: &str = "routes";
/// Capability name for an opaque state blob in snapshots.
pub const CAP_BLOB: &str = "blob";
/// Most routes in one list.
pub const MAX_ROUTES: usize = 64;
/// Longest tap code, route input key, band string.
pub const MAX_TAP: usize = 32;
/// Most routable inputs an instance may declare.
pub const MAX_INPUTS: usize = 16;
/// Largest opaque state blob, as JSON text.
pub const MAX_BLOB: usize = 32 * 1024;
/// Most named meters per instance.
pub const MAX_METERS: usize = 32;

// ---------- client -> hub ----------

/// Sent by a plugin binary (one connection per binary per process).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ClientMsg {
    /// first line on a connection
    Hello(Hello),
    /// one plugin instance: its description and parameter schema. Sent again when the
    /// description changes (latency, sample rate, format) and after an id change (with `prev`).
    Instance(InstanceMsg),
    /// an instance went away
    Gone { id: String },
    /// parameter values that changed since the last report, per instance
    State { items: Vec<StateItem> },
    /// meters, per instance
    Meters { items: Vec<MeterItem> },
    /// audio fingerprints (hashes only, never samples), per instance
    Fp { items: Vec<FpItem> },
    /// answer to `ping`
    Pong { n: u64 },
    /// answer to `set` and `restore`
    Result(SetResult),
    /// the instance's incoming routes: after any change, after `instance`, and in answer to `routes_get`
    Routes { id: String, routes: Vec<Route> },
    /// the hub data the instance keeps for the hub: in answer to `data_get` and after a change
    Data {
        id: String,
        #[serde(default)]
        data: Option<String>,
    },
    /// answer to `routes_set`, `routes_clear`, `data_set`, `data_clear`, `identify`, `reset_meters`
    Ack {
        id: String,
        #[serde(default)]
        req: u64,
        /// the message answered: "routes", "data", "identify", "reset_meters"
        what: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        error: String,
    },
    /// answer to `snapshot`
    Snapshot(SnapshotMsg),
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Hello {
    pub v: u32,
    pub pid: u32,
    /// library version of the client
    #[serde(default)]
    pub lib: String,
}

/// An input or detector of a destination plugin that a route can feed.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct RouteInput {
    /// short key used in routes: "sidechain"
    pub key: String,
    /// shown to the person: "Sidechain"
    pub name: String,
    /// most sources this input takes at once (absent: up to [`MAX_ROUTES`])
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_sources: Option<u32>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct InstanceMsg {
    /// 32 lowercase hex characters (a u128), saved with the project; the same id ij-tap uses
    pub id: String,
    /// 1-based number of the instance in its plugin binary, in this process (not saved)
    pub serial: u32,
    /// short plugin kind used in commands: "fet76", "peq1a"
    pub slug: String,
    /// "Topology FET-76"
    pub name: String,
    pub version: String,
    /// "VST3", "CLAP", "standalone" or "" before the host initialised the instance
    #[serde(default)]
    pub api: String,
    /// track name from the host; absent while hosts give plugins none (nih-plug has no way today)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_track: Option<String>,
    /// 0 before the host initialised the instance
    #[serde(default)]
    pub sample_rate: f32,
    /// latency reported to the host, samples
    #[serde(default)]
    pub latency: u32,
    /// id of the plugin's bypass parameter, when it has one
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bypass: Option<String>,
    pub params: Vec<ParamInfo>,
    /// what this instance can do beyond parameters: "routes", "blob"
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub caps: Vec<String>,
    /// routable inputs (only with the "routes" capability)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<RouteInput>,
    /// the id this instance announced before, when it changed its id (a duplicated track): the hub
    /// renames the instance in place instead of treating it as a new plugin
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev: Option<String>,
    /// the hub data saved in this instance (see `data_set`), returned verbatim
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hub_data: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ParamKind {
    Float,
    Int,
    Bool,
    Enum,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct ParamInfo {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub unit: String,
    pub kind: ParamKind,
    /// default as a normalised value (0..1)
    pub default: f32,
    /// default in real units
    #[serde(default)]
    pub default_v: f32,
    /// real-unit value at normalised 0 and 1
    pub min: f32,
    pub max: f32,
    /// number of steps for stepped parameters (a choice of N has N - 1 steps)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steps: Option<u32>,
    /// labels of a stepped parameter with at most 64 steps
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choices: Option<Vec<String>>,
    pub automatable: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub hidden: bool,
}
fn is_false(b: &bool) -> bool {
    !*b
}

/// One parameter's value: normalised, real units and the plugin's own display string.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct ParamValue {
    pub n: f32,
    pub v: f32,
    pub s: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct StateItem {
    pub id: String,
    /// true when `values` holds every parameter (after `instance` and in answer to `get`)
    #[serde(default, skip_serializing_if = "is_false")]
    pub full: bool,
    pub values: BTreeMap<String, ParamValue>,
    /// parameters whose current value came from the hub and has not reached the host yet
    #[serde(default)]
    pub pending: Vec<String>,
}

/// Named meter readings of one instance. Standard names: `in_peak_db`, `out_peak_db` (dBFS of the
/// last block, floor -100) and `gr_db` (gain reduction, positive dB, only for dynamics). Plugins may
/// add others; the hub shows unknown names as they are.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct MeterItem {
    pub id: String,
    pub m: BTreeMap<String, f32>,
}

/// One content-defined chunk of the input or output stream (see [`crate::fp`]):
/// (chunk number in this stream, hash as 16 lowercase hex characters, length in frames, flags).
/// Flags: bit 0 not silent, bit 1 output stream (clear: input stream), bit 2 cut at the maximum length.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct FpEntry(pub u64, pub String, pub u32, pub u8);

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct FpItem {
    pub id: String,
    pub b: Vec<FpEntry>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct SetResult {
    pub id: String,
    #[serde(default)]
    pub req: u64,
    /// per parameter: the value before and the value now in effect (after clamping and snapping)
    #[serde(default)]
    pub applied: BTreeMap<String, Applied>,
    /// parameter id -> reason ("unknown", "bad_value", "bad_text"), or "blob" -> reason
    #[serde(default)]
    pub refused: BTreeMap<String, String>,
    /// true when the plugin could not tell the host yet (editor closed): the value is in effect in
    /// the audio and saved with the project, and the host hears about it when the editor next opens
    #[serde(default, skip_serializing_if = "is_false")]
    pub pending: bool,
}

/// One parameter of a `set` reply: enough for the hub to build undo and history.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Applied {
    pub prev: ParamValue,
    pub now: ParamValue,
}

/// Everything needed to put an instance back: every parameter by id in real units, plus the
/// plugin's opaque blob when it has the "blob" capability.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct SnapshotMsg {
    pub id: String,
    #[serde(default)]
    pub req: u64,
    pub values: BTreeMap<String, f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob: Option<Value>,
}

/// One incoming audio route of a destination plugin: audio from tap `tap` of instance `source`
/// into the destination's input `input`. ij-link only carries and checks it; the destination stores
/// it in its own project state and the audio goes through ij-tap. Unknown extra fields are kept
/// as they are, so the route can grow without a protocol change.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Route {
    /// key of one of the destination's routable inputs
    pub input: String,
    /// instance id of the plugin that publishes the tap (32 lowercase hex)
    pub source: String,
    /// short tap code
    pub tap: String,
    /// band, opaque to ij-link; convention: {"lo_hz": 80, "hi_hz": 400}, applied by the destination
    /// to the key before detection
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub band: Value,
    /// 0..1: how far the destination scales its own reaction (1 = as its own controls say)
    pub amount: f64,
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub enabled: bool,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

fn yes() -> bool {
    true
}
fn is_true(b: &bool) -> bool {
    *b
}

fn short_printable(s: &str, max: usize) -> bool {
    !s.is_empty() && s.len() <= max && s.chars().all(|c| c.is_ascii_graphic() || c == ' ')
}

impl Route {
    pub fn validate(&self) -> Result<(), ProtoError> {
        let bad = |w: &str| Err(ProtoError::Invalid(w.to_string()));
        if !short_printable(&self.input, MAX_TAP) {
            return bad("route input");
        }
        if !valid_instance_id(&self.source) {
            return bad("route source");
        }
        if !short_printable(&self.tap, MAX_TAP) {
            return bad("route tap");
        }
        if !(self.amount.is_finite() && (0.0..=1.0).contains(&self.amount)) {
            return bad("route amount (0 to 1)");
        }
        if serde_json::to_vec(&self.band).map(|v| v.len()).unwrap_or(usize::MAX) > 512 {
            return bad("route band");
        }
        // extra fields pass through, but not without limit
        if self.extra.len() > 16 || serde_json::to_vec(&self.extra).map(|v| v.len()).unwrap_or(usize::MAX) > 2048 {
            return bad("route extra fields");
        }
        Ok(())
    }
}

/// Check a whole route list, and (when `inputs` is given) that every route names one of them.
pub fn validate_routes(routes: &[Route], inputs: Option<&[RouteInput]>) -> Result<(), ProtoError> {
    if routes.len() > MAX_ROUTES {
        return Err(ProtoError::Invalid("too many routes".into()));
    }
    let mut ids = std::collections::BTreeSet::new();
    for r in routes {
        r.validate()?;
        // a row is identified by (destination, input, source, tap)
        if !ids.insert((r.input.as_str(), r.source.as_str(), r.tap.as_str())) {
            return Err(ProtoError::Invalid("the same route twice".into()));
        }
        if let Some(inputs) = inputs {
            let Some(inp) = inputs.iter().find(|i| i.key == r.input) else {
                return Err(ProtoError::Invalid(format!("unknown route input \"{}\"", clip_text(&r.input, MAX_TAP))));
            };
            let used = routes.iter().filter(|x| x.input == r.input).count();
            if inp.max_sources.is_some_and(|m| used > m as usize) {
                return Err(ProtoError::Invalid(format!("input \"{}\" takes at most {} source(s)", inp.key, inp.max_sources.unwrap())));
            }
        }
    }
    Ok(())
}

// ---------- hub -> client ----------

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum HubMsg {
    /// first line from the hub
    Welcome { v: u32, app: String, version: String },
    Ping { n: u64 },
    /// ask for the full state of one instance
    Get { id: String },
    /// change parameters of one instance; several values are one gesture
    Set {
        id: String,
        #[serde(default)]
        req: u64,
        values: BTreeMap<String, SetValue>,
        /// what the change is, for the plugin's own undo or history (optional)
        #[serde(default, skip_serializing_if = "String::is_empty")]
        label: String,
    },
    /// make the instance's editor show a short "linked" mark
    Identify { id: String },
    /// another instance already uses this id: pick a new one
    Clash { id: String },
    /// ask for a snapshot (all parameters in real units, plus the blob)
    Snapshot {
        id: String,
        #[serde(default)]
        req: u64,
    },
    /// put a snapshot back: the values go through the same path as `set`
    Restore {
        id: String,
        #[serde(default)]
        req: u64,
        values: BTreeMap<String, f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        blob: Option<Value>,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        label: String,
    },
    /// replace the full list of incoming routes of a destination instance
    RoutesSet {
        id: String,
        #[serde(default)]
        req: u64,
        routes: Vec<Route>,
    },
    /// remove every incoming route of a destination instance
    RoutesClear {
        id: String,
        #[serde(default)]
        req: u64,
    },
    /// ask for the instance's incoming routes
    RoutesGet { id: String },
    /// store the hub's own data in the instance (saved with the project, never interpreted)
    DataSet {
        id: String,
        #[serde(default)]
        req: u64,
        data: String,
    },
    DataGet { id: String },
    DataClear {
        id: String,
        #[serde(default)]
        req: u64,
    },
    /// restart the instance's peak hold and averages
    ResetMeters {
        id: String,
        #[serde(default)]
        req: u64,
    },
}

impl HubMsg {
    /// The instance and request number a message is about (for a "busy" answer).
    pub fn target(&self) -> Option<(String, u64)> {
        match self {
            HubMsg::Welcome { .. } | HubMsg::Ping { .. } => None,
            HubMsg::Get { id } | HubMsg::Identify { id } | HubMsg::Clash { id } | HubMsg::RoutesGet { id } | HubMsg::DataGet { id } => {
                Some((id.clone(), 0))
            }
            HubMsg::Set { id, req, .. }
            | HubMsg::Snapshot { id, req }
            | HubMsg::Restore { id, req, .. }
            | HubMsg::RoutesSet { id, req, .. }
            | HubMsg::RoutesClear { id, req }
            | HubMsg::DataSet { id, req, .. }
            | HubMsg::DataClear { id, req }
            | HubMsg::ResetMeters { id, req } => Some((id.clone(), *req)),
        }
    }
}

/// A value in a `set`: a number is a real-unit value, `{"n": x}` a normalised one, a string is
/// parsed by the plugin's own value parser ("4:1", "2.5 kHz"). Everything is clamped.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(untagged)]
pub enum SetValue {
    Plain(f64),
    Norm { n: f64 },
    Text(String),
}

// ---------- checks ----------

#[derive(Debug, Clone, PartialEq)]
pub enum ProtoError {
    TooLong,
    NotUtf8,
    Malformed(String),
    Invalid(String),
}
impl std::fmt::Display for ProtoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProtoError::TooLong => write!(f, "line longer than {MAX_LINE} bytes"),
            ProtoError::NotUtf8 => write!(f, "line is not UTF-8"),
            ProtoError::Malformed(e) => write!(f, "malformed message: {e}"),
            ProtoError::Invalid(e) => write!(f, "invalid message: {e}"),
        }
    }
}
impl std::error::Error for ProtoError {}

/// 32 lowercase hex characters (a u128 written without dashes; the same form ij-tap uses).
pub fn valid_instance_id(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The id as a number.
pub fn parse_instance_id(s: &str) -> Option<u128> {
    if valid_instance_id(s) {
        u128::from_str_radix(s, 16).ok()
    } else {
        None
    }
}

/// A number as an id.
pub fn format_instance_id(id: u128) -> String {
    format!("{id:032x}")
}

/// 1 to 64 characters of `A-Z a-z 0-9 _ - .`
pub fn valid_param_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
}

/// 1 to 32 characters of `a-z 0-9 _ -`
pub fn valid_slug(s: &str) -> bool {
    !s.is_empty() && s.len() <= 32 && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Cut to `max` bytes on a character boundary and drop control characters.
pub fn clip_text(s: &str, max: usize) -> String {
    let mut out = String::with_capacity(s.len().min(max));
    for c in s.chars().filter(|c| !c.is_control()) {
        if out.len() + c.len_utf8() > max {
            break;
        }
        out.push(c);
    }
    out
}

pub fn hex16(v: u64) -> String {
    format!("{v:016x}")
}

pub fn parse_hex16(s: &str) -> Option<u64> {
    if s.len() != 16 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u64::from_str_radix(s, 16).ok()
}

fn finite(x: f32) -> bool {
    x.is_finite()
}

fn blob_ok(b: &Option<Value>) -> bool {
    b.as_ref().is_none_or(|v| serde_json::to_vec(v).map(|x| x.len()).unwrap_or(usize::MAX) <= MAX_BLOB)
}

impl ParamValue {
    fn tidy(&mut self) -> bool {
        self.s = clip_text(&self.s, MAX_NAME);
        finite(self.n) && finite(self.v)
    }
}

impl ClientMsg {
    /// Check ids and numbers and cut long strings. Called by the hub on every message.
    pub fn validate(&mut self) -> Result<(), ProtoError> {
        let bad = |w: &str| Err(ProtoError::Invalid(w.to_string()));
        match self {
            ClientMsg::Hello(h) => {
                h.lib = clip_text(&h.lib, 32);
            }
            ClientMsg::Instance(i) => {
                if !valid_instance_id(&i.id) || i.prev.as_deref().is_some_and(|p| !valid_instance_id(p)) {
                    return bad("instance id");
                }
                if !valid_slug(&i.slug) {
                    return bad("slug");
                }
                if i.params.len() > MAX_PARAMS || i.inputs.len() > MAX_INPUTS || i.caps.len() > 8 {
                    return bad("too many entries");
                }
                if !finite(i.sample_rate) || i.sample_rate < 0.0 {
                    return bad("sample rate");
                }
                i.name = clip_text(&i.name, MAX_NAME);
                i.version = clip_text(&i.version, 32);
                i.api = clip_text(&i.api, 16);
                i.host_track = i.host_track.as_deref().map(|t| clip_text(t, MAX_NAME));
                for c in &mut i.caps {
                    *c = clip_text(c, 16);
                }
                for inp in &mut i.inputs {
                    if !short_printable(&inp.key, MAX_TAP) {
                        return bad("route input key");
                    }
                    inp.name = clip_text(&inp.name, MAX_NAME);
                }
                let mut seen = std::collections::BTreeSet::new();
                for p in &mut i.params {
                    if !valid_param_id(&p.id) || !seen.insert(p.id.clone()) {
                        return bad("parameter id");
                    }
                    if !(finite(p.default) && finite(p.default_v) && finite(p.min) && finite(p.max)) {
                        return bad("parameter range");
                    }
                    p.default = p.default.clamp(0.0, 1.0);
                    p.name = clip_text(&p.name, MAX_NAME);
                    p.unit = clip_text(&p.unit, 32);
                    if let Some(c) = &mut p.choices {
                        if c.len() > 65 {
                            return bad("too many choices");
                        }
                        for s in c.iter_mut() {
                            *s = clip_text(s, MAX_NAME);
                        }
                    }
                }
                if i.bypass.as_deref().is_some_and(|b| !seen.contains(b)) {
                    return bad("bypass parameter");
                }
                if i.hub_data.as_ref().is_some_and(|d| hub_data_size(d) > MAX_HUB_DATA) {
                    return bad("hub data too large");
                }
            }
            ClientMsg::Gone { id } => {
                if !valid_instance_id(id) {
                    return bad("instance id");
                }
            }
            ClientMsg::State { items } => {
                for it in items {
                    if !valid_instance_id(&it.id) || it.values.len() > MAX_PARAMS || it.pending.len() > MAX_PARAMS {
                        return bad("state item");
                    }
                    for (k, v) in it.values.iter_mut() {
                        if !valid_param_id(k) || !v.tidy() {
                            return bad("state value");
                        }
                    }
                    if !it.pending.iter().all(|p| valid_param_id(p)) {
                        return bad("pending id");
                    }
                }
            }
            ClientMsg::Meters { items } => {
                for it in items {
                    if !valid_instance_id(&it.id) || it.m.len() > MAX_METERS {
                        return bad("meter item");
                    }
                    if !it.m.iter().all(|(k, v)| valid_param_id(k) && finite(*v)) {
                        return bad("meter value");
                    }
                }
            }
            ClientMsg::Fp { items } => {
                for it in items {
                    if !valid_instance_id(&it.id) || it.b.len() > MAX_FP_ENTRIES {
                        return bad("fp item");
                    }
                    if !it.b.iter().all(|e| parse_hex16(&e.1).is_some() && e.2 >= 1 && e.2 <= crate::fp::MAX_CHUNK) {
                        return bad("fp hash");
                    }
                }
            }
            ClientMsg::Pong { .. } => {}
            ClientMsg::Result(r) => {
                if !valid_instance_id(&r.id) {
                    return bad("result id");
                }
                for (k, v) in r.applied.iter_mut() {
                    if !valid_param_id(k) || !(v.prev.tidy() && v.now.tidy()) {
                        return bad("result value");
                    }
                }
                for (k, v) in r.refused.iter_mut() {
                    if !valid_param_id(k) {
                        return bad("result id");
                    }
                    *v = clip_text(v, 64);
                }
            }
            ClientMsg::Routes { id, routes } => {
                if !valid_instance_id(id) {
                    return bad("routes id");
                }
                validate_routes(routes, None)?;
            }
            ClientMsg::Ack { id, what, error, .. } => {
                if !valid_instance_id(id) {
                    return bad("ack id");
                }
                *what = clip_text(what, 16);
                *error = clip_text(error, 200);
            }
            ClientMsg::Data { id, data } => {
                if !valid_instance_id(id) || data.as_ref().is_some_and(|d| hub_data_size(d) > MAX_HUB_DATA) {
                    return bad("data");
                }
            }
            ClientMsg::Snapshot(s) => {
                if !valid_instance_id(&s.id) || s.values.len() > MAX_PARAMS || !blob_ok(&s.blob) {
                    return bad("snapshot");
                }
                if !s.values.iter().all(|(k, v)| valid_param_id(k) && v.is_finite()) {
                    return bad("snapshot value");
                }
            }
        }
        Ok(())
    }
}

impl HubMsg {
    /// Check ids, counts and numbers. Called by the plugin on every message before acting on it.
    pub fn validate(&mut self) -> Result<(), ProtoError> {
        let bad = |w: &str| Err(ProtoError::Invalid(w.to_string()));
        match self {
            HubMsg::Welcome { app, version, .. } => {
                *app = clip_text(app, MAX_NAME);
                *version = clip_text(version, 32);
            }
            HubMsg::Ping { .. } => {}
            HubMsg::Get { id }
            | HubMsg::Identify { id }
            | HubMsg::Clash { id }
            | HubMsg::RoutesGet { id }
            | HubMsg::RoutesClear { id, .. }
            | HubMsg::DataGet { id }
            | HubMsg::DataClear { id, .. }
            | HubMsg::ResetMeters { id, .. }
            | HubMsg::Snapshot { id, .. } => {
                if !valid_instance_id(id) {
                    return bad("instance id");
                }
            }
            HubMsg::DataSet { id, data, .. } => {
                if !valid_instance_id(id) {
                    return bad("instance id");
                }
                if hub_data_size(data) > MAX_HUB_DATA {
                    return Err(ProtoError::Invalid(format!("hub data is {} bytes encoded, the limit is {MAX_HUB_DATA}", hub_data_size(data))));
                }
            }
            HubMsg::Set { id, values, label, .. } => {
                if !valid_instance_id(id) {
                    return bad("instance id");
                }
                if values.is_empty() || values.len() > MAX_SET_VALUES {
                    return bad("value count");
                }
                *label = clip_text(label, MAX_NAME);
                for (k, v) in values.iter() {
                    if !valid_param_id(k) {
                        return bad("parameter id");
                    }
                    match v {
                        SetValue::Plain(x) | SetValue::Norm { n: x } if !x.is_finite() => return bad("value"),
                        SetValue::Text(s) if s.len() > MAX_TEXT => return bad("text value"),
                        _ => {}
                    }
                }
            }
            HubMsg::Restore { id, values, blob, label, .. } => {
                if !valid_instance_id(id) {
                    return bad("instance id");
                }
                if values.len() > MAX_PARAMS || !blob_ok(blob) {
                    return bad("restore size");
                }
                *label = clip_text(label, MAX_NAME);
                if !values.iter().all(|(k, v)| valid_param_id(k) && v.is_finite()) {
                    return bad("restore value");
                }
            }
            HubMsg::RoutesSet { id, routes, .. } => {
                if !valid_instance_id(id) {
                    return bad("instance id");
                }
                validate_routes(routes, None)?;
            }
        }
        Ok(())
    }
}

// ---------- lines ----------

/// One message as a line (with the newline). Fails when it would be longer than [`MAX_LINE`].
pub fn encode<T: Serialize>(msg: &T) -> Result<Vec<u8>, ProtoError> {
    let mut v = serde_json::to_vec(msg).map_err(|e| ProtoError::Malformed(e.to_string()))?;
    v.push(b'\n');
    if v.len() > MAX_LINE {
        return Err(ProtoError::TooLong);
    }
    Ok(v)
}

/// What a line held.
#[derive(Debug, Clone, PartialEq)]
pub enum Decoded<T> {
    Msg(T),
    /// a well-formed message of a type this side does not know (ignored)
    Unknown(String),
}

const KNOWN: [&str; 26] = [
    "hello", "instance", "gone", "state", "meters", "fp", "pong", "result", "routes", "data", "ack", "snapshot", "welcome", "ping",
    "get", "set", "identify", "clash", "restore", "routes_set", "routes_clear", "routes_get", "data_set", "data_get", "data_clear",
    "reset_meters",
];

/// Parse one line (without or with its newline). Does not validate: call `validate` next.
pub fn decode<T: DeserializeOwned>(line: &[u8]) -> Result<Decoded<T>, ProtoError> {
    if line.len() > MAX_LINE {
        return Err(ProtoError::TooLong);
    }
    let text = std::str::from_utf8(line).map_err(|_| ProtoError::NotUtf8)?.trim_end_matches(['\n', '\r']);
    match serde_json::from_str::<T>(text) {
        Ok(m) => Ok(Decoded::Msg(m)),
        Err(e) => {
            // a well-formed object whose "t" this side does not know is not an error
            if let Ok(Value::Object(o)) = serde_json::from_str::<Value>(text) {
                if let Some(Value::String(t)) = o.get("t") {
                    if !KNOWN.contains(&t.as_str()) {
                        return Ok(Decoded::Unknown(clip_text(t, 32)));
                    }
                }
            }
            Err(ProtoError::Malformed(clip_text(&e.to_string(), 200)))
        }
    }
}

/// Splits a byte stream into lines, refusing any line longer than [`MAX_LINE`].
#[derive(Default)]
pub struct LineBuf {
    buf: Vec<u8>,
    start: usize,
}

impl LineBuf {
    pub fn push(&mut self, data: &[u8]) {
        if self.start > 0 && self.start == self.buf.len() {
            self.buf.clear();
            self.start = 0;
        }
        self.buf.extend_from_slice(data);
    }

    /// The next complete line without its newline, `None` when more bytes are needed, or
    /// `TooLong` when the pending line has passed the limit (the connection should be dropped).
    pub fn next_line(&mut self) -> Result<Option<Vec<u8>>, ProtoError> {
        let pending = &self.buf[self.start..];
        match pending.iter().position(|b| *b == b'\n') {
            Some(i) => {
                if i + 1 > MAX_LINE {
                    return Err(ProtoError::TooLong);
                }
                let line = pending[..i].to_vec();
                self.start += i + 1;
                if self.start > 64 * 1024 {
                    self.buf.drain(..self.start);
                    self.start = 0;
                }
                Ok(Some(line))
            }
            None if pending.len() >= MAX_LINE => Err(ProtoError::TooLong),
            None => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id() -> String {
        "0123456789abcdef0123456789abcdef".to_string()
    }

    fn round<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(m: &T) {
        let line = encode(m).unwrap();
        assert_eq!(*line.last().unwrap(), b'\n');
        match decode::<T>(&line).unwrap() {
            Decoded::Msg(back) => assert_eq!(&back, m),
            other => panic!("{other:?}"),
        }
    }

    fn route(input: &str) -> Route {
        Route {
            input: input.into(),
            source: id(),
            tap: "post".into(),
            band: serde_json::json!({"lo": 80, "hi": 400}),
            amount: 0.5,
            enabled: true,
            extra: [("future".to_string(), serde_json::json!([1, 2]))].into(),
        }
    }

    #[test]
    fn every_message_round_trips() {
        let p = ParamInfo {
            id: "ratio".into(),
            name: "Ratio".into(),
            unit: String::new(),
            kind: ParamKind::Enum,
            default: 0.0,
            default_v: 0.0,
            min: 0.0,
            max: 5.0,
            steps: Some(5),
            choices: Some(vec!["4".into(), "8".into(), "12".into(), "20".into(), "All".into(), "Off".into()]),
            automatable: true,
            hidden: false,
        };
        let v = ParamValue { n: 0.5, v: 5.0, s: "5.0".into() };
        let msgs = vec![
            ClientMsg::Hello(Hello { v: VERSION, pid: 42, lib: "0.2.0".into() }),
            ClientMsg::Instance(InstanceMsg {
                id: id(),
                serial: 1,
                slug: "fet76".into(),
                name: "Topology FET-76".into(),
                version: "0.2.0".into(),
                api: "VST3".into(),
                host_track: None,
                sample_rate: 48000.0,
                latency: 48,
                bypass: None,
                params: vec![p],
                caps: vec![CAP_ROUTES.into()],
                inputs: vec![RouteInput { key: "sidechain".into(), name: "Sidechain".into(), max_sources: Some(1) }],
                prev: Some("ffffffffffffffffffffffffffffffff".into()),
                hub_data: Some(r#"{"role":"vocal"}"#.into()),
            }),
            ClientMsg::Gone { id: id() },
            ClientMsg::State {
                items: vec![StateItem { id: id(), full: true, values: [("input".to_string(), v.clone())].into(), pending: vec!["input".into()] }],
            },
            ClientMsg::Meters { items: vec![MeterItem { id: id(), m: [("out_peak_db".to_string(), -12.5), ("gr_db".to_string(), 3.0)].into() }] },
            ClientMsg::Fp { items: vec![FpItem { id: id(), b: vec![FpEntry(7, hex16(u64::MAX), 1024, 3)] }] },
            ClientMsg::Pong { n: 9 },
            ClientMsg::Result(SetResult { id: id(), req: 3, applied: [("input".to_string(), Applied { prev: v.clone(), now: v.clone() })].into(), refused: [("x".to_string(), "unknown".to_string())].into(), pending: true }),
            ClientMsg::Routes { id: id(), routes: vec![route("sidechain")] },
            ClientMsg::Ack { id: id(), req: 4, what: "routes".into(), ok: false, error: "this plugin takes no routes".into() },
            ClientMsg::Data { id: id(), data: Some("x".into()) },
            ClientMsg::Snapshot(SnapshotMsg { id: id(), req: 2, values: [("input".to_string(), 5.0)].into(), blob: Some(serde_json::json!({"x": 1})) }),
        ];
        for m in &msgs {
            round(m);
        }
        let hub = vec![
            HubMsg::Welcome { v: VERSION, app: "IronJaw Cohort".into(), version: "2.0.0".into() },
            HubMsg::Ping { n: 1 },
            HubMsg::Get { id: id() },
            HubMsg::Set {
                id: id(),
                req: 5,
                values: [
                    ("input".to_string(), SetValue::Plain(7.5)),
                    ("mix".to_string(), SetValue::Norm { n: 0.25 }),
                    ("ratio".to_string(), SetValue::Text("8".into())),
                ]
                .into(),
                label: String::new(),
            },
            HubMsg::Identify { id: id() },
            HubMsg::Clash { id: id() },
            HubMsg::Snapshot { id: id(), req: 1 },
            HubMsg::Restore { id: id(), req: 2, values: [("input".to_string(), 4.0)].into(), blob: None, label: "Checkpoint A".into() },
            HubMsg::RoutesSet { id: id(), req: 3, routes: vec![route("sidechain")] },
            HubMsg::RoutesClear { id: id(), req: 4 },
            HubMsg::RoutesGet { id: id() },
            HubMsg::DataSet { id: id(), req: 6, data: r#"{"name":"Lead vox"}"#.into() },
            HubMsg::DataGet { id: id() },
            HubMsg::DataClear { id: id(), req: 7 },
            HubMsg::ResetMeters { id: id(), req: 8 },
        ];
        for m in &hub {
            round(m);
        }
        // the wire form of a set is what docs/link.md shows
        let line = String::from_utf8(encode(&hub[3]).unwrap()).unwrap();
        assert_eq!(line, format!("{{\"t\":\"set\",\"id\":\"{}\",\"req\":5,\"values\":{{\"input\":7.5,\"mix\":{{\"n\":0.25}},\"ratio\":\"8\"}}}}\n", id()));
        // a route keeps fields it does not know
        let r: Route = serde_json::from_str(&format!(r#"{{"input":"sidechain","source":"{}","tap":"pre","amount":1,"curve":"log"}}"#, id())).unwrap();
        assert_eq!(r.extra.get("curve"), Some(&serde_json::json!("log")));
        assert!(serde_json::to_string(&r).unwrap().contains("\"curve\":\"log\""));
    }

    #[test]
    fn instance_ids_are_u128_hex() {
        let n: u128 = 0x0123_4567_89ab_cdef_0011_2233_4455_6677;
        assert_eq!(format_instance_id(n), "0123456789abcdef0011223344556677");
        assert_eq!(parse_instance_id(&format_instance_id(n)), Some(n));
        assert_eq!(format_instance_id(1).len(), 32);
        assert_eq!(parse_instance_id("0123456789ABCDEF0011223344556677"), None);
        assert_eq!(parse_instance_id("01234567-89ab-cdef-0011-223344556677"), None);
    }

    #[test]
    fn malformed_and_unknown_input_is_classified() {
        assert!(matches!(decode::<HubMsg>(b"{\"t\":\"ping\""), Err(ProtoError::Malformed(_))));
        assert!(matches!(decode::<HubMsg>(b"not json"), Err(ProtoError::Malformed(_))));
        assert!(matches!(decode::<HubMsg>(b"[1,2]"), Err(ProtoError::Malformed(_))));
        assert!(matches!(decode::<HubMsg>(&[0xff, 0xfe]), Err(ProtoError::NotUtf8)));
        // a known type with wrong fields is malformed, not unknown
        assert!(matches!(decode::<HubMsg>(b"{\"t\":\"set\",\"id\":5}"), Err(ProtoError::Malformed(_))));
        // a type from a newer peer is ignored
        assert_eq!(decode::<HubMsg>(b"{\"t\":\"rename\",\"x\":1}").unwrap(), Decoded::Unknown("rename".into()));
        // nothing like a command exists: it is just an unknown message
        assert_eq!(decode::<ClientMsg>(b"{\"t\":\"run\",\"cmd\":\"calc.exe\"}").unwrap(), Decoded::Unknown("run".into()));
        let long = vec![b' '; MAX_LINE + 1];
        assert_eq!(decode::<HubMsg>(&long), Err(ProtoError::TooLong));
    }

    #[test]
    fn validation_refuses_bad_ids_values_and_routes() {
        let one = |k: &str, v: SetValue| -> BTreeMap<String, SetValue> { [(k.to_string(), v)].into() };
        let set = |id: String, values| HubMsg::Set { id, req: 0, values, label: String::new() };
        assert!(set("../../etc".into(), one("a", SetValue::Plain(1.0))).validate().is_err());
        assert!(set(id(), one("bad id!", SetValue::Plain(1.0))).validate().is_err());
        assert!(set(id(), one("a", SetValue::Plain(f64::NAN))).validate().is_err());
        assert!(set(id(), one("a", SetValue::Text("x".repeat(65)))).validate().is_err());
        assert!(set(id(), BTreeMap::new()).validate().is_err());
        let many: BTreeMap<String, SetValue> = (0..=MAX_SET_VALUES).map(|i| (format!("p{i}"), SetValue::Plain(0.0))).collect();
        assert!(set(id(), many).validate().is_err());
        assert!(HubMsg::Identify { id: id().to_uppercase() }.validate().is_err());
        let line = format!("{{\"t\":\"set\",\"id\":\"{}\",\"values\":{{\"a\":1e999}}}}", id());
        match decode::<HubMsg>(line.as_bytes()) {
            Err(_) => {}
            Ok(Decoded::Msg(mut m)) => assert!(m.validate().is_err()),
            Ok(other) => panic!("{other:?}"),
        }

        // routes
        let rs = |routes| HubMsg::RoutesSet { id: id(), req: 0, routes };
        assert!(rs(vec![route("sidechain")]).validate().is_ok());
        let mut r = route("sidechain");
        r.source = "not-hex".into();
        assert!(rs(vec![r]).validate().is_err());
        let mut r = route("sidechain");
        r.tap = "x".repeat(33);
        assert!(rs(vec![r]).validate().is_err());
        let mut r = route("sidechain");
        r.tap = "tab\there".into();
        assert!(rs(vec![r]).validate().is_err());
        let mut r = route("sidechain");
        r.amount = f64::INFINITY;
        assert!(rs(vec![r]).validate().is_err());
        assert!(rs(vec![route(""); 1]).validate().is_err());
        assert!(rs(vec![route("sidechain"); MAX_ROUTES + 1]).validate().is_err());
        let inputs = [RouteInput { key: "sidechain".into(), name: "Sidechain".into(), max_sources: Some(1) }];
        assert!(validate_routes(&[route("sidechain")], Some(&inputs)).is_ok());
        assert!(validate_routes(&[route("detector2")], Some(&inputs)).is_err());
        // one input may have several sources, unless it says otherwise; the same row twice is refused
        let mut second = route("sidechain");
        second.source = "ffffffffffffffffffffffffffffffff".into();
        assert!(validate_routes(&[route("sidechain"), second.clone()], None).is_ok());
        assert!(validate_routes(&[route("sidechain"), second], Some(&inputs)).is_err(), "max_sources 1");
        assert!(validate_routes(&[route("sidechain"), route("sidechain")], None).is_err());
        let mut r = route("sidechain");
        r.amount = 1.5;
        assert!(rs(vec![r]).validate().is_err());
        let r: Route = serde_json::from_str(&format!(r#"{{"input":"sidechain","source":"{}","tap":"pre","amount":1}}"#, id())).unwrap();
        assert!(r.enabled, "enabled defaults to true");
        // hub data
        assert!(HubMsg::DataSet { id: id(), req: 0, data: "x".repeat(MAX_HUB_DATA) }.validate().is_ok());
        let err = HubMsg::DataSet { id: id(), req: 0, data: "x".repeat(MAX_HUB_DATA + 1) }.validate().unwrap_err();
        assert!(err.to_string().contains("limit"), "{err}");
        let big = HubMsg::DataSet { id: id(), req: 0, data: "é".repeat(MAX_HUB_DATA / 2) };
        // the cap is on the encoded size: the worst cases (quotes double, control characters grow
        // sixfold) are refused past the cap and always fit a line up to it
        for (ch, grow) in [("\"", 2), ("", 6), ("\\", 2), ("x", 1)] {
            let fits = ch.repeat(MAX_HUB_DATA / grow);
            assert_eq!(hub_data_size(&fits), MAX_HUB_DATA / grow * grow);
            let m = HubMsg::DataSet { id: id(), req: 0, data: fits.clone() };
            assert!(m.clone().validate().is_ok());
            assert!(encode(&m).is_ok(), "{ch:?} at the cap must fit a line");
            assert!(encode(&ClientMsg::Data { id: id(), data: Some(fits) }).is_ok());
            let over = ch.repeat(MAX_HUB_DATA / grow + 1);
            assert!(HubMsg::DataSet { id: id(), req: 0, data: over }.validate().is_err(), "{ch:?}");
        }
        assert!(encode(&big).is_ok(), "the largest hub data fits in a line");

        let mut c = ClientMsg::Fp { items: vec![FpItem { id: id(), b: vec![FpEntry(0, "zz".into(), 10, 0)] }] };
        assert!(c.validate().is_err());
        let inst = |slug: &str, name: String| {
            ClientMsg::Instance(InstanceMsg {
                id: id(),
                serial: 1,
                slug: slug.into(),
                name,
                version: "1".into(),
                api: String::new(),
                host_track: None,
                sample_rate: 0.0,
                latency: 0,
                bypass: None,
                params: vec![],
                caps: vec![],
                inputs: vec![],
                prev: None,
                hub_data: None,
            })
        };
        assert!(inst("Fet 76", "x".into()).validate().is_err());
        let mut c = inst("fet76", "x".into());
        if let ClientMsg::Instance(i) = &mut c {
            i.bypass = Some("missing".into());
        }
        assert!(c.validate().is_err());
        // long names are cut, control characters dropped
        let mut c = inst("fet76", format!("a\u{7}{}", "é".repeat(200)));
        c.validate().unwrap();
        let ClientMsg::Instance(i) = c else { panic!() };
        assert!(i.name.len() <= MAX_NAME && i.name.starts_with("aé"));
    }

    #[test]
    fn lines_are_split_and_capped() {
        let mut b = LineBuf::default();
        b.push(b"{\"a\":1}\n{\"b\"");
        assert_eq!(b.next_line().unwrap().unwrap(), b"{\"a\":1}");
        assert_eq!(b.next_line().unwrap(), None);
        b.push(b":2}\n");
        assert_eq!(b.next_line().unwrap().unwrap(), b"{\"b\":2}");
        assert_eq!(b.next_line().unwrap(), None);
        let mut b = LineBuf::default();
        b.push(&vec![b'x'; MAX_LINE]);
        assert_eq!(b.next_line(), Err(ProtoError::TooLong));
        let mut b = LineBuf::default();
        let mut l = vec![b'x'; MAX_LINE - 1];
        l.push(b'\n');
        b.push(&l);
        assert_eq!(b.next_line().unwrap().unwrap().len(), MAX_LINE - 1);
    }

    #[test]
    fn hex_and_ids() {
        assert_eq!(parse_hex16(&hex16(0xdead_beef_0123_4567)), Some(0xdead_beef_0123_4567));
        assert_eq!(parse_hex16("123"), None);
        assert_eq!(parse_hex16("+123456789abcdef"), None);
        assert!(valid_instance_id(&crate::new_uuid()));
        assert_ne!(crate::new_uuid(), crate::new_uuid());
        assert!(valid_param_id("lf_boost") && !valid_param_id("") && !valid_param_id("a b"));
    }
}
