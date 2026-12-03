//! The account: signing in with Patreon and keeping the licence for the premium plugins fresh.
//!
//! None of this exists for a user who never signs in: nothing here runs, and nothing connects.
//! The free plugins and every install, update and remove flow are unaffected by it.
//!
//! What happens, in order (docs/licensing.md has the picture):
//! 1. The launcher opens a listener on 127.0.0.1 (a port Windows picks), makes a random verifier
//!    and a random number for this sign-in (`n`), and opens the browser at
//!    `<server>/start?port=..&challenge=<sha256 of the verifier>&n=..`.
//! 2. The user agrees on Patreon's page; the server sends the browser back to
//!    `http://127.0.0.1:<port>/done?n=..&grant=..`. The launcher answers that one request (and
//!    only one that carries its `n`) with a plain page and closes the listener.
//! 3. The launcher posts the grant and the verifier to `<server>/redeem` and gets back a signed
//!    licence (when the membership covers premium) and a session.
//! 4. The session goes to `%APPDATA%\IronJaw\session.json` (read only by the launcher), first
//!    and whatever else the answer holds. The licence goes into `%APPDATA%\IronJaw\license.json`
//!    (read by the plugins through ij-license), but only once it verifies against the keys
//!    compiled into this build. That file holds one licence per source (`src`); this module only
//!    ever replaces or removes the one from Patreon, so a licence from another source (a shop, a
//!    one-time purchase) is left alone.
//! 5. Later, when a signed-in launcher opens and the licence is more than a week old or has two
//!    weeks or less left, it posts the session to `<server>/refresh` for a new licence.
//!
//! The server address is fixed (`SERVER`, built from `ij_license::site_host!`). Only a
//! `devtools` build or a test can point it at a local stand-in, the same rule as for the update
//! list. The elevated install step never reads or writes any of these files: they are per user.
use crate::{
    ops::Overrides,
    release::{self, http_agent},
};
use ij_license::{Claims, FileProblem, KeySet, Status};
use serde::{Deserialize, Serialize};
use std::{
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

/// The licence server: the Topology site's `/api/license`, the host named once in ij-license.
pub const SERVER: &str = concat!("https://", ij_license::site_host!(), "/api/license");
/// The source (`src`) of the licences this module asks for and keeps.
pub const SOURCE: &str = "patreon";
/// How long the launcher waits for the browser to come back.
pub const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// Said to the browser when it arrives at the launcher.
pub const DONE_PAGE: &str = "You can close this tab and return to the Topology Launcher.";
/// The honest line shown wherever the account is shown.
pub const RENEW_NOTE: &str = concat!("Signed-in launchers renew the licence with ", ij_license::site_host!(), " when opened.");

const RENEW_WHEN_OLDER_THAN: u64 = 7 * 86_400;
const RENEW_WHEN_DAYS_LEFT: u32 = 14;
const MAX_ANSWER_BYTES: usize = 64 * 1024;

// ---------- where the server is ----------

#[derive(Clone, Debug, PartialEq)]
pub struct Server {
    pub base: String,
}

impl Server {
    pub fn official() -> Server {
        Server { base: SERVER.to_string() }
    }

    /// Always the Topology site, except in a `devtools` build with `IJ_LAUNCHER_LICENSE_URL` set.
    pub fn resolve() -> Server {
        #[cfg(feature = "devtools")]
        if let Ok(base) = std::env::var("IJ_LAUNCHER_LICENSE_URL") {
            return Server { base: base.trim_end_matches('/').to_string() };
        }
        Server::official()
    }

    /// Every address the launcher sends a request or the browser to has to pass this.
    fn allows(&self, url: &str) -> bool {
        if license_host_ok(url) {
            return true;
        }
        // a test server (never in a normal build): its own origin only
        *self != Server::official() && release::origin(url).is_some() && release::origin(url) == release::origin(&self.base)
    }

    fn https_only(&self) -> bool {
        self.base.starts_with("https://")
    }

    /// The page "Open Patreon" opens (the server redirects to the membership page).
    pub fn join_url(&self) -> String {
        format!("{}/join", self.base)
    }
}

/// https, and the host is exactly the Topology site (topologyaudio.com): no subdomain, no user
/// name, no port, and not the old ironjawaudio.com (no launcher with licence code ever used it).
pub fn license_host_ok(url: &str) -> bool {
    release::origin(url) == Some(ij_license::SITE)
}

// ---------- the two per-user files ----------

#[derive(Clone, Debug, PartialEq)]
pub struct Files {
    /// `%APPDATA%\IronJaw\license.json` (the plugins read this one through ij-license)
    pub license: PathBuf,
    /// `%APPDATA%\IronJaw\session.json` (only the launcher reads this one)
    pub session: PathBuf,
}

impl Files {
    /// The per-user files, unless `--license-file` / `--session-file` or
    /// `IJ_LAUNCHER_LICENSE_FILE` / `IJ_LAUNCHER_SESSION_FILE` point elsewhere (tests).
    pub fn resolve(over: &Overrides) -> Files {
        let env_path = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        let dir = ij_license::user_dir().unwrap_or_else(|| std::env::temp_dir().join("IronJaw"));
        Files {
            license: over
                .license
                .clone()
                .or_else(|| env_path("IJ_LAUNCHER_LICENSE_FILE"))
                .unwrap_or_else(|| dir.join("license.json")),
            session: over
                .session
                .clone()
                .or_else(|| env_path("IJ_LAUNCHER_SESSION_FILE"))
                .unwrap_or_else(|| dir.join("session.json")),
        }
    }

    pub fn any_exists(&self) -> bool {
        self.license.exists() || self.session.exists()
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct SessionFile {
    /// opaque to the launcher: only the server can open it. On disk it is wrapped with Windows'
    /// data protection for this user (`dpapi:<hex>`), see `protect`.
    session: String,
    /// first name, for "Signed in as"
    #[serde(default)]
    name: String,
    /// what the server said the last time it was asked
    #[serde(default)]
    entitled: bool,
    #[serde(default)]
    checked_at: u64,
}

/// The session file with the session unwrapped. `None` when there is none, or when it cannot be
/// unwrapped here (copied from another computer or another Windows user): signing in again
/// writes a new one.
fn read_session(path: &Path) -> Option<SessionFile> {
    if std::fs::metadata(path).ok()?.len() > ij_license::MAX_FILE_BYTES {
        return None;
    }
    let mut file: SessionFile = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    file.session = unprotect(&file.session)?;
    (!file.session.is_empty()).then_some(file)
}

fn write_session(path: &Path, file: &SessionFile) -> std::io::Result<()> {
    let wrapped = protect(&file.session).ok_or_else(|| std::io::Error::other("Windows could not protect the session"))?;
    write_private(path, &serde_json::json!({ "session": wrapped, "name": file.name, "entitled": file.entitled, "checked_at": file.checked_at }))
}

/// Something an antivirus scan or a plugin reading the file can hold up for a moment: tried a
/// few times before giving up.
fn patiently<T>(mut attempt: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    let mut tries = 0;
    loop {
        match attempt() {
            Err(e) if tries < 5 && e.kind() != std::io::ErrorKind::NotFound => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(100));
            }
            result => return result,
        }
    }
}

fn write_private(path: &Path, json: &serde_json::Value) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(json).map_err(std::io::Error::other)?)?;
    patiently(|| std::fs::rename(&tmp, path)).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

// ---------- the session, protected for this Windows user ----------
//
// Windows' data protection (DPAPI, current-user scope, crypt32.dll, which the launcher already
// loads for TLS) wraps the session on disk, so a session.json copied to another computer or
// another user is of no use there. It does not stop the user of this account from unwrapping it
// on purpose and handing it on: see docs/licensing.md.

const PROTECTED: &str = "dpapi:";
/// Extra input to the protection, so another program asking Windows to unwrap the blob for the
/// same user has to know it is a Topology session.
const ENTROPY: &[u8] = b"Topology Launcher session v1";

fn protect(session: &str) -> Option<String> {
    let blob = dpapi(session.as_bytes(), true, ENTROPY)?;
    Some(format!("{PROTECTED}{}", blob.iter().map(|b| format!("{b:02x}")).collect::<String>()))
}

fn unprotect(stored: &str) -> Option<String> {
    let hex = stored.strip_prefix(PROTECTED)?;
    if hex.len() % 2 != 0 || !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let blob: Vec<u8> = (0..hex.len()).step_by(2).filter_map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok()).collect();
    String::from_utf8(dpapi(&blob, false, ENTROPY)?).ok()
}

/// CryptProtectData / CryptUnprotectData for the current user, no prompts.
#[cfg(windows)]
fn dpapi(data: &[u8], protecting: bool, entropy: &[u8]) -> Option<Vec<u8>> {
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB},
    };
    let input = CRYPT_INTEGER_BLOB { cbData: u32::try_from(data.len()).ok()?, pbData: data.as_ptr() as *mut u8 };
    let extra = CRYPT_INTEGER_BLOB { cbData: u32::try_from(entropy.len()).ok()?, pbData: entropy.as_ptr() as *mut u8 };
    let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    // SAFETY: the input blobs point at live slices that outlive the call and are only read; the
    // output blob is filled by Windows and freed with LocalFree below, after it is copied.
    let ok = unsafe {
        if protecting {
            let name: Vec<u16> = "Topology Launcher session".encode_utf16().chain(Some(0)).collect();
            CryptProtectData(&input, name.as_ptr(), &extra, std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut output)
        } else {
            CryptUnprotectData(&input, std::ptr::null_mut(), &extra, std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut output)
        }
    };
    if ok == 0 || output.pbData.is_null() {
        return None;
    }
    // SAFETY: Windows returned cbData bytes at pbData, which stay valid until LocalFree.
    let bytes = unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) }.to_vec();
    // SAFETY: pbData was allocated by Windows with LocalAlloc for this call.
    unsafe { LocalFree(output.pbData as _) };
    Some(bytes)
}

/// Elsewhere (the launcher is Windows-only; this keeps the tests building) the session is stored as it is.
#[cfg(not(windows))]
fn dpapi(data: &[u8], _protecting: bool, _entropy: &[u8]) -> Option<Vec<u8>> {
    Some(data.to_vec())
}

// ---------- two launchers at once ----------

