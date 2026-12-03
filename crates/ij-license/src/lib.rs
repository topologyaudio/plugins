//! ij-license: reads and verifies the per-user Topology licence file. Verify only: nothing here
//! signs anything, and nothing here touches the network.
//!
//! The free Topology plugins never call this. Premium plugins use it for a conventional lock
//! screen (`ij_ui::lock`). The lock is there for honest users: the code is GPL, so there are no
//! anti-tamper tricks and no obfuscation.
//!
//! # Policy for plugins
//! An unlicensed premium plugin still loads its saved state and keeps processing audio, so old
//! projects never break. Only the editor is covered. Do not mute, add noise or time out. And
//! never call into this crate from the audio thread: ask from the editor. `load(product)` is
//! cheap and never touches the disk itself: the file is read on a short-lived background thread
//! (the first time, then at most every 30 seconds), and until the first read has finished it
//! answers `Checking`. It does take a lock for a moment and allocates.
//!
//! # The licence (format 2, docs/licensing.md has the full rules)
//! `%APPDATA%\IronJaw\license.json` holds `{ "v": 2, "tokens": ["<token>", ...] }`, written by
//! the Topology Launcher. Each token is `base64url(payload) + "." + base64url(ed25519 signature)`,
//! the signature being over the first part exactly as written. A payload says which products it
//! unlocks and until when, who vouched for it (`src`: "patreon" today; a shop or a one-time
//! purchase later) and an opaque account id:
//!
//! ```json
//! { "v": 2, "typ": "topology.license", "kid": "2026a", "src": "patreon", "sub": "patreon:0123456789abcdef01234567",
//!   "iat": 1800000000, "ent": [ { "p": "pulsar", "exp": 1803024000 }, { "p": "keyslice", "exp": 1803024000 } ] }
//! ```
//!
//! A plugin asks about its own product id (`products::PULSAR`, ...). The server decides which
//! products a membership or a purchase covers, so moving a plugin into another tier, or adding a
//! payment provider, needs no change here. Anything that is not exactly a format 2 licence signed
//! with a compiled-in key is refused; unknown fields are ignored unless a token lists them in
//! `crit`, in which case it is refused (a later format can make a field mandatory that way).
//!
//! The public keys are compiled in from `keys/production.pub.json` (`{ "kid": "base64 key" }`,
//! several entries allowed so a key can be replaced). While that file is empty every licence is
//! "not valid".
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use ed25519_dalek::{Signature, VerifyingKey};
use serde::Deserialize;
use std::{
    io::Read,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// The host of the Topology site, in one place: the launcher's licence server and every address
/// shown to users are built from it. (A macro so that other crates can `concat!` it.)
#[macro_export]
macro_rules! site_host {
    () => {
        "topologyaudio.com"
    };
}
/// `https://topologyaudio.com`
pub const SITE: &str = concat!("https://", site_host!());
/// Where to get the launcher when it is not on this computer.
pub const DOWNLOAD_PAGE: &str = concat!("https://", site_host!(), "/download/");

/// A launcher record, a session file or anything else small that this crate reads: larger is not read.
pub const MAX_FILE_BYTES: u64 = 16 * 1024;
/// The licence file (several tokens) larger than this is not read.
pub const MAX_LICENSE_FILE_BYTES: u64 = 64 * 1024;
/// One token larger than this is refused.
pub const MAX_TOKEN_BYTES: usize = 8 * 1024;
/// At most this many tokens in the licence file (one per provider) are looked at.
pub const MAX_TOKENS: usize = 8;
/// At most this many products in one token.
pub const MAX_ENTITLEMENTS: usize = 64;
/// The only licence format this build accepts.
pub const FORMAT: u32 = 2;
/// The `typ` every licence carries, so nothing else ever signed with the same key passes for one.
pub const TOKEN_TYPE: &str = "topology.license";
/// A licence issued more than this far in the future of this computer's clock means the clock
/// is behind (set back, or a flat CMOS battery).
pub const CLOCK_SLACK_SECONDS: u64 = 86_400;

const SECONDS_PER_DAY: u64 = 86_400;
/// The latest expiry a token may carry (07 Feb 2106; a one-time purchase uses a date in 2100).
const MAX_EXP: u64 = u32::MAX as u64;

/// Product ids, as the server writes them into licences. A plugin asks for its own.
pub mod products {
    pub const PULSAR: &str = "pulsar";
    pub const KEYSLICE: &str = "keyslice";
    pub const COHORT: &str = "cohort";

    /// "Pulsar", "KeySlice", ...: the name people see for a product id (the id itself when unknown).
    pub fn display_name(id: &str) -> &str {
        match id {
            PULSAR => "Pulsar",
            KEYSLICE => "KeySlice",
            COHORT => "Cohort",
            other => other,
        }
    }
}

/// Lower-case letters and digits, then also `.`, `_` or `-`; 1 to 40 long.
pub fn valid_product_id(id: &str) -> bool {
    valid_id(id, 40)
}

fn valid_id(id: &str, max: usize) -> bool {
    let bytes = id.as_bytes();
    (1..=max).contains(&bytes.len())
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'.' | b'_' | b'-'))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// This product is licensed until `until` (unix seconds); `days_left` whole days remain.
    Licensed { until: u64, days_left: u32 },
    /// A properly signed licence for this product ran out at `since`. The launcher renews it when
    /// opened online.
    Expired { since: u64 },
    /// There are valid licences on this computer, but none of them covers this product.
    NotIncluded,
    /// The licence was issued after the time this computer's clock shows: the clock is behind.
    ClockBehind,
    /// No licence file on this computer.
    Missing,
    /// A file is there, but it holds no licence this build accepts (damaged, signed with a key
    /// this build does not know, another format).
    Invalid,
    /// `load` has not finished its first read of the file yet (it runs off the calling thread).
    /// Draw nothing for it and ask again next frame; it never lasts longer than one file read.
    Checking,
}

impl Status {
    pub fn is_licensed(&self) -> bool {
        matches!(self, Status::Licensed { .. })
    }

    /// Which of two answers wins when several tokens speak about the same product: a licence
    /// beats everything (the later end wins), then an expired one (the later end wins), then the
    /// remaining states in a fixed order.
    fn better(self, other: Status) -> Status {
        let rank = |s: &Status| match s {
            Status::Licensed { .. } => 5,
            Status::Expired { .. } => 4,
            Status::ClockBehind => 3,
            Status::NotIncluded => 2,
            Status::Invalid => 1,
            Status::Missing | Status::Checking => 0,
        };
        match (self, other) {
            (Status::Licensed { until: a, .. }, Status::Licensed { until: b, .. }) => if a >= b { self } else { other },
            (Status::Expired { since: a }, Status::Expired { since: b }) => if a >= b { self } else { other },
            _ => if rank(&self) >= rank(&other) { self } else { other },
        }
    }
}

/// One product a licence unlocks, and until when (unix seconds).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Entitlement {
    #[serde(rename = "p")]
    pub product: String,
    pub exp: u64,
}

/// What a properly signed licence says.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Claims {
    pub v: u32,
    pub typ: String,
    pub kid: String,
    /// who vouched for it: "patreon", later a shop or "purchase"; the launcher keeps one token per source
    pub src: String,
    /// an opaque account id (a keyed hash), never a name, an address or a provider's own id
    pub sub: String,
    pub iat: u64,
    pub ent: Vec<Entitlement>,
    /// field names this token says a verifier must understand; anything not known here is refused
    #[serde(default)]
    pub crit: Vec<String>,
}

/// The fields this verifier understands, at the top and in an `ent` entry (what `crit` may name).
const KNOWN_FIELDS: &[&str] = &["v", "typ", "kid", "src", "sub", "iat", "ent", "crit", "p", "exp"];

impl Claims {
    /// The structural rules of format 2 (everything except the signature and the clock).
    fn well_formed(&self) -> bool {
        self.v == FORMAT
            && self.typ == TOKEN_TYPE
            && valid_id(&self.src, 32)
            && (1..=64).contains(&self.sub.len())
            && self.sub.bytes().all(|c| c.is_ascii_graphic())
            && (1..=MAX_ENTITLEMENTS).contains(&self.ent.len())
            && self.ent.iter().all(|e| valid_product_id(&e.product) && e.exp > self.iat && e.exp <= MAX_EXP)
            && self.ent.iter().enumerate().all(|(i, e)| self.ent[..i].iter().all(|f| f.product != e.product))
            && self.crit.len() <= KNOWN_FIELDS.len()
            && self.crit.iter().all(|name| KNOWN_FIELDS.contains(&name.as_str()))
    }