/// How long one launcher waits for another to finish with the licence.
pub const LOCK_WAIT: Duration = Duration::from_secs(45);
const BUSY: &str = "Another Topology Launcher is busy with the licence. Try again in a moment.";

/// Held while a launcher talks to the server about the session and writes the two files, so two
/// launchers running at once take turns instead of spending each other's session. The operating
/// system releases it when the process ends, so a crash leaves nothing stuck. (`session.lock`
/// next to the session file; it stays there, empty.)
struct FilesLock(#[allow(dead_code)] std::fs::File);

fn lock_files(files: &Files, wait: Duration) -> Result<FilesLock, Problem> {
    let path = files.session.with_extension("lock");
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|_| other("Could not open the licence lock file."))?;
    let deadline = Instant::now() + wait;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(FilesLock(file)),
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
            Err(std::fs::TryLockError::WouldBlock) => return Err(other(BUSY)),
            Err(std::fs::TryLockError::Error(_)) => return Err(other("Could not lock the licence files.")),
        }
    }
}

/// The keys this launcher checks a licence with: the ones compiled into ij-license. A `devtools`
/// build also takes `IJ_LAUNCHER_LICENSE_KEYS` (`{ "kid": "base64 key" }`) for a local test server.
pub fn keys() -> KeySet {
    #[cfg(feature = "devtools")]
    if let Ok(json) = std::env::var("IJ_LAUNCHER_LICENSE_KEYS") {
        return KeySet::from_json(&json);
    }
    ij_license::production_keys().clone()
}

// ---------- what the launcher knows, without asking anyone ----------

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Account {
    pub signed_in: bool,
    /// first name from the last sign-in; empty when signed out
    pub name: String,
    /// the server's last answer about the membership
    pub entitled: bool,
    /// the Patreon licence on this computer: "licensed" / "expired" / "missing" / "invalid" /
    /// "clock" (issued after the time this computer shows)
    pub license: &'static str,
    /// unix seconds the Patreon licence runs (or ran) until (its earliest product end)
    pub until: Option<u64>,
    pub days_left: Option<u32>,
    /// unix seconds the Patreon licence was issued
    pub issued: Option<u64>,
    /// every product unlocked on this computer right now, from any source, by id
    pub products: Vec<String>,
    /// the products the Patreon licence unlocks right now (what the account sentence names)
    #[serde(skip)]
    ours: Vec<String>,
}

/// The licences in the file that verify with `keys`, and whether the file also holds a token
/// that says it is from Patreon but does not verify here. `Err` when there is no file or it is
/// unreadable.
fn licences_in(path: &Path, keys: &KeySet) -> Result<(Vec<Claims>, bool), Status> {
    let tokens = ij_license::read_tokens(path)?;
    let mut claims = Vec::new();
    let mut unchecked_ours = false;
    for token in &tokens {
        match ij_license::verified_claims(token, keys) {
            Some(c) => claims.push(c),
            None => unchecked_ours |= ij_license::claimed_source(token).as_deref() == Some(SOURCE),
        }
    }
    Ok((claims, unchecked_ours))
}

impl Account {
    pub fn read(files: &Files, keys: &KeySet, now: u64) -> Account {
        let session = read_session(&files.session);
        let mut ours_live: Vec<String> = Vec::new();
        let (license, until, days_left, issued, products) = match licences_in(&files.license, keys) {
            Err(Status::Missing) => ("missing", None, None, None, vec![]),
            Err(_) => ("invalid", None, None, None, vec![]),
            Ok((claims, unknown)) => {
                let mut products: Vec<String> = claims
                    .iter()
                    .flat_map(|c| c.ent.iter().filter(|e| c.status(&e.product, now).is_licensed()).map(|e| e.product.clone()))
                    .collect();
                products.sort();
                products.dedup();
                match claims.iter().find(|c| c.src == SOURCE) {
                    None if unknown => ("invalid", None, None, None, products),
                    None => ("missing", None, None, None, products),
                    Some(ours) => {
                        let issued = Some(ours.iat);
                        let live: Vec<u64> = ours.ent.iter().filter(|e| ours.status(&e.product, now).is_licensed()).map(|e| e.exp).collect();
                        ours_live = ours.ent.iter().filter(|e| ours.status(&e.product, now).is_licensed()).map(|e| e.product.clone()).collect();
                        ours_live.sort();
                        if now.saturating_add(ij_license::CLOCK_SLACK_SECONDS) < ours.iat {
                            ("clock", None, None, issued, products)
                        } else if let Some(&until) = live.iter().min() {
                            let days = u32::try_from((until - now) / 86_400).unwrap_or(u32::MAX);
                            ("licensed", Some(until), Some(days), issued, products)
                        } else {
                            ("expired", ours.ent.iter().map(|e| e.exp).max(), None, issued, products)
                        }
                    }
                }
            }
        };
        Account {
            signed_in: session.is_some(),
            name: session.as_ref().map(|s| s.name.clone()).unwrap_or_default(),
            entitled: session.as_ref().is_some_and(|s| s.entitled),
            license,
            until,
            days_left,
            issued,
            products,
            ours: ours_live,
        }
    }