    /// What this one licence says about `product` at time `now`.
    pub fn status(&self, product: &str, now: u64) -> Status {
        if now.saturating_add(CLOCK_SLACK_SECONDS) < self.iat {
            return Status::ClockBehind;
        }
        match self.ent.iter().find(|e| e.product == product) {
            None => Status::NotIncluded,
            Some(e) if now >= e.exp => Status::Expired { since: e.exp },
            Some(e) => Status::Licensed { until: e.exp, days_left: u32::try_from((e.exp - now) / SECONDS_PER_DAY).unwrap_or(u32::MAX) },
        }
    }

    /// The earliest expiry among its products (when the launcher should think about renewing).
    pub fn soonest_exp(&self) -> u64 {
        self.ent.iter().map(|e| e.exp).min().unwrap_or(0)
    }
}

/// The public keys a licence may be signed with, by key id.
#[derive(Clone, Debug, Default)]
pub struct KeySet(Vec<(String, [u8; 32])>);

impl KeySet {
    pub fn empty() -> KeySet {
        KeySet(Vec::new())
    }

    /// From `{ "kid": "base64 of the 32-byte public key", ... }`. Entries that are not a
    /// 32-byte key are left out.
    pub fn from_json(json: &str) -> KeySet {
        let map: std::collections::BTreeMap<String, String> = serde_json::from_str(json).unwrap_or_default();
        let mut keys = Vec::new();
        for (kid, key) in map {
            let bytes = decode_any(&key).and_then(|b| <[u8; 32]>::try_from(b).ok());
            if let Some(bytes) = bytes.filter(|b| !kid.is_empty() && usable_key(b)) {
                keys.push((kid, bytes));
            }
        }
        KeySet(keys)
    }

    /// Adds a key; one that is not a usable Ed25519 public key (off the curve, or of small
    /// order, which would let forged signatures through a non-strict check) is left out.
    pub fn with(mut self, kid: &str, key: [u8; 32]) -> KeySet {
        if usable_key(&key) {
            self.0.push((kid.to_string(), key));
        }
        self
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn get(&self, kid: &str) -> Option<&[u8; 32]> {
        self.0.iter().find(|(k, _)| k == kid).map(|(_, key)| key)
    }
}

/// A valid Ed25519 public key that is not of small order.
fn usable_key(key: &[u8; 32]) -> bool {
    VerifyingKey::from_bytes(key).is_ok_and(|k| !k.is_weak())
}

/// Standard or URL-safe base64, with or without padding (keys get pasted by hand).
fn decode_any(text: &str) -> Option<Vec<u8>> {
    let cleaned: String = text.trim().trim_end_matches('=').replace('+', "-").replace('/', "_");
    URL_SAFE_NO_PAD.decode(cleaned).ok()
}

/// The keys compiled into this build (`keys/production.pub.json`).
pub fn production_keys() -> &'static KeySet {
    static KEYS: OnceLock<KeySet> = OnceLock::new();
    KEYS.get_or_init(|| KeySet::from_json(include_str!("../keys/production.pub.json")))
}

/// The claims of a token whose signature checks out with one of `keys` and that follows every
/// rule of format 2, whatever its dates say. `None` for anything else, including a token with
/// anything around it (spaces, a line break): the launcher stores tokens exactly as issued.
pub fn verified_claims(token: &str, keys: &KeySet) -> Option<Claims> {
    if token.len() > MAX_TOKEN_BYTES {
        return None;
    }
    let (payload_text, signature_text) = token.split_once('.')?;
    // exactly two parts, each in the one spelling base64url-without-padding allows
    if signature_text.contains('.') || signature_text.len() != 86 {
        return None;
    }
    let payload = URL_SAFE_NO_PAD.decode(payload_text).ok()?;
    // the key id is read from the payload, so it is parsed before the signature is checked: it is
    // at most 8 KB, and nothing in it is used until the signature over it has passed
    let claims: Claims = serde_json::from_slice(&payload).ok()?;
    let key = VerifyingKey::from_bytes(keys.get(&claims.kid)?).ok()?;
    let signature = Signature::from_slice(&URL_SAFE_NO_PAD.decode(signature_text).ok()?).ok()?;
    key.verify_strict(payload_text.as_bytes(), &signature).ok()?;
    claims.well_formed().then_some(claims)
}