    /// "Pulsar", "KeySlice and Pulsar", "Cohort, KeySlice and Pulsar": what the Patreon licence unlocks
    fn product_list(&self) -> String {
        let names: Vec<&str> = self.ours.iter().map(|p| ij_license::products::display_name(p)).collect();
        match names.as_slice() {
            [] => "Premium plugins".to_string(),
            [one] => one.to_string(),
            [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
        }
    }

    /// One sentence for the account area and for `--license-status`.
    pub fn sentence(&self) -> String {
        let who = if self.name.is_empty() { "Signed in.".to_string() } else { format!("Signed in as {}.", self.name) };
        let date = self.until.map(ij_license::date_text).unwrap_or_default();
        let what = self.product_list();
        match (self.signed_in, self.license) {
            (_, "clock") => "This computer's clock is behind, so the licence cannot be checked. Set the correct date and time.".to_string(),
            (true, "licensed") if !self.entitled => {
                format!("{who} No active premium membership. The licence on this computer runs until {date}.")
            }
            (true, "licensed") => format!("{who} {what} unlocked until {date}."),
            (true, "expired") => format!("{who} The licence ran out on {date}. Renew it while online."),
            (true, _) if !self.entitled => format!("{who} No active premium membership."),
            (true, "invalid") => format!("{who} This launcher cannot check the licence. Get the newest launcher."),
            (true, _) => format!("{who} No licence on this computer yet. Renew it while online."),
            (false, "licensed") => format!("Not signed in. A licence on this computer unlocks {what} until {date}."),
            (false, "expired") => format!("Not signed in. The licence on this computer ran out on {date}."),
            (false, "invalid") => "Not signed in. The licence file on this computer could not be read.".to_string(),
            (false, _) => "Not signed in. Premium plugins unlock with a Patreon membership.".to_string(),
        }
    }

    /// A signed-in launcher asks for a new licence when it opens if there is none it can use,
    /// if the one it has is more than a week old, or if two weeks or less are left on it. Not
    /// while the clock is behind: a new licence would be just as far ahead of it.
    pub fn needs_renewal(&self, now: u64) -> bool {
        if !self.signed_in {
            return false;
        }
        match (self.license, self.issued, self.days_left) {
            ("licensed", Some(issued), Some(days_left)) => {
                now.saturating_sub(issued) > RENEW_WHEN_OLDER_THAN || days_left <= RENEW_WHEN_DAYS_LEFT
            }
            ("clock", ..) => false,
            _ => true,
        }
    }
}

// ---------- talking to the server ----------

#[derive(Debug, PartialEq)]
pub enum Problem {
    /// the user pressed Cancel
    Cancelled,
    /// the server no longer accepts the session (membership access was withdrawn on Patreon's
    /// side, or it is simply too old): signing in again fixes it
    SignInAgain,
    /// anything else, in words for the user
    Other(String),
}

impl Problem {
    pub fn text(&self) -> String {
        match self {
            Problem::Cancelled => "Sign-in was cancelled.".to_string(),
            Problem::SignInAgain => "Sign in again to keep the licence renewing.".to_string(),
            Problem::Other(text) => text.clone(),
        }
    }
}

fn other(text: &str) -> Problem {
    Problem::Other(text.to_string())
}

/// The server's answer to /redeem and /refresh.
#[derive(Clone, Debug, Deserialize)]
struct Answer {
    /// none when the server could not ask Patreon about the membership (`retry`)
    #[serde(default)]
    entitled: Option<bool>,
    #[serde(default)]
    license: Option<String>,
    #[serde(default)]
    session: String,
    #[serde(default)]
    name: String,
    /// the session is new and must be kept, but there is no answer about the membership yet
    #[serde(default)]
    retry: bool,
}

const UNREACHABLE: &str = "Could not reach the licence server. Try again in a moment.";
const PATREON_DOWN: &str = "Patreon could not be reached. Try again in a moment.";
/// Said when the server hands out a licence this build has no key for.
pub const CANNOT_CHECK: &str = "This launcher cannot check the licence. Get the newest launcher.";

/// POST a small JSON object, read a small JSON object back. No redirect is followed.
///
/// `Problem::SignInAgain` (which makes the caller drop the session) is returned for one thing
/// only: the server's own JSON answer carrying the code "sign_in_again". A bare 401 or 403, a
/// 5xx, or an HTML page from something in between means "could not reach the licence server"
/// and changes nothing.
fn post(server: &Server, route: &str, body: serde_json::Value) -> Result<Answer, Problem> {
    let url = format!("{}/{route}", server.base);
    if !server.allows(&url) {
        return Err(other("The licence server address is not allowed."));
    }
    let agent = http_agent(server.https_only(), Duration::from_secs(30), false);
    let mut response = agent
        .post(&url)
        .header("Content-Type", "application/json")
        .send(body.to_string().as_str())
        .map_err(|_| other(UNREACHABLE))?;
    let status = response.status().as_u16();
    let mut bytes = Vec::new();
    let mut reader = response.body_mut().as_reader().take(MAX_ANSWER_BYTES as u64 + 1);
    reader.read_to_end(&mut bytes).map_err(|_| other(UNREACHABLE))?;
    if bytes.len() > MAX_ANSWER_BYTES {
        return Err(other(UNREACHABLE));
    }
    // anything that is not a JSON object (an error page, nothing at all) has no code
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    match json.get("error").and_then(|e| e.as_str()).unwrap_or("") {
        "sign_in_again" => return Err(Problem::SignInAgain),
        "bad_grant" => return Err(other("The sign-in did not complete. Try again.")),
        "not_configured" => return Err(other("Premium sign-in is not switched on yet.")),
        "patreon_unavailable" => return Err(other(PATREON_DOWN)),
        _ => {}
    }
    if status != 200 {
        return Err(other(UNREACHABLE));
    }
    let answer: Answer = serde_json::from_value(json).map_err(|_| other(UNREACHABLE))?;
    if answer.session.is_empty()
        || answer.session.len() > 8192
        || answer.license.as_ref().is_some_and(|l| l.len() > ij_license::MAX_TOKEN_BYTES)
    {
        return Err(other(UNREACHABLE));
    }
    Ok(answer)
}

/// The licence file with this source's licence replaced by `token` (or removed, for `None`).
/// Licences from other sources stay as they are, including ones this launcher cannot check (a
/// newer key, a newer source). What counts as "ours" is what a token says its source is, checked
/// or not: there is one licence per source, and this is only housekeeping (the plugins check
/// every token themselves).
///
/// Only a file that is genuinely damaged (not a licence file at all) is replaced as a whole. A
/// file this launcher cannot read just now (in use, after a few tries) or one written by a newer
/// launcher is never overwritten: the answer is then a problem for the user, and the file stays.
fn with_our_licence(path: &Path, keys: &KeySet, token: Option<&str>) -> Result<Vec<String>, Problem> {
    let existing = match read_licence_file_patiently(path) {
        Ok(tokens) => tokens,
        Err(FileProblem::Missing | FileProblem::Damaged) => vec![],
        Err(FileProblem::Newer) => return Err(other(NEWER_FILE)),
        Err(FileProblem::Unreadable) => return Err(other(FILE_BUSY)),
    };
    let mut kept: Vec<(String, bool)> = existing
        .into_iter()
        .filter(|t| ij_license::claimed_source(t).as_deref() != Some(SOURCE))
        .map(|t| {
            let checked = ij_license::verified_claims(&t, keys).is_some();
            (t, checked)
        })
        .collect();
    // room for ours: tokens nobody here can check go first
    while kept.len() + usize::from(token.is_some()) > ij_license::MAX_TOKENS {
        let at = kept.iter().position(|(_, checked)| !checked).unwrap_or(0);
        kept.remove(at);
    }
    let mut tokens: Vec<String> = kept.into_iter().map(|(t, _)| t).collect();
    tokens.extend(token.map(str::to_string));
    Ok(tokens)
}

/// Said when the licence file comes from a newer launcher: it is left exactly as it is.
pub const NEWER_FILE: &str = "The licence file was written by a newer Topology Launcher. Get the newest launcher.";
/// Said when the licence file could not be read after a few tries: it is left exactly as it is.
pub const FILE_BUSY: &str = "The licence file could not be read just now. Try again in a moment.";

fn read_licence_file_patiently(path: &Path) -> Result<Vec<String>, FileProblem> {
    for _ in 0..5 {
        match ij_license::read_licence_file(path) {
            Err(FileProblem::Unreadable) => std::thread::sleep(Duration::from_millis(100)),
            result => return result,
        }
    }
    ij_license::read_licence_file(path)
}

fn write_licences(path: &Path, tokens: &[String]) -> std::io::Result<()> {
    write_private(path, &serde_json::json!({ "v": ij_license::FORMAT, "tokens": tokens }))
}

/// Keep what the server answered.
///
/// 1. The session first, before anything else in the answer is looked at: the server may have
///    had to rotate it, and the old one is then dead. Whatever else is wrong, the new one is kept.
/// 2. A licence only replaces the Patreon one on disk after it verifies against this build's
///    keys and says it comes from Patreon. One that does not is not written; what is on disk stays.
/// 3. An answer without a licence leaves the licence on disk alone (it runs out by itself).
fn store(files: &Files, keys: &KeySet, answer: &Answer, now: u64) -> Result<(), Problem> {
    let failed = |e: std::io::Error| Problem::Other(format!("Could not save the licence ({e})."));
    let previous = read_session(&files.session).unwrap_or_default();
    let first_name: String = answer.name.chars().filter(|c| !c.is_control()).take(40).collect();
    let session = SessionFile {
        session: answer.session.clone(),
        name: if first_name.is_empty() { previous.name } else { first_name },
        entitled: answer.entitled.unwrap_or(previous.entitled),
        checked_at: now,
    };
    write_session(&files.session, &session).map_err(failed)?;

    if answer.retry || answer.entitled.is_none() {
        return Err(other(PATREON_DOWN));
    }
    if let Some(license) = &answer.license {
        // signature and format only: the dates are the plugins' business (a clock that is off
        // shows up there and in the account sentence, and must not throw a good licence away)
        if !ij_license::verified_claims(license, keys).is_some_and(|claims| claims.src == SOURCE) {
            return Err(other(CANNOT_CHECK));
        }
        write_licences(&files.license, &with_our_licence(&files.license, keys, Some(license))?).map_err(failed)?;
    }
    Ok(())
}

fn random_hex(bytes: usize) -> Result<String, Problem> {
    let mut buffer = vec![0u8; bytes];
    getrandom::fill(&mut buffer).map_err(|_| other("Windows gave no random numbers. Try again."))?;
    Ok(buffer.iter().map(|b| format!("{b:02x}")).collect())
}

/// The whole sign-in. `open_browser` is given the address to show the user (it must return at
/// once); `cancel` stops the wait. Blocks until the browser came back, the user cancelled, or
/// `timeout` passed: call it from a worker thread. `keys` are what a licence has to verify
/// against before it is written.
pub fn sign_in(
    server: &Server,
    files: &Files,
    keys: &KeySet,
    open_browser: &dyn Fn(&str) -> bool,
    cancel: &AtomicBool,
    timeout: Duration,
) -> Result<(), Problem> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|_| other("Could not open a local port for the sign-in."))?;
    let port = listener.local_addr().map_err(|_| other("Could not open a local port for the sign-in."))?.port();
    listener.set_nonblocking(true).map_err(|_| other("Could not open a local port for the sign-in."))?;
    let verifier = random_hex(32)?;
    // n: a number for this one sign-in. The server sends it back on the loopback address, so a
    // request from anything else on this computer cannot end (or spoil) the sign-in.
    let nonce = random_hex(8)?;
    let start = format!(
        "{}/start?port={port}&challenge={}&n={nonce}",
        server.base,
        release::sha256_hex(verifier.as_bytes())
    );
    if !server.allows(&start) {
        return Err(other("The licence server address is not allowed."));
    }
    if !open_browser(&start) {
        return Err(other("Could not open the browser."));
    }
    let grant = wait_for_browser(&listener, &nonce, cancel, timeout)?;
    drop(listener); // one request, then the port is closed again
    // from here on this launcher talks to the server and writes the files: one launcher at a time
    let _lock = lock_files(files, LOCK_WAIT)?;
    let answer = post(server, "redeem", serde_json::json!({ "grant": grant, "verifier": verifier }))?;
    store(files, keys, &answer, ij_license::now())
}

/// How long one connection may take to send its request line before it is dropped.
const ONE_REQUEST: Duration = Duration::from_secs(5);