/// The `src` a token says it has, WITHOUT checking anything else. For housekeeping in the
/// launcher only (which token in the file to replace or remove); never for deciding what is
/// unlocked.
pub fn claimed_source(token: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Source {
        src: String,
    }
    if token.len() > MAX_TOKEN_BYTES {
        return None;
    }
    let payload = URL_SAFE_NO_PAD.decode(token.split_once('.')?.0).ok()?;
    serde_json::from_slice::<Source>(&payload).ok().map(|s| s.src)
}

/// Is this one token a licence for `product` at time `now` (unix seconds)? Pure: no files, no
/// clock. Never returns `Missing`.
pub fn verify(token: &str, keys: &KeySet, now: u64, product: &str) -> Status {
    match verified_claims(token, keys) {
        Some(claims) => claims.status(product, now),
        None => Status::Invalid,
    }
}

/// What a set of verified licences says about `product`: the best answer any of them gives.
/// `Missing` for an empty set.
pub fn status_of(licences: &[Claims], product: &str, now: u64) -> Status {
    licences.iter().fold(Status::Missing, |best, claims| best.better(claims.status(product, now)))
}

// ---------- files ----------

/// `%APPDATA%\IronJaw`: the per-user folder for the licence and the launcher's own small files.
/// (The folder keeps its old name: installed launchers and plugins already use it.)
pub fn user_dir() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA").filter(|v| !v.is_empty())?;
    Some(PathBuf::from(appdata).join("IronJaw"))
}

/// `%APPDATA%\IronJaw\license.json`
pub fn default_path() -> Option<PathBuf> {
    user_dir().map(|dir| dir.join("license.json"))
}

/// Why a licence file cannot be used as it is. The launcher acts on the difference: only a
/// `Damaged` file may ever be replaced or deleted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileProblem {
    /// There is no file.
    Missing,
    /// It could not be read just now (in use, no permission, a read error). Try again later;
    /// never overwrite it.
    Unreadable,
    /// Written by a newer launcher: a later format, more tokens or more bytes than this build
    /// reads. Leave it alone and get the newest launcher.
    Newer,
    /// Not a licence file at all (not JSON, the wrong shape, the never-issued format 1).
    Damaged,
}

/// The tokens stored in a licence file, or why there are none to be had.
pub fn read_licence_file(path: &Path) -> Result<Vec<String>, FileProblem> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(FileProblem::Missing),
        Err(_) => return Err(FileProblem::Unreadable),
    };
    if !file.metadata().map_err(|_| FileProblem::Unreadable)?.is_file() {
        return Err(FileProblem::Unreadable);
    }
    // read at most one byte more than allowed, whatever the file claims to be
    let mut bytes = Vec::new();
    file.take(MAX_LICENSE_FILE_BYTES + 1).read_to_end(&mut bytes).map_err(|_| FileProblem::Unreadable)?;
    if bytes.len() as u64 > MAX_LICENSE_FILE_BYTES {
        return Err(FileProblem::Newer);
    }
    let Ok(serde_json::Value::Object(file)) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Err(FileProblem::Damaged);
    };
    match file.get("v").and_then(serde_json::Value::as_u64) {
        Some(v) if v > u64::from(FORMAT) => return Err(FileProblem::Newer),
        Some(v) if v == u64::from(FORMAT) => {}
        _ => return Err(FileProblem::Damaged),
    }
    let Some(list) = file.get("tokens").and_then(serde_json::Value::as_array) else { return Err(FileProblem::Damaged) };
    if list.len() > MAX_TOKENS {
        return Err(FileProblem::Newer);
    }
    list.iter().map(|t| t.as_str().map(str::to_string).ok_or(FileProblem::Damaged)).collect()
}

/// The tokens stored in a licence file, if the file is there, small enough and of format 2.
/// `Err(Missing)` when there is no file, `Err(Invalid)` for anything else that is wrong.
pub fn read_tokens(path: &Path) -> Result<Vec<String>, Status> {
    read_licence_file(path).map_err(|problem| if problem == FileProblem::Missing { Status::Missing } else { Status::Invalid })
}

/// The verified licences in a licence file. `Err(Missing)` when there is no file; `Err(Invalid)`
/// when it is unreadable or not one of its tokens verifies.
pub fn read_licences(path: &Path, keys: &KeySet) -> Result<Vec<Claims>, Status> {
    let tokens = read_tokens(path)?;
    let claims: Vec<Claims> = tokens.iter().filter_map(|t| verified_claims(t, keys)).collect();
    if claims.is_empty() {
        Err(Status::Invalid)
    } else {
        Ok(claims)
    }
}

/// Read and check the licence file at `path` for `product` (the tests and the launcher say which
/// file, which keys and what time it is). Not cached.
pub fn load_from(path: &Path, keys: &KeySet, now: u64, product: &str) -> Status {
    match read_licences(path, keys) {
        Ok(claims) => status_of(&claims, product, now),
        Err(status) => status,
    }
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

const REREAD_AFTER: Duration = Duration::from_secs(30);

/// The last read of the per-user licence file, shared by every plugin instance in the process.
struct Cache {
    read: Option<(Instant, Result<Vec<Claims>, Status>)>,
    /// a background read is under way
    reading: bool,
}

type Reader = fn() -> Result<Vec<Claims>, Status>;

static CACHE: Mutex<Cache> = Mutex::new(Cache { read: None, reading: false });

fn lock(cache: &Mutex<Cache>) -> std::sync::MutexGuard<'_, Cache> {
    cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Held by the reader thread: clears `reading` when the thread ends, also when the read panics,
/// so a failed read is simply tried again next time.
struct Reading(&'static Mutex<Cache>);

impl Drop for Reading {
    fn drop(&mut self) {
        lock(self.0).reading = false;
    }
}

fn read_default() -> Result<Vec<Claims>, Status> {
    match default_path() {
        Some(path) => read_licences(&path, production_keys()),
        None => Err(Status::Missing),
    }
}

/// The licence of the current user for `product`, for a plugin's editor: the per-user file, the
/// keys compiled into this build, the system clock. Cheap to call every frame, and it never reads
/// the disk on the calling thread: the file is read on a short-lived background thread, the
/// first time and then at most every 30 seconds, so a slow disk (a roaming profile on a network
/// share) never stalls the editor. Until the first read has finished the answer is `Checking`.
/// Dates are compared with the clock on every call. Do not call it from the audio thread (it
/// takes a lock for a moment and allocates).
pub fn load(product: &str) -> Status {
    cached(&CACHE, read_default, REREAD_AFTER, product, now())
}

/// `load` with the cache, the reader, the re-read interval and the time given (tests).
fn cached(cache_lock: &'static Mutex<Cache>, read: Reader, every: Duration, product: &str, now: u64) -> Status {
    let mut cache = lock(cache_lock);
    let due = cache.read.as_ref().is_none_or(|(at, _)| at.elapsed() >= every);
    if due && !cache.reading {
        cache.reading = true;
        let spawned = std::thread::Builder::new().name("ij-license-read".into()).spawn(move || {
            let _reading = Reading(cache_lock);
            let fresh = read();
            lock(cache_lock).read = Some((Instant::now(), fresh));
        });
        if spawned.is_err() {
            // no thread to be had: read here this once, but never while holding the lock
            cache.reading = false;
            drop(cache);
            let fresh = read();
            cache = lock(cache_lock);
            cache.read = Some((Instant::now(), fresh));
        }
    }
    match &cache.read {
        Some((_, Ok(claims))) => status_of(claims, product, now),
        Some((_, Err(status))) => *status,
        None => Status::Checking,
    }
}

/// The launcher's exe, as the launcher itself recorded it the last time it ran
/// (`"exe"` in `%APPDATA%\IronJaw\launcher.json`), if that file still exists.
pub fn launcher_exe() -> Option<PathBuf> {
    launcher_exe_from(&user_dir()?.join("launcher.json"))
}

pub fn launcher_exe_from(record: &Path) -> Option<PathBuf> {
    #[derive(Deserialize)]
    struct Record {
        exe: Option<String>,
    }
    if std::fs::metadata(record).ok()?.len() > MAX_FILE_BYTES {
        return None;
    }
    let record: Record = serde_json::from_slice(&std::fs::read(record).ok()?).ok()?;
    let exe = PathBuf::from(record.exe?);
    (exe.is_absolute() && exe.is_file()).then_some(exe)
}

/// A date for people: "6 January 2027" (UTC) from unix seconds.
pub fn date_text(unix: u64) -> String {
    const MONTHS: [&str; 12] = [
        "January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November",
        "December",
    ];
    // days since 1970-01-01 to a civil date (the usual era arithmetic)
    let z = (unix / SECONDS_PER_DAY) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{day} {} {year}", MONTHS[(month - 1).clamp(0, 11) as usize])
}

#[cfg(test)]
mod tests;