/// Wait for the one request the sign-in ends with: `GET /done?n=<nonce>&grant=...` (or
/// `&error=...`) from this same computer. Anything else (another path, another method, a wrong or
/// missing `n`) gets a 404 and the wait goes on.
///
/// `timeout` is one deadline for the whole wait and `cancel` is looked at all the time, also
/// while a request is being read: a connection that sends its bytes slowly cannot stretch either.
fn wait_for_browser(listener: &TcpListener, nonce: &str, cancel: &AtomicBool, timeout: Duration) -> Result<String, Problem> {
    let deadline = Instant::now() + timeout;
    let stopped = || {
        if cancel.load(Ordering::Relaxed) {
            Some(Problem::Cancelled)
        } else if Instant::now() >= deadline {
            Some(other("No answer came back from the browser. Try again."))
        } else {
            None
        }
    };
    loop {
        if let Some(problem) = stopped() {
            return Err(problem);
        }
        let (mut stream, peer) = match listener.accept() {
            Ok(connection) => connection,
            Err(_) => {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
        };
        if !peer.ip().is_loopback() {
            continue; // not from this computer: not answered at all
        }
        let _ = stream.set_nonblocking(false);
        // short reads, so the deadline and Cancel are seen between them
        let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
        // the request line is all that matters; read the head, at most 16 KB and ONE_REQUEST of it
        let opened = Instant::now();
        let mut head = Vec::new();
        let mut chunk = [0u8; 2048];
        let complete = loop {
            if let Some(problem) = stopped() {
                return Err(problem);
            }
            if head.windows(4).any(|w| w == b"\r\n\r\n") {
                break true;
            }
            if head.len() >= 16 * 1024 || opened.elapsed() >= ONE_REQUEST {
                break false;
            }
            match stream.read(&mut chunk) {
                Ok(0) => break false,
                Ok(n) => head.extend_from_slice(&chunk[..n]),
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                Err(_) => break false,
            }
        };
        if !complete {
            continue; // too slow, too long or broken off: dropped unanswered, the wait goes on
        }
        let head = String::from_utf8_lossy(&head);
        let mut words = head.lines().next().unwrap_or("").split(' ');
        let (method, target) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let value = |name: &str| query.split('&').find_map(|pair| pair.strip_prefix(name)?.strip_prefix('='));
        let reply = |stream: &mut std::net::TcpStream, status: &str, body: &str| {
            let _ = stream.write_all(
                format!(
                    "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            );
        };
        if method != "GET" || path != "/done" || value("n") != Some(nonce) {
            reply(&mut stream, "404 Not Found", "Not found.");
            continue;
        }
        reply(&mut stream, "200 OK", DONE_PAGE);
        if let Some(grant) = value("grant") {
            let plain = !grant.is_empty() && grant.len() <= 8192 && grant.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_');
            return if plain { Ok(grant.to_string()) } else { Err(other("The sign-in did not complete. Try again.")) };
        }
        return Err(match value("error") {
            Some("denied") => other("Sign-in was not completed on the Patreon page."),
            Some("patreon") | Some("patreon_unavailable") => other("Patreon could not complete the sign-in. Try again in a moment."),
            _ => other("The sign-in did not complete. Try again."),
        });
    }
}

/// Ask the server for a fresh licence with the stored session. Only when the server itself says
/// "sign in again" is the session file removed (the licence stays until it runs out), and only if
/// the file still holds the session that was sent; any other failure leaves both files as they
/// are. Two launchers renewing at once take turns (`lock_files`), so the second one sends the
/// session the first one has just stored.
pub fn renew(server: &Server, files: &Files, keys: &KeySet) -> Result<(), Problem> {
    let _lock = lock_files(files, LOCK_WAIT)?;
    let Some(session) = read_session(&files.session) else { return Err(Problem::SignInAgain) };
    match post(server, "refresh", serde_json::json!({ "session": session.session })) {
        Ok(answer) => store(files, keys, &answer, ij_license::now()),
        Err(Problem::SignInAgain) => {
            // something that does not take the lock (an older launcher) may have stored a newer
            // session meanwhile: that one is not ours to drop
            if read_session(&files.session).is_some_and(|now| now.session == session.session) {
                let _ = std::fs::remove_file(&files.session);
                Err(Problem::SignInAgain)
            } else {
                Err(other(RENEWED_ELSEWHERE))
            }
        }
        Err(problem) => Err(problem),
    }
}

/// Said when another launcher stored a new session while this one was being refused.
pub const RENEWED_ELSEWHERE: &str = "Another Topology Launcher renewed the licence at the same moment. Look again in a moment.";

/// Forget the account on this computer: the session file, and the Patreon licence in the licence
/// file (the file goes when nothing else is left in it; a genuinely damaged one goes too).
/// Licences from other sources stay. Returns how many of the two (session, Patreon licence) were
/// removed. A licence file that comes from a newer launcher or cannot be read just now is left
/// exactly as it is, and that is the `Err` (the session is gone either way). `wait` is how long
/// to wait for another launcher that is busy with the files (the window waits only briefly).
pub fn sign_out(files: &Files, keys: &KeySet, wait: Duration) -> Result<usize, Problem> {
    let _lock = lock_files(files, wait)?;
    let session = usize::from(patiently(|| std::fs::remove_file(&files.session)).is_ok());
    let before = match read_licence_file_patiently(&files.license) {
        Err(FileProblem::Missing) => return Ok(session),
        Err(FileProblem::Damaged) => return Ok(session + usize::from(patiently(|| std::fs::remove_file(&files.license)).is_ok())),
        Err(FileProblem::Newer) => return Err(other(NEWER_FILE)),
        Err(FileProblem::Unreadable) => return Err(other(FILE_BUSY)),
        Ok(tokens) => tokens,
    };
    let after = with_our_licence(&files.license, keys, None)?;
    let licence = if after.len() == before.len() {
        0
    } else if after.is_empty() {
        usize::from(patiently(|| std::fs::remove_file(&files.license)).is_ok())
    } else {
        usize::from(write_licences(&files.license, &after).is_ok())
    };
    Ok(session + licence)
}

/// Show an address in the user's default browser. Only ever called with an address `Server::allows`.
#[cfg(windows)]
pub fn open_in_browser(url: &str) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
    let wide = |s: &str| std::ffi::OsStr::new(s).encode_wide().chain(Some(0)).collect::<Vec<u16>>();
    let (verb, target) = (wide("open"), wide(url));
    // SAFETY: both strings are NUL-terminated and outlive the call; the other arguments are null.
    let result = unsafe {
        ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), target.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL)
    };
    result as usize > 32
}

#[cfg(not(windows))]
pub fn open_in_browser(_url: &str) -> bool {
    false
}

/// What the real sign-in hands to `sign_in`: the default browser, and only for an allowed address.
pub fn browser_for(server: &Server) -> impl Fn(&str) -> bool + '_ {
    move |url| server.allows(url) && open_in_browser(url)
}

/// A stand-in for the browser and the person in front of it, for end-to-end runs against a
/// local test server: it follows the redirects from `/start` to the launcher's `/done` by
/// itself, keeping cookies per host and port the way a browser would (the server binds
/// `/callback` to the browser that opened `/start` with one). It only ever talks to 127.0.0.1,
/// and only exists in test and `devtools` builds.
#[cfg(any(test, feature = "devtools"))]
pub fn fake_browser(url: &str) -> bool {
    let mut url = url.to_string();
    std::thread::spawn(move || {
        // (host:port, name, value)
        let mut jar: Vec<(String, String, String)> = Vec::new();
        for _ in 0..8 {
            let host = url.strip_prefix("http://").and_then(|r| r.split('/').next()).unwrap_or("").to_string();
            let cookie = jar.iter().filter(|(h, ..)| *h == host).map(|(_, n, v)| format!("{n}={v}")).collect::<Vec<_>>().join("; ");
            let Some((status, location, set)) = loopback_request(&url, &cookie) else { return };
            for line in set {
                let mut parts = line.split(';');
                let Some((name, value)) = parts.next().and_then(|p| p.trim().split_once('=')) else { continue };
                let gone = parts.any(|a| a.trim().eq_ignore_ascii_case("max-age=0"));
                jar.retain(|(h, n, _)| !(*h == host && n == name));
                if !gone {
                    jar.push((host.clone(), name.to_string(), value.to_string()));
                }
            }
            match location {
                Some(next) if (300..400).contains(&status) => url = next,
                _ => return,
            }
        }
    });
    true
}

/// A bare GET to an `http://127.0.0.1:<port>/...` address: (status, Location header).
#[cfg(test)]
pub fn loopback_get(url: &str) -> Option<(u16, Option<String>)> {
    loopback_request(url, "").map(|(status, location, _)| (status, location))
}

/// A GET to an `http://127.0.0.1:<port>/...` address with a Cookie header (when not empty):
/// (status, Location header, every Set-Cookie header).
#[cfg(any(test, feature = "devtools"))]
pub fn loopback_request(url: &str, cookie: &str) -> Option<(u16, Option<String>, Vec<String>)> {
    let rest = url.strip_prefix("http://127.0.0.1:")?;
    let (port, path) = rest.split_once('/').unwrap_or((rest, ""));
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port.parse::<u16>().ok()?)).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(20))).ok()?;
    let cookie = if cookie.is_empty() { String::new() } else { format!("Cookie: {cookie}\r\n") };
    stream.write_all(format!("GET /{path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{cookie}Connection: close\r\n\r\n").as_bytes()).ok()?;
    let mut answer = String::new();
    let _ = stream.read_to_string(&mut answer);
    let status = answer.split(' ').nth(1)?.parse().ok()?;
    let head = answer.split("\r\n\r\n").next()?;
    let header = |wanted: &str| {
        head.lines()
            .filter_map(|line| line.split_once(':').filter(|(name, _)| name.eq_ignore_ascii_case(wanted)).map(|(_, v)| v.trim().to_string()))
            .collect::<Vec<_>>()
    };
    Some((status, header("location").into_iter().next(), header("set-cookie")))
}

// ---------- tests ----------

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::ops::tests::Tmp;
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    use ed25519_dalek::{Signer, SigningKey};
    use std::{
        io::{BufRead, BufReader},
        sync::{Arc, Mutex},
    };

    const DAY: u64 = 86_400;

    /// A throwaway signing key that exists only in the test run.
    fn test_key() -> SigningKey {
        SigningKey::from_bytes(&[42u8; 32])
    }

    pub fn test_keys() -> KeySet {
        KeySet::empty().with("test", test_key().verifying_key().to_bytes())
    }

    /// A format 2 licence for Pulsar and KeySlice from `src`.
    fn signed_as(key: &SigningKey, kid: &str, src: &str, iat: u64, exp: u64, products: &[&str]) -> String {
        let ent: Vec<_> = products.iter().map(|p| serde_json::json!({ "p": p, "exp": exp })).collect();
        let payload = serde_json::json!({
            "v": 2, "typ": "topology.license", "kid": kid, "src": src, "sub": "patreon:001122334455667788990011", "iat": iat, "ent": ent,
        });
        let text = URL_SAFE_NO_PAD.encode(payload.to_string());
        format!("{text}.{}", URL_SAFE_NO_PAD.encode(key.sign(text.as_bytes()).to_bytes()))
    }

    fn signed_by(key: &SigningKey, kid: &str, iat: u64, exp: u64) -> String {
        signed_as(key, kid, SOURCE, iat, exp, &["pulsar", "keyslice"])
    }

    pub fn license(iat: u64, exp: u64) -> String {
        signed_by(&test_key(), "test", iat, exp)
    }

    /// A session file as the launcher writes it (wrapped for this Windows user).
    pub fn put_session(files: &Files, session: &str, name: &str, entitled: bool) {
        write_session(&files.session, &SessionFile { session: session.into(), name: name.into(), entitled, checked_at: 0 }).unwrap();
    }

    fn hex(text: &str) -> String {
        text.bytes().map(|b| format!("{b:02x}")).collect()
    }

    /// The licence file as the launcher writes it.
    fn licence_file(tokens: &[String]) -> String {
        serde_json::json!({ "v": 2, "tokens": tokens }).to_string()
    }

    pub fn files(tmp: &Tmp) -> Files {
        Files { license: tmp.0.join("user").join("license.json"), session: tmp.0.join("user").join("session.json") }
    }

    /// What the stand-in server does next.
    #[derive(Default)]
    pub struct Mood {
        pub entitled: bool,
        /// the browser comes back with this error instead of a grant
        pub deny: Option<&'static str>,
        /// answer every POST with this status and JSON error code
        pub fail: Option<(u16, &'static str)>,
        /// answer every POST with exactly this: (status line, content type, body). For answers
        /// that are not the server's own JSON: a proxy's error page, a bare 401.
        pub raw: Option<(&'static str, &'static str, &'static str)>,
        /// rotate the session, then answer { session, retry: true } (Patreon failed after the rotation)
        pub retry: bool,
        /// sign licences with a key the launcher does not have
        pub foreign_key: bool,
        /// write this `src` into licences instead of "patreon"
        pub source: Option<&'static str>,
        /// run just before a POST is answered (to change files behind the launcher's back)
        pub before_answer: Option<Box<dyn FnMut() + Send>>,
        /// the session it handed out last (the only one it accepts)
        pub current_session: String,
        pub counter: u32,
        /// "METHOD path" of every request
        pub hits: Vec<String>,
    }

    /// A stand-in for the licence server (the real one is a Netlify function, tested in the site
    /// repository against a stand-in Patreon): same routes, same answers, a throwaway key.
    pub struct FakeServer {
        pub server: Server,
        pub mood: Arc<Mutex<Mood>>,
    }

    impl FakeServer {
        pub fn start() -> FakeServer {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let server = Server { base: format!("http://{}/api/license", listener.local_addr().unwrap()) };
            let mood = Arc::new(Mutex::new(Mood { entitled: true, ..Default::default() }));
            let shared = mood.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { continue };
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut request = String::new();
                    if reader.read_line(&mut request).is_err() {
                        continue;
                    }
                    let mut length = 0usize;
                    let mut line = String::new();
                    while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
                        if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                            length = value.trim().parse().unwrap_or(0);
                        }
                        line.clear();
                    }
                    let mut body = vec![0u8; length];
                    let _ = reader.read_exact(&mut body);
                    let mut words = request.split(' ');
                    let (method, target) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
                    let (path, query) = target.split_once('?').unwrap_or((target, ""));
                    let mut mood = shared.lock().unwrap();
                    mood.hits.push(format!("{method} {path}"));
                    let (status, head, text) = answer(&mut mood, method, path, query, &body);
                    let _ = stream.write_all(
                        format!("HTTP/1.1 {status}\r\n{head}Content-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len()).as_bytes(),
                    );
                }
            });
            FakeServer { server, mood }
        }

        fn set(&self, change: impl FnOnce(&mut Mood)) {
            change(&mut self.mood.lock().unwrap());
        }
    }

    fn answer(mood: &mut Mood, method: &str, path: &str, query: &str, body: &[u8]) -> (String, String, String) {
        let json = |status: &str, value: serde_json::Value| (status.to_string(), "Content-Type: application/json\r\n".to_string(), value.to_string());
        let param = |name: &str| query.split('&').find_map(|p| p.strip_prefix(name)?.strip_prefix('=')).unwrap_or("").to_string();
        match (method, path) {
            ("GET", "/api/license/start") => {
                // Patreon's part is skipped: straight back to the launcher with its nonce, the
                // grant bound to the challenge
                let tail = match mood.deny {
                    Some(code) => format!("error={code}"),
                    None => format!("grant=G{}", param("challenge")),
                };
                let to = format!("http://127.0.0.1:{}/done?n={}&{tail}", param("port"), param("n"));
                ("302 Found".to_string(), format!("Location: {to}\r\n"), String::new())
            }
            ("POST", "/api/license/redeem") | ("POST", "/api/license/refresh") => {
                if let Some(hook) = mood.before_answer.as_mut() {
                    hook();
                }
                if let Some((status, content_type, body)) = mood.raw {
                    return (status.to_string(), format!("Content-Type: {content_type}\r\n"), body.to_string());
                }
                if let Some((status, code)) = mood.fail {
                    return json(&status.to_string(), serde_json::json!({ "error": code }));
                }
                let body: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
                if path.ends_with("redeem") {
                    let verifier = body["verifier"].as_str().unwrap_or("");
                    if body["grant"].as_str() != Some(&format!("G{}", release::sha256_hex(verifier.as_bytes()))) {
                        return json("400 Bad Request", serde_json::json!({ "error": "bad_grant" }));
                    }
                } else if mood.current_session.is_empty() || body["session"].as_str() != Some(&mood.current_session) {
                    return json("401 Unauthorized", serde_json::json!({ "error": "sign_in_again" }));
                }
                mood.counter += 1;
                mood.current_session = format!("session-{}", mood.counter);
                if mood.retry {
                    return json("200 OK", serde_json::json!({ "session": mood.current_session, "retry": true }));
                }
                let now = ij_license::now();
                let mut out = serde_json::json!({ "entitled": mood.entitled, "session": mood.current_session, "name": "Robin" });
                if mood.entitled {
                    out["license"] = if mood.foreign_key {
                        signed_by(&SigningKey::from_bytes(&[7u8; 32]), "next-year", now, now + 35 * DAY).into()
                    } else if let Some(src) = mood.source {
                        signed_as(&test_key(), "test", src, now, now + 35 * DAY, &["pulsar", "keyslice"]).into()
                    } else {
                        license(now, now + 35 * DAY).into()
                    };
                }
                json("200 OK", out)
            }
            _ => json("404 Not Found", serde_json::json!({ "error": "not_found" })),
        }
    }

    fn no_cancel() -> AtomicBool {
        AtomicBool::new(false)
    }

    fn sign_in_ok(fake: &FakeServer, files: &Files) {
        sign_in(&fake.server, files, &test_keys(), &fake_browser, &no_cancel(), Duration::from_secs(20)).unwrap();
    }

    fn renew_with(fake: &FakeServer, files: &Files) -> Result<(), Problem> {
        renew(&fake.server, files, &test_keys())
    }

    fn session_on_disk(files: &Files) -> String {
        read_session(&files.session).map(|s| s.session).unwrap_or_default()
    }

    #[test]
    fn only_topologyaudio_com_is_ever_asked() {
        assert_eq!(SERVER, "https://topologyaudio.com/api/license");
        assert_eq!(Server::official().base, "https://topologyaudio.com/api/license");
        assert_eq!(RENEW_NOTE, "Signed-in launchers renew the licence with topologyaudio.com when opened.");
        #[cfg(not(feature = "devtools"))]
        assert_eq!(Server::resolve(), Server::official());
        for good in ["https://topologyaudio.com/api/license/redeem", "https://topologyaudio.com", "https://topologyaudio.com/api/license/start?port=5000&challenge=ab"] {
            assert!(license_host_ok(good) && Server::official().allows(good), "{good}");
        }
        assert!(Server::official().allows(&Server::official().join_url()));
        for bad in [
            "http://topologyaudio.com/api/license/redeem",
            "https://www.topologyaudio.com/api/license/redeem",
            "https://topologyaudio.com.evil.example/api/license/redeem",
            "https://eviltopologyaudio.com/x",
            "https://topologyaudio.com@evil.example/x",
            "https://user@topologyaudio.com/x",
            "https://topologyaudio.com:8443/x",
            "https://topologyaudio.com:443/x",
            "https://TOPOLOGYAUDIO.com.evil.example/x",
            "https://evil.example/?https://topologyaudio.com/",
            "https://topologyaudio.com./x",
            "http://127.0.0.1:8080/api/license/redeem",
            "topologyaudio.com/api/license",
            // the old host: no launcher with licence code ever talked to it, and none will
            "https://ironjawaudio.com/api/license/redeem",
            "",
        ] {
            assert!(!license_host_ok(bad), "{bad}");
            assert!(!Server::official().allows(bad), "{bad}");
        }
        // a test server may use its own origin and nothing else
        let test = Server { base: "http://127.0.0.1:5000/api/license".into() };
        assert!(test.allows("http://127.0.0.1:5000/api/license/redeem"));
        assert!(!test.allows("http://127.0.0.1:5001/api/license/redeem"));
        assert!(!test.allows("http://localhost:5000/api/license/redeem"));
    }

    #[test]
    fn sign_in_end_to_end_with_a_fake_browser() {
        let tmp = Tmp::new();
        let files = files(&tmp);
        let fake = FakeServer::start();
        let before = Account::read(&files, &test_keys(), ij_license::now());
        assert_eq!((before.signed_in, before.license), (false, "missing"));
        assert!(!before.needs_renewal(ij_license::now()));

        sign_in_ok(&fake, &files);

        let now = ij_license::now();
        let account = Account::read(&files, &test_keys(), now);
        assert_eq!((account.signed_in, account.name.as_str(), account.entitled, account.license), (true, "Robin", true, "licensed"));
        assert!(matches!(account.days_left, Some(34 | 35)), "{:?}", account.days_left);
        assert!(!account.needs_renewal(now));
        assert_eq!(account.sentence(), format!("Signed in as Robin. KeySlice and Pulsar unlocked until {}.", ij_license::date_text(account.until.unwrap())));
        assert_eq!(account.products, ["keyslice", "pulsar"]);
        // what the plugins will see, through the same crate they use
        assert!(ij_license::load_from(&files.license, &test_keys(), now, ij_license::products::PULSAR).is_licensed());
        assert_eq!(ij_license::load_from(&files.license, &test_keys(), now, ij_license::products::COHORT), Status::NotIncluded);
        assert_eq!(fake.mood.lock().unwrap().hits, ["GET /api/license/start", "POST /api/license/redeem"]);
        // the session file holds the server's blob and the first name, nothing else of note
        let session: serde_json::Value = serde_json::from_slice(&std::fs::read(&files.session).unwrap()).unwrap();
        assert_eq!(session_on_disk(&files), "session-1");
        // on disk it is wrapped for this Windows user, not readable as it is
        #[cfg(windows)]
        {
            let raw = session["session"].as_str().unwrap();
            assert!(raw.starts_with("dpapi:") && !raw.contains("session-1") && !raw.contains(&hex("session-1")), "{raw}");
        }
        assert_eq!(session["name"], "Robin");
    }

    #[test]
    fn sign_in_without_a_premium_membership_keeps_the_session_and_writes_no_licence() {
        let tmp = Tmp::new();
        let files = files(&tmp);
        let fake = FakeServer::start();
        fake.set(|m| m.entitled = false);
        sign_in_ok(&fake, &files);
        let account = Account::read(&files, &test_keys(), ij_license::now());
        assert_eq!((account.signed_in, account.entitled, account.license), (true, false, "missing"));
        assert_eq!(account.sentence(), "Signed in as Robin. No active premium membership.");
        assert!(!files.license.exists());
        // it joins later: the next renewal brings the licence
        fake.set(|m| m.entitled = true);
        assert!(account.needs_renewal(ij_license::now()));
        renew_with(&fake, &files).unwrap();
        assert_eq!(Account::read(&files, &test_keys(), ij_license::now()).license, "licensed");
    }

    #[test]
    fn sign_in_problems_are_said_in_words_and_change_nothing() {
        let tmp = Tmp::new();
        let files = files(&tmp);
        let fake = FakeServer::start();
        let run = |browser: &dyn Fn(&str) -> bool, cancel: &AtomicBool, timeout_ms: u64| {
            sign_in(&fake.server, &files, &test_keys(), browser, cancel, Duration::from_millis(timeout_ms)).unwrap_err()
        };

        // refused on Patreon's page, and Patreon failing the exchange
        fake.set(|m| m.deny = Some("denied"));
        assert_eq!(run(&fake_browser, &no_cancel(), 20_000), other("Sign-in was not completed on the Patreon page."));
        fake.set(|m| m.deny = Some("patreon"));
        assert_eq!(run(&fake_browser, &no_cancel(), 20_000), other("Patreon could not complete the sign-in. Try again in a moment."));
        fake.set(|m| m.deny = None);
        // the browser never opens, or never comes back
        assert_eq!(run(&|_| false, &no_cancel(), 20_000), other("Could not open the browser."));
        assert_eq!(run(&|_| true, &no_cancel(), 300), other("No answer came back from the browser. Try again."));
        // Cancel
        let cancel = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(300));
                cancel.store(true, Ordering::Relaxed);
            });
            assert_eq!(run(&|_| true, &cancel, 20_000), Problem::Cancelled);
        });
        // the server's refusals
        for (status, code, said) in [
            (503, "not_configured", "Premium sign-in is not switched on yet."),
            (502, "patreon_unavailable", PATREON_DOWN),
            (400, "bad_grant", "The sign-in did not complete. Try again."),
            (500, "server_error", UNREACHABLE),
        ] {
            fake.set(|m| m.fail = Some((status, code)));
            assert_eq!(run(&fake_browser, &no_cancel(), 20_000), other(said));
        }
        fake.set(|m| m.fail = None);

        // a browser that brings back something that is not the grant this launcher asked for
        // (it has to know the nonce to be listened to at all)
        let with = |tail: &'static str| {
            move |url: &str| {
                let port = url.split("port=").nth(1).unwrap().split('&').next().unwrap().to_string();
                let n = url.split("&n=").nth(1).unwrap().to_string();
                std::thread::spawn(move || loopback_get(&format!("http://127.0.0.1:{port}/done?n={n}&{tail}")));
                true
            }
        };
        assert_eq!(run(&with("grant=Gsomeone-elses-grant"), &no_cancel(), 20_000), other("The sign-in did not complete. Try again."));
        assert_eq!(run(&with("grant=%3Cscript%3E"), &no_cancel(), 20_000), other("The sign-in did not complete. Try again."));
        assert_eq!(run(&with("something=else"), &no_cancel(), 20_000), other("The sign-in did not complete. Try again."));
        assert!(!files.any_exists(), "a failed sign-in wrote something");

        // nobody listening at all
        let nowhere = Server { base: "http://127.0.0.1:9/api/license".into() };
        std::fs::create_dir_all(files.session.parent().unwrap()).unwrap();
        put_session(&files, "x", "Robin", true);
        assert_eq!(renew(&nowhere, &files, &test_keys()).unwrap_err(), other(UNREACHABLE));
        assert!(files.session.exists(), "an unreachable server must not sign anyone out");
    }

    #[test]
    fn the_listener_answers_only_get_done_with_this_sign_ins_nonce() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let cancel = no_cancel();
        std::thread::scope(|scope| {
            let waiting = scope.spawn(|| wait_for_browser(&listener, "00112233aabbccdd", &cancel, Duration::from_secs(20)));
            let get = |path: &str| loopback_get(&format!("http://127.0.0.1:{port}{path}")).map(|(status, _)| status);
            // other paths and methods: 404, and the wait goes on
            assert_eq!(get("/favicon.ico"), Some(404));
            assert_eq!(get("/"), Some(404));
            assert_eq!(get("/done/extra?n=00112233aabbccdd&grant=abc"), Some(404));
            // the right path without the nonce, or with another one: not this sign-in's browser.
            // Neither a stray "error" nor a stray "grant" from something else on this computer ends the wait.
            assert_eq!(get("/done?grant=abc"), Some(404));
            assert_eq!(get("/done?error=denied"), Some(404));
            assert_eq!(get("/done?n=ffffffffffffffff&grant=abc"), Some(404));
            assert_eq!(get("/done?n=00112233aabbccd&grant=abc"), Some(404));
            assert_eq!(get("/done?n=00112233aabbccdd0&error=denied"), Some(404));
            assert_eq!(get("/done?nn=00112233aabbccdd&grant=abc"), Some(404));
            let mut post = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            post.write_all(b"POST /done?n=00112233aabbccdd&grant=abc HTTP/1.1\r\nHost: x\r\nContent-Length: 0\r\n\r\n").unwrap();
            let mut answer = String::new();
            let _ = post.read_to_string(&mut answer);
            assert!(answer.starts_with("HTTP/1.1 404"), "{answer}");
            assert!(!waiting.is_finished());
            // the one request that counts gets the plain page
            let mut done = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            done.write_all(b"GET /done?n=00112233aabbccdd&grant=abc-DEF_123&extra=1 HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
            let mut answer = String::new();
            let _ = done.read_to_string(&mut answer);
            assert!(answer.starts_with("HTTP/1.1 200") && answer.ends_with(DONE_PAGE) && answer.contains("text/plain"), "{answer}");
            assert_eq!(waiting.join().unwrap(), Ok("abc-DEF_123".to_string()));
        });
        // after that one request nothing listens there any more
        drop(listener);
        assert!(loopback_get(&format!("http://127.0.0.1:{port}/done?n=00112233aabbccdd&grant=late")).is_none());
    }

    #[test]
    fn a_trickled_request_cannot_stretch_the_deadline_or_block_cancel() {
        // a connection that sends one byte now and then, for far longer than the wait allows
        let trickle = |port: u16, stop: Arc<AtomicBool>| {
            std::thread::spawn(move || {
                let Ok(mut stream) = std::net::TcpStream::connect(("127.0.0.1", port)) else { return };
                for byte in b"GET /done?n=00112233aabbccdd&grant=".iter().cycle() {
                    if stop.load(Ordering::Relaxed) || stream.write_all(&[*byte]).is_err() {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            })
        };

        // 1. the overall deadline: 1.5 s means 1.5 s, whatever the connection does
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let slow = trickle(listener.local_addr().unwrap().port(), stop.clone());
        let started = Instant::now();
        let result = wait_for_browser(&listener, "00112233aabbccdd", &no_cancel(), Duration::from_millis(1500));
        assert_eq!(result, Err(other("No answer came back from the browser. Try again.")));
        assert!(started.elapsed() < Duration::from_millis(2500), "the wait ran {:?}", started.elapsed());
        stop.store(true, Ordering::Relaxed);
        let _ = slow.join();

        // 2. Cancel is seen while such a request is being read
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let slow = trickle(listener.local_addr().unwrap().port(), stop.clone());
        let cancel = AtomicBool::new(false);
        let started = Instant::now();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(700));
                cancel.store(true, Ordering::Relaxed);
            });
            assert_eq!(wait_for_browser(&listener, "00112233aabbccdd", &cancel, Duration::from_secs(60)), Err(Problem::Cancelled));
        });
        assert!(started.elapsed() < Duration::from_millis(1800), "cancel took {:?}", started.elapsed());
        stop.store(true, Ordering::Relaxed);
        let _ = slow.join();

        // 3. and the real browser still gets through while a slow connection is hanging on:
        //    the slow one is dropped after ONE_REQUEST, then the proper request is answered
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let stop = Arc::new(AtomicBool::new(false));
        let slow = trickle(port, stop.clone());
        std::thread::sleep(Duration::from_millis(200));
        let proper = std::thread::spawn(move || loopback_get(&format!("http://127.0.0.1:{port}/done?n=00112233aabbccdd&grant=real")));
        let result = wait_for_browser(&listener, "00112233aabbccdd", &no_cancel(), Duration::from_secs(30));
        assert_eq!(result, Ok("real".to_string()));
        stop.store(true, Ordering::Relaxed);
        let _ = slow.join();
        assert_eq!(proper.join().unwrap().map(|(status, _)| status), Some(200));
    }

    #[test]
    fn renewal_follows_the_rules_and_the_session_rotates() {
        let tmp = Tmp::new();
        let files = files(&tmp);
        let fake = FakeServer::start();
        sign_in_ok(&fake, &files);
        let now = ij_license::now();
        let read = |at: u64| Account::read(&files, &test_keys(), at);

        // fresh: nothing to do. A week old, or two weeks left, or run out: renew when opened.
        assert!(!read(now).needs_renewal(now));
        assert!(!read(now + 6 * DAY).needs_renewal(now + 6 * DAY));
        assert!(read(now + 8 * DAY).needs_renewal(now + 8 * DAY));
        let put = |iat: u64, exp: u64| std::fs::write(&files.license, licence_file(&[license(iat, exp)])).unwrap();
        put(now - DAY, now + 14 * DAY + 100);
        assert_eq!(read(now).days_left, Some(14));
        assert!(read(now).needs_renewal(now));
        put(now - DAY, now + 16 * DAY);
        assert!(!read(now).needs_renewal(now));
        put(now - 40 * DAY, now - 5 * DAY);
        let expired = read(now);
        assert_eq!(expired.license, "expired");
        assert!(expired.needs_renewal(now));
        assert!(expired.sentence().contains("ran out on"), "{}", expired.sentence());
        std::fs::write(&files.license, b"damaged").unwrap();
        assert!(read(now).needs_renewal(now));

        // renew: a new licence and a new session; the old session is spent
        let old_session = std::fs::read(&files.session).unwrap();
        renew_with(&fake, &files).unwrap();
        assert_eq!(read(now).license, "licensed");
        assert_ne!(std::fs::read(&files.session).unwrap(), old_session);
        renew_with(&fake, &files).unwrap();
        assert_eq!(fake.mood.lock().unwrap().current_session, "session-3");

        // the membership ends: still signed in, the licence already on disk runs its course
        fake.set(|m| m.entitled = false);
        renew_with(&fake, &files).unwrap();
        let lapsed = read(now);
        assert_eq!((lapsed.signed_in, lapsed.entitled, lapsed.license), (true, false, "licensed"));
        assert!(lapsed.sentence().starts_with("Signed in as Robin. No active premium membership. The licence on this computer runs until "));

        // Patreon unavailable: nothing changes, the user stays signed in
        fake.set(|m| m.fail = Some((502, "patreon_unavailable")));
        assert_eq!(renew_with(&fake, &files).unwrap_err(), other(PATREON_DOWN));
        assert!(read(now).signed_in);
        fake.set(|m| m.fail = None);

        // the server says the session is finished, in so many words: signed out of renewing, the licence stays
        std::fs::write(&files.session, &old_session).unwrap();
        assert_eq!(renew_with(&fake, &files).unwrap_err(), Problem::SignInAgain);
        assert!(!files.session.exists() && files.license.exists());
        assert_eq!(renew_with(&fake, &files).unwrap_err(), Problem::SignInAgain, "no session: nothing is sent");
        assert!(!read(now).needs_renewal(now), "signed out: a launcher that opens asks nobody");
    }

    #[test]
    fn only_the_servers_own_word_ends_a_session() {
        let tmp = Tmp::new();
        let files = files(&tmp);
        let fake = FakeServer::start();
        sign_in_ok(&fake, &files);
        let session = std::fs::read(&files.session).unwrap();
        let license = std::fs::read(&files.license).unwrap();

        // Answers that are not the licence server speaking: a proxy's page, a bare status, an
        // empty body, JSON without the code. None of them signs anyone out or changes a file.
        let html = "<html><body><h1>502 Bad Gateway</h1></body></html>";
        for raw in [
            ("401 Unauthorized", "text/html", "<html>Please log in to the hotel wifi</html>"),
            ("401 Unauthorized", "application/json", ""),
            ("401 Unauthorized", "application/json", "{}"),
            ("401 Unauthorized", "application/json", r#"{"error":"unauthorized"}"#),
            ("403 Forbidden", "text/plain", "Forbidden"),
            ("403 Forbidden", "application/json", r#"{"message":"sign_in_again"}"#),
            ("429 Too Many Requests", "text/plain", "rate limited"),
            ("500 Internal Server Error", "application/json", r#"{"error":"server_error"}"#),
            ("502 Bad Gateway", "text/html", html),
            ("503 Service Unavailable", "text/html", html),
            ("200 OK", "text/html", html),
            ("200 OK", "application/json", "[]"),
            ("200 OK", "application/json", r#"{"entitled":true}"#),
        ] {
            fake.set(|m| m.raw = Some(raw));
            assert_eq!(renew_with(&fake, &files).unwrap_err(), other(UNREACHABLE), "{raw:?}");
            assert_eq!(std::fs::read(&files.session).unwrap(), session, "{raw:?} changed the session");
            assert_eq!(std::fs::read(&files.license).unwrap(), license, "{raw:?} changed the licence");
        }
        // the explicit code, and only that, ends the session (whatever status it comes with)
        fake.set(|m| m.raw = Some(("401 Unauthorized", "application/json", r#"{"error":"sign_in_again"}"#)));
        assert_eq!(renew_with(&fake, &files).unwrap_err(), Problem::SignInAgain);
        assert!(!files.session.exists());
        assert_eq!(std::fs::read(&files.license).unwrap(), license, "the licence stays until it runs out");
    }

    #[test]
    fn a_rotated_session_is_kept_even_when_the_rest_of_the_answer_is_no_use() {
        let tmp = Tmp::new();
        let files = files(&tmp);
        let fake = FakeServer::start();
        sign_in_ok(&fake, &files);
        assert_eq!(session_on_disk(&files), "session-1");
        let license = std::fs::read(&files.license).unwrap();

        // Patreon failed after the server had rotated the token: { session, retry: true }
        fake.set(|m| m.retry = true);
        assert_eq!(renew_with(&fake, &files).unwrap_err(), other(PATREON_DOWN));
        assert_eq!(session_on_disk(&files), "session-2", "the new session was stored before anything else was looked at");
        assert_eq!(std::fs::read(&files.license).unwrap(), license);
        let account = Account::read(&files, &test_keys(), ij_license::now());
        assert_eq!((account.signed_in, account.name.as_str(), account.entitled), (true, "Robin", true), "name and membership as last known");
        // the next try uses the session that was kept, and works
        fake.set(|m| m.retry = false);
        renew_with(&fake, &files).unwrap();
        assert_eq!(session_on_disk(&files), "session-3");

        // the same at sign-in: signed in, nothing known about the membership yet
        let fresh = Tmp::new();
        let fresh_files = super::tests::files(&fresh);
        fake.set(|m| m.retry = true);
        let result = sign_in(&fake.server, &fresh_files, &test_keys(), &fake_browser, &no_cancel(), Duration::from_secs(20));
        assert_eq!(result.unwrap_err(), other(PATREON_DOWN));
        assert_eq!(session_on_disk(&fresh_files), "session-4");
        assert!(!fresh_files.license.exists());
        assert!(Account::read(&fresh_files, &test_keys(), ij_license::now()).needs_renewal(ij_license::now()));
    }

    #[test]
    fn a_licence_that_does_not_verify_never_replaces_the_one_on_disk() {
        let tmp = Tmp::new();
        let files = files(&tmp);
        let fake = FakeServer::start();
        sign_in_ok(&fake, &files);
        let good = std::fs::read(&files.license).unwrap();

        // the server now signs with a key this launcher does not have
        fake.set(|m| m.foreign_key = true);
        assert_eq!(renew_with(&fake, &files).unwrap_err(), other(CANNOT_CHECK));
        assert_eq!(std::fs::read(&files.license).unwrap(), good, "the working licence was overwritten");
        assert_eq!(session_on_disk(&files), "session-2", "the session is still kept");
        assert!(ij_license::load_from(&files.license, &test_keys(), ij_license::now(), "pulsar").is_licensed());

        // with no licence on disk yet, none is written either
        let fresh = Tmp::new();
        let fresh_files = super::tests::files(&fresh);
        let result = sign_in(&fake.server, &fresh_files, &test_keys(), &fake_browser, &no_cancel(), Duration::from_secs(20));
        assert_eq!(result.unwrap_err(), other(CANNOT_CHECK));
        assert!(!fresh_files.license.exists() && fresh_files.session.exists());
        // and a launcher with no keys at all accepts nothing
        fake.set(|m| m.foreign_key = false);
        assert_eq!(renew(&fake.server, &fresh_files, &KeySet::empty()).unwrap_err(), other(CANNOT_CHECK));
        assert!(!fresh_files.license.exists());
    }

    #[test]
    fn sign_out_removes_both_files_and_nothing_else() {
        let tmp = Tmp::new();
        let files = files(&tmp);
        let fake = FakeServer::start();
        sign_in_ok(&fake, &files);
        let other_file = files.session.with_file_name("launcher.json");
        std::fs::write(&other_file, b"{}").unwrap();
        let hits = fake.mood.lock().unwrap().hits.len();
        assert_eq!(sign_out(&files, &test_keys(), LOCK_WAIT), Ok(2));
        assert!(!files.any_exists() && other_file.exists());
        assert_eq!(sign_out(&files, &test_keys(), LOCK_WAIT), Ok(0));
        assert_eq!(fake.mood.lock().unwrap().hits.len(), hits, "signing out is local: nothing is sent");
        let account = Account::read(&files, &test_keys(), ij_license::now());
        assert_eq!(account.sentence(), "Not signed in. Premium plugins unlock with a Patreon membership.");

        // a launcher that cannot check the Patreon licence (another key) still removes it, and a
        // damaged licence file goes too
        sign_in_ok(&fake, &files);
        assert_eq!(sign_out(&files, &KeySet::empty(), LOCK_WAIT), Ok(2));
        assert!(!files.any_exists());
        std::fs::create_dir_all(files.license.parent().unwrap()).unwrap();
        std::fs::write(&files.license, b"damaged").unwrap();
        assert_eq!(sign_out(&files, &test_keys(), LOCK_WAIT), Ok(1));
        assert!(!files.license.exists());
    }

    #[test]
    fn licences_from_other_sources_are_never_touched() {
        let tmp = Tmp::new();
        let files = files(&tmp);
        let fake = FakeServer::start();
        let now = ij_license::now();
        // already on this computer: a one-time Cohort purchase from a shop, and a token from a
        // source signed with a key this launcher does not know yet
        let shop = signed_as(&test_key(), "test", "lemonsqueezy", now - DAY, 4_102_444_800, &["cohort"]);
        let newer = signed_as(&SigningKey::from_bytes(&[9u8; 32]), "2031a", "cohort-tier", now, now + 30 * DAY, &["cohort"]);
        std::fs::create_dir_all(files.license.parent().unwrap()).unwrap();
        std::fs::write(&files.license, licence_file(&[shop.clone(), newer.clone()])).unwrap();
        let before = Account::read(&files, &test_keys(), now);
        assert_eq!((before.license, before.products.as_slice()), ("missing", &["cohort".to_string()][..]));
        assert_eq!(before.sentence(), "Not signed in. Premium plugins unlock with a Patreon membership.");

        // signing in adds the Patreon licence next to them; renewing replaces only that one
        sign_in_ok(&fake, &files);
        let tokens = ij_license::read_tokens(&files.license).unwrap();
        assert_eq!(tokens.len(), 3);
        assert_eq!(&tokens[..2], &[shop.clone(), newer.clone()]);
        renew_with(&fake, &files).unwrap();
        let after = ij_license::read_tokens(&files.license).unwrap();
        assert_eq!(after.len(), 3);
        assert_eq!(&after[..2], &[shop.clone(), newer.clone()]);
        assert_eq!(after.iter().filter(|t| ij_license::claimed_source(t).as_deref() == Some(SOURCE)).count(), 1, "one Patreon licence, replaced in place");
        let account = Account::read(&files, &test_keys(), now);
        assert_eq!(account.products, ["cohort", "keyslice", "pulsar"]);
        assert!(account.sentence().starts_with("Signed in as Robin. KeySlice and Pulsar unlocked until "), "the sentence is about the Patreon licence: {}", account.sentence());
        for product in ["cohort", "pulsar", "keyslice"] {
            assert!(ij_license::load_from(&files.license, &test_keys(), now, product).is_licensed(), "{product}");
        }

        // a licence that says it comes from somewhere else is not taken from the Patreon route
        fake.set(|m| m.source = Some("lemonsqueezy"));
        assert_eq!(renew_with(&fake, &files).unwrap_err(), other(CANNOT_CHECK));
        assert_eq!(ij_license::read_tokens(&files.license).unwrap(), after);
        fake.set(|m| m.source = None);

        // signing out takes the Patreon licence and leaves the rest
        assert_eq!(sign_out(&files, &test_keys(), LOCK_WAIT), Ok(2));
        assert_eq!(ij_license::read_tokens(&files.license).unwrap(), [shop, newer]);
        assert!(ij_license::load_from(&files.license, &test_keys(), now, "cohort").is_licensed());
        assert_eq!(ij_license::load_from(&files.license, &test_keys(), now, "pulsar"), Status::NotIncluded);
    }

    #[test]
    fn a_full_licence_file_makes_room_for_ours_by_dropping_what_nobody_can_check() {
        let tmp = Tmp::new();
        let files = files(&tmp);
        let fake = FakeServer::start();
        let now = ij_license::now();
        let checked = signed_as(&test_key(), "test", "lemonsqueezy", now, now + DAY, &["cohort"]);
        let mut tokens = vec![checked.clone()];
        tokens.extend((0..ij_license::MAX_TOKENS - 1).map(|i| signed_as(&SigningKey::from_bytes(&[9u8; 32]), "2031a", &format!("src{i}"), now, now + DAY, &["x"])));
        std::fs::create_dir_all(files.license.parent().unwrap()).unwrap();
        std::fs::write(&files.license, licence_file(&tokens)).unwrap();
        sign_in_ok(&fake, &files);
        let after = ij_license::read_tokens(&files.license).unwrap();
        assert_eq!(after.len(), ij_license::MAX_TOKENS);
        assert_eq!(after[0], checked, "the token this launcher can check stays");
        assert!(!after.contains(&tokens[1]), "the first unchecked one made room");
        assert!(ij_license::load_from(&files.license, &test_keys(), now, "pulsar").is_licensed());
    }

    #[test]
    fn a_clock_that_is_behind_is_said_so_and_not_renewed_against() {
        let tmp = Tmp::new();
        let files = files(&tmp);
        let now = ij_license::now();
        std::fs::create_dir_all(files.license.parent().unwrap()).unwrap();
        std::fs::write(&files.license, licence_file(&[license(now + 3 * DAY, now + 38 * DAY)])).unwrap();
        put_session(&files, "opaque", "Robin", true);
        let account = Account::read(&files, &test_keys(), now);
        assert_eq!(account.license, "clock");
        assert!(account.sentence().starts_with("This computer's clock is behind"), "{}", account.sentence());
        assert!(!account.needs_renewal(now));
        assert_eq!(ij_license::load_from(&files.license, &test_keys(), now, "pulsar"), Status::ClockBehind);
        // a little behind (within a day) is fine
        assert_eq!(Account::read(&files, &test_keys(), now + 2 * DAY + 1).license, "licensed");
    }

    #[test]
    fn a_licence_file_from_a_newer_launcher_is_never_overwritten_or_deleted() {
        let tmp = Tmp::new();
        let files = files(&tmp);
        let fake = FakeServer::start();
        sign_in_ok(&fake, &files);
        let now = ij_license::now();
        let shop = signed_as(&test_key(), "test", "lemonsqueezy", now, 4_102_444_800, &["cohort"]);
        for newer in [
            serde_json::json!({ "v": 3, "tokens": [shop.clone()], "more": "fields" }).to_string(),
            serde_json::json!({ "v": 2, "tokens": vec![shop.clone(); ij_license::MAX_TOKENS + 1] }).to_string(),
        ] {
            std::fs::write(&files.license, &newer).unwrap();
            // renewing: the new session is kept, the file is left exactly as it is, the user is told
            assert_eq!(renew_with(&fake, &files).unwrap_err(), other(NEWER_FILE));
            assert_eq!(std::fs::read_to_string(&files.license).unwrap(), newer);
            assert!(read_session(&files.session).is_some());
            assert_eq!(Account::read(&files, &test_keys(), now).sentence(), "Signed in as Robin. This launcher cannot check the licence. Get the newest launcher.");
            // signing out: the session goes, the file stays
            assert_eq!(sign_out(&files, &test_keys(), LOCK_WAIT), Err(other(NEWER_FILE)));
            assert!(!files.session.exists());
            assert_eq!(std::fs::read_to_string(&files.license).unwrap(), newer);
            sign_in_ok_keeping(&fake, &files);
        }
    }

    /// A sign-in that is expected to leave the licence file alone (it may answer NEWER_FILE).
    fn sign_in_ok_keeping(fake: &FakeServer, files: &Files) {
        let result = sign_in(&fake.server, files, &test_keys(), &fake_browser, &no_cancel(), Duration::from_secs(20));
        assert!(matches!(result, Ok(()) | Err(Problem::Other(_))), "{result:?}");
        assert!(read_session(&files.session).is_some());
    }

    #[cfg(windows)]
    #[test]
    fn a_licence_file_that_is_in_use_is_waited_for_and_never_replaced() {
        let tmp = Tmp::new();
        let files = files(&tmp);
        let fake = FakeServer::start();
        let now = ij_license::now();
        let shop = signed_as(&test_key(), "test", "lemonsqueezy", now, 4_102_444_800, &["cohort"]);
        std::fs::create_dir_all(files.license.parent().unwrap()).unwrap();
        std::fs::write(&files.license, licence_file(&[shop.clone()])).unwrap();
        sign_in_ok(&fake, &files);
        let before = std::fs::read(&files.license).unwrap();

        // held for longer than the launcher retries: nothing is written, the user is told to try again
        let held = std::fs::OpenOptions::new().read(true).write(true).open(&files.license).unwrap();
        held.lock().unwrap();
        assert_eq!(renew_with(&fake, &files).unwrap_err(), other(FILE_BUSY));
        assert_eq!(sign_out(&files, &test_keys(), LOCK_WAIT), Err(other(FILE_BUSY)));
        held.unlock().unwrap();
        drop(held);
        assert_eq!(std::fs::read(&files.license).unwrap(), before, "the file in use was not touched");

        // held only briefly: the launcher waits it out and both licences are there afterwards
        sign_in_ok(&fake, &files);
        let held = std::fs::OpenOptions::new().read(true).write(true).open(&files.license).unwrap();
        held.lock().unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            held.unlock().unwrap();
        });
        renew_with(&fake, &files).unwrap();
        release.join().unwrap();
        let tokens = ij_license::read_tokens(&files.license).unwrap();
        assert_eq!(tokens.len(), 2);
        assert_eq!(tokens[0], shop, "the other source's licence survived");
    }

    #[test]
    fn two_launchers_renewing_at_once_take_turns() {
        let tmp = Tmp::new();
        let files = files(&tmp);
        let fake = FakeServer::start();
        sign_in_ok(&fake, &files);
        assert_eq!(session_on_disk(&files), "session-1");
        // the server rotates the session on every renewal and refuses the old one: without the
        // lock both would send session-1 and one of them would be told to sign in again
        let results: Vec<Result<(), Problem>> = std::thread::scope(|scope| {
            let a = scope.spawn(|| renew_with(&fake, &files));
            let b = scope.spawn(|| renew_with(&fake, &files));
            vec![a.join().unwrap(), b.join().unwrap()]
        });
        assert_eq!(results, [Ok(()), Ok(())]);
        assert_eq!(session_on_disk(&files), "session-3");
        assert!(Account::read(&files, &test_keys(), ij_license::now()).signed_in);

        // a launcher that finds the files busy for longer than it waits says so and changes nothing
        let _held = lock_files(&files, LOCK_WAIT).unwrap();
        assert_eq!(lock_files(&files, Duration::from_millis(300)).err(), Some(other(BUSY)));
        assert_eq!(sign_out(&files, &test_keys(), Duration::from_millis(300)), Err(other(BUSY)));
        assert_eq!(session_on_disk(&files), "session-3");
    }

    #[test]
    fn a_refused_session_is_only_dropped_if_it_is_still_the_one_on_disk() {
        let tmp = Tmp::new();
        let files = files(&tmp);
        let fake = FakeServer::start();
        sign_in_ok(&fake, &files);
        // while the server refuses session-1, something that does not take the lock (an older
        // launcher) stores a newer session: that one stays
        let behind = files.clone();
        fake.set(move |m| {
            m.fail = Some((401, "sign_in_again"));
            m.before_answer = Some(Box::new(move || put_session(&behind, "session-from-elsewhere", "Robin", true)));
        });
        assert_eq!(renew_with(&fake, &files).unwrap_err(), other(RENEWED_ELSEWHERE));
        assert_eq!(session_on_disk(&files), "session-from-elsewhere");
        // with nobody else writing, the refused session is dropped as before
        fake.set(|m| m.before_answer = None);
        assert_eq!(renew_with(&fake, &files).unwrap_err(), Problem::SignInAgain);
        assert!(!files.session.exists());
    }

    #[test]
    fn a_session_file_from_another_computer_or_user_is_useless_here() {
        let tmp = Tmp::new();
        let files = files(&tmp);
        let fake = FakeServer::start();
        sign_in_ok(&fake, &files);
        assert_eq!(session_on_disk(&files), "session-1", "it round-trips for this user");
        let hits = fake.mood.lock().unwrap().hits.len();
        // a blob this user cannot unwrap here: wrapped with other entropy (as another program, or
        // another user or computer, would have), a damaged blob, a session stored unwrapped
        let foreign = dpapi(b"session-1", true, b"somewhere else").unwrap();
        let foreign_hex: String = foreign.iter().map(|b| format!("{b:02x}")).collect();
        let mut cases = vec![format!("dpapi:{foreign_hex}"), "dpapi:00ff".to_string(), "dpapi:xyz".to_string()];
        if cfg!(windows) {
            cases.push("session-1".to_string());
        }
        for stored in cases {
            std::fs::write(&files.session, serde_json::json!({ "session": stored, "name": "Robin", "entitled": true }).to_string()).unwrap();
            let account = Account::read(&files, &test_keys(), ij_license::now());
            assert!(!account.signed_in, "{stored}");
            assert_eq!(renew_with(&fake, &files).unwrap_err(), Problem::SignInAgain, "{stored}");
        }
        assert_eq!(fake.mood.lock().unwrap().hits.len(), hits, "nothing was sent with a session that could not be unwrapped");
        // signing in again writes a fresh one that works
        sign_in_ok(&fake, &files);
        renew_with(&fake, &files).unwrap();
    }
}
