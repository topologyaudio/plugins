//! The only network code in the launcher: "check for updates".
//!
//! It reads one small list published with each GitHub release and, when asked to, downloads a
//! plugin's zip from that release. Nothing connects unless the user asks (or has switched on
//! "check when the launcher opens"), and the only thing sent is a plain HTTPS GET with the
//! User-Agent "IronJaw-Launcher/<version>" (unchanged by the rename: servers may know it).
//!
//! Trust is HTTPS to GitHub plus the SHA-256 in the list:
//! - the list URL is fixed, and every download URL must start with the release download prefix;
//!   only test builds (`cfg(test)`, or the `devtools` cargo feature that release packaging never
//!   enables) can point it at a local server. No flag or environment variable does in a normal build;
//! - every field of the list is validated before use (see `parse_list`);
//! - a zip is read fully into memory once, its length and SHA-256 are compared with the list, and
//!   the same buffer is what gets unpacked (`Payload::from_plugin_zip`). A cache file is only a
//!   shortcut for the download: it goes through exactly the same check, so the elevated install
//!   step never has to trust what the unelevated window wrote there.
use crate::payload::{safe_rel_path, split_prefix};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};

/// The list this launcher reads. Not "manifest.json": that name is what launcher 0.2.1 (IronJaw
/// Launcher) reads through the old address, which GitHub redirects here, and 0.2.1 refuses a whole
/// list in which any name lacks the "IronJaw " prefix. Each release therefore carries this list for
/// 0.4.0 and later, and a "manifest.json" with no plugins that only tells 0.2.1 a newer launcher is out.
pub const LIST_URL: &str = "https://github.com/topologyaudio/plugins/releases/latest/download/topology-manifest.json";
pub const DOWNLOAD_PREFIX: &str = "https://github.com/topologyaudio/plugins/releases/download/";
/// The repository's address before it moved (GitHub redirects it). Lists published before the
/// move carry download URLs under this prefix, so it stays allowed next to the new one.
pub const OLD_DOWNLOAD_PREFIX: &str = "https://github.com/ironjawaudio/ironjaw/releases/download/";
/// Opened in the browser when a newer launcher exists. The launcher never replaces itself.
pub const RELEASES_PAGE: &str = "https://github.com/topologyaudio/plugins/releases/latest";

pub const MAX_LIST_BYTES: u64 = 256 * 1024;
pub const MAX_ZIP_BYTES: u64 = 200 * 1024 * 1024;
const MAX_PLUGINS: usize = 64;

pub const UNREACHABLE: &str =
    "Could not reach GitHub. The plugins inside this launcher still install without a connection.";
pub const TOO_OLD: &str = "This launcher is too old to read the update list. Get the newest launcher.";

/// Where the list and the downloads come from.
#[derive(Clone, Debug, PartialEq)]
pub struct Endpoint {
    pub list_url: String,
    /// every download URL must start with one of these
    pub download_prefixes: Vec<String>,
}

impl Endpoint {
    pub fn official() -> Endpoint {
        Endpoint {
            list_url: LIST_URL.to_string(),
            download_prefixes: vec![DOWNLOAD_PREFIX.to_string(), OLD_DOWNLOAD_PREFIX.to_string()],
        }
    }

    /// What this build talks to: always GitHub, except in a `devtools` build with both
    /// `IJ_LAUNCHER_LIST_URL` and `IJ_LAUNCHER_DOWNLOAD_PREFIX` set (local test server).
    pub fn resolve() -> Endpoint {
        #[cfg(feature = "devtools")]
        if let (Ok(list_url), Ok(download_prefix)) =
            (std::env::var("IJ_LAUNCHER_LIST_URL"), std::env::var("IJ_LAUNCHER_DOWNLOAD_PREFIX"))
        {
            return Endpoint { list_url, download_prefixes: vec![download_prefix] };
        }
        Endpoint::official()
    }

    /// Plain http is only ever possible for a test endpoint.
    fn https_only(&self) -> bool {
        self.list_url.starts_with("https://") && self.download_prefixes.iter().all(|p| p.starts_with("https://"))
    }

    pub fn prefixes(&self) -> Vec<&str> {
        self.download_prefixes.iter().map(String::as_str).collect()
    }
}

/// A failed request: `message` is for the user, `detail` is the technical reason for the log.
#[derive(Clone, Debug)]
pub struct NetError {
    pub message: String,
    pub detail: String,
}

impl NetError {
    fn plain(message: impl Into<String>) -> NetError {
        NetError { message: message.into(), detail: String::new() }
    }
    /// One line with the technical reason attached, for the log.
    pub fn full(&self) -> String {
        if self.detail.is_empty() {
            self.message.clone()
        } else {
            format!("{} ({})", self.message, self.detail)
        }
    }
}

// ---------- the list ----------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReleasePlugin {
    pub slug: String,
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub version: String,
    pub url: String,
    pub bytes: u64,
    pub sha256: String,
    /// A premium plugin: anyone may install it, and it shows its own lock screen until the user
    /// has a licence (see docs/licensing.md). Absent in lists written before 0.3.0.
    #[serde(default)]
    pub premium: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReleaseList {
    pub version: String,
    /// newest launcher, when the list names one with a readable version
    pub launcher_version: Option<String>,
    pub plugins: Vec<ReleasePlugin>,
}

impl ReleaseList {
    pub fn plugin(&self, slug: &str) -> Option<&ReleasePlugin> {
        self.plugins.iter().find(|p| p.slug == slug)
    }
}

#[derive(Deserialize)]
struct RawList {
    #[serde(default)]
    version: String,
    #[serde(default)]
    launcher: Option<RawLauncher>,
    #[serde(default)]
    plugins: Vec<ReleasePlugin>,
}

#[derive(Deserialize)]
struct RawLauncher {
    #[serde(default)]
    version: String,
}

/// `^[a-z0-9-]{1,40}$`
pub fn slug_ok(slug: &str) -> bool {
    (1..=40).contains(&slug.len())
        && slug.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

/// "Topology <something>" (or "IronJaw <something>", the names before the rename): letters,
/// digits, space, dot and hyphen only, at most 48 characters, and usable as a Windows file name as
/// it stands. This is what keeps every bundle the launcher writes or deletes inside those names.
pub fn name_ok(name: &str) -> bool {
    name.len() <= 48
        && split_prefix(name).is_some()
        && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b' ' || c == b'.' || c == b'-')
        && !name.contains("  ")
        && safe_rel_path(name).is_ok_and(|parts| parts.len() == 1)
}

/// Digits and dots: "0.2.0".
pub fn version_ok(version: &str) -> bool {
    (1..=24).contains(&version.len())
        && version.split('.').all(|part| !part.is_empty() && part.len() <= 9 && part.bytes().all(|c| c.is_ascii_digit()))
}

pub fn sha256_ok(hex: &str) -> bool {
    hex.len() == 64 && hex.bytes().all(|c| c.is_ascii_hexdigit())
}

/// A download URL is one of the fixed prefixes followed by a plain path (see `url_ok`).
pub fn url_allowed(url: &str, prefixes: &[&str]) -> bool {
    prefixes.iter().any(|prefix| url_ok(url, prefix))
}

/// A download URL is the fixed prefix followed by a plain path (no query, no "..", no odd characters).
pub fn url_ok(url: &str, prefix: &str) -> bool {
    let Some(rest) = url.strip_prefix(prefix) else { return false };
    (1..=200).contains(&rest.len())
        && rest.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_' | b'/' | b'+'))
        && !rest.contains("..")
        && !rest.starts_with('/')
        && !rest.contains("//")
}

fn kind_ok(kind: &str) -> bool {
    (1..=40).contains(&kind.len())
        && kind.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b' ' | b'-' | b'.' | b'/' | b'+' | b'&'))
}

/// Read and validate the release list. Unknown fields are ignored; a list from a newer schema,
/// or one with any field that is not exactly as expected, is refused as a whole.
pub fn parse_list(bytes: &[u8], download_prefixes: &[&str]) -> Result<ReleaseList, String> {
    let invalid = |why: &str| format!("The update list is not valid ({why}). Nothing was changed.");
    if bytes.len() as u64 > MAX_LIST_BYTES {
        return Err(invalid("too large"));
    }
    let value: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| invalid("not JSON"))?;
    match value.get("schema").and_then(|s| s.as_u64()) {
        Some(1) => {}
        Some(n) if n > 1 => return Err(TOO_OLD.to_string()),
        _ => return Err(invalid("no schema number")),
    }
    let raw: RawList = serde_json::from_value(value).map_err(|_| invalid("unexpected shape"))?;
    if raw.plugins.len() > MAX_PLUGINS {
        return Err(invalid("too many plugins"));
    }
    let mut slugs = HashSet::new();
    let mut names = HashSet::new();
    let mut plugins = Vec::new();
    for mut p in raw.plugins {
        let bad = |field: &str| invalid(&format!("bad {field} for \"{}\"", p.slug.chars().take(40).collect::<String>()));
        if !slug_ok(&p.slug) {
            return Err(invalid("bad plugin id"));
        }
        if !name_ok(&p.name) {
            return Err(bad("name"));
        }
        if !kind_ok(&p.kind) {
            return Err(bad("type"));
        }
        if !version_ok(&p.version) {
            return Err(bad("version"));
        }
        if !sha256_ok(&p.sha256) {
            return Err(bad("checksum"));
        }
        if p.bytes == 0 || p.bytes > MAX_ZIP_BYTES {
            return Err(bad("size"));
        }
        if !url_allowed(&p.url, download_prefixes) {
            return Err(bad("download address"));
        }
        if !slugs.insert(p.slug.clone()) || !names.insert(p.name.to_ascii_lowercase()) {
            return Err(bad("repeated entry"));
        }
        p.sha256 = p.sha256.to_ascii_lowercase();
        plugins.push(p);
    }
    Ok(ReleaseList {
        version: if version_ok(&raw.version) { raw.version } else { String::new() },
        launcher_version: raw.launcher.map(|l| l.version).filter(|v| version_ok(v)),
        plugins,
    })
}

// ---------- HTTP ----------

fn agent(endpoint: &Endpoint, overall: Duration) -> ureq::Agent {
    http_agent(endpoint.https_only(), overall, true)
}

/// The one HTTP client setup of the launcher (also used by account.rs for the licence server):
/// Windows' own TLS, no proxy from the environment, a plain User-Agent, no automatic redirects.
/// `status_as_error` false hands 4xx and 5xx answers back to the caller instead of failing.
pub(crate) fn http_agent(https_only: bool, overall: Duration, status_as_error: bool) -> ureq::Agent {
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
    // Windows' own TLS and certificate store
    let tls = TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build();
    ureq::Agent::config_builder()
        .https_only(https_only)
        .http_status_as_error(status_as_error)
        .tls_config(tls)
        // no proxy from the environment: nothing outside the program decides where it connects
        .proxy(None)
        .user_agent(concat!("IronJaw-Launcher/", env!("CARGO_PKG_VERSION")))
        // redirects are followed by `get` itself, one checked hop at a time
        .max_redirects(0)
        .timeout_resolve(Some(Duration::from_secs(10)))
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_global(Some(overall))
        .build()
        .new_agent()
}

const MAX_HOPS: usize = 5;

/// Why a GET gave nothing: more bytes than allowed (announced or actually sent), or anything else.
#[derive(Debug)]
enum GetError {
    TooLarge(String),
    Failed(String),
}

impl From<String> for GetError {
    fn from(detail: String) -> GetError {
        GetError::Failed(detail)
    }
}
impl From<&str> for GetError {
    fn from(detail: &str) -> GetError {
        GetError::Failed(detail.to_string())
    }
}

/// "https://host" of an absolute URL: the scheme and the authority, without path or query.
pub(crate) fn origin(url: &str) -> Option<&str> {
    let start = url.find("://")? + 3;
    let end = url[start..].find(['/', '?', '#']).map(|i| start + i).unwrap_or(url.len());
    (end > start).then(|| &url[..end])
}

/// A hop the official endpoint may make: https, and the host is exactly github.com or a
/// subdomain of githubusercontent.com (release assets are served from there). No user name,
/// no port, nothing unusual in the host.
pub fn github_host_ok(url: &str) -> bool {
    let Some(host) = origin(url).and_then(|o| o.strip_prefix("https://")) else { return false };
    if !host.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'.' || c == b'-') {
        return false; // rules out "user@host", "host:port" and anything odd
    }
    let host = host.to_ascii_lowercase();
    host == "github.com" || host.ends_with(".githubusercontent.com")
}

/// Every request, the first one and each redirect, has to pass this. A test endpoint (only
/// possible under `cfg(test)` or the `devtools` feature) may also talk to its own server.
fn hop_allowed(endpoint: &Endpoint, url: &str) -> bool {
    if github_host_ok(url) {
        return true;
    }
    let local = (*endpoint != Endpoint::official()).then(|| origin(&endpoint.list_url)).flatten();
    local.is_some_and(|own| origin(url) == Some(own))
}

/// Where a redirect leads, given the URL that answered with it.
fn redirect_target(from: &str, location: &str) -> Option<String> {
    if location.contains("://") {
        Some(location.to_string())
    } else if let Some(rest) = location.strip_prefix("//") {
        Some(format!("{}//{rest}", &from[..from.find("://")? + 1]))
    } else if location.starts_with('/') {
        Some(format!("{}{location}", origin(from)?))
    } else {
        None
    }
}

/// GET `url` into memory, at most `limit` bytes. `progress(received, total)` is called as it
/// arrives. Redirects are followed here, not by the HTTP client: at most `MAX_HOPS`, each one
/// checked with `hop_allowed` before anything is sent to it.
fn get(
    endpoint: &Endpoint,
    url: &str,
    limit: u64,
    overall: Duration,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<Vec<u8>, GetError> {
    let agent = agent(endpoint, overall);
    let mut url = url.to_string();
    let mut hops = 0;
    let mut response = loop {
        if !hop_allowed(endpoint, &url) {
            return Err(format!("refused to connect to {}", origin(&url).unwrap_or("something that is not a web address")).into());
        }
        let response = agent.get(&url).call().map_err(|e| e.to_string())?;
        if !response.status().is_redirection() {
            break response;
        }
        hops += 1;
        if hops > MAX_HOPS {
            return Err(format!("more than {MAX_HOPS} redirects").into());
        }
        let location = response.headers().get("location").and_then(|v| v.to_str().ok()).unwrap_or("");
        url = redirect_target(&url, location).ok_or("a redirect without a usable address")?;
    };
    let total = response.body().content_length();
    if total.is_some_and(|t| t > limit) {
        return Err(GetError::TooLarge(format!("the server announced {} bytes, more than the {limit} allowed", total.unwrap_or(0))));
    }
    let mut reader = response.body_mut().as_reader();
    let mut data = Vec::with_capacity(total.unwrap_or(0).min(limit) as usize);
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut chunk).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        data.extend_from_slice(&chunk[..n]);
        if data.len() as u64 > limit {
            // also reached when the server sends no length at all: the cap is on what actually arrives
            return Err(GetError::TooLarge(format!("the server sent more than the {limit} bytes allowed")));
        }
        progress(data.len() as u64, total);
    }
    Ok(data)
}

/// Fetch and validate the release list.
pub fn fetch_list(endpoint: &Endpoint) -> Result<ReleaseList, NetError> {
    // one byte over the limit is enough to know it is too large
    let bytes = get(endpoint, &endpoint.list_url, MAX_LIST_BYTES + 1, Duration::from_secs(30), &mut |_, _| {})
        .map_err(|e| match e {
            GetError::TooLarge(detail) => {
                NetError { message: "The update list is not valid (too large). Nothing was changed.".to_string(), detail }
            }
            GetError::Failed(detail) => NetError { message: UNREACHABLE.to_string(), detail },
        })?;
    parse_list(&bytes, &endpoint.prefixes()).map_err(NetError::plain)
}

// ---------- downloads and the cache ----------

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// Length and SHA-256 against the list. Everything that gets installed has passed this.
pub fn verify(bytes: &[u8], plugin: &ReleasePlugin) -> Result<(), String> {
    if bytes.len() as u64 != plugin.bytes {
        return Err(format!("The download of {} is the wrong size and was discarded.", plugin.name));
    }
    if !sha256_hex(bytes).eq_ignore_ascii_case(&plugin.sha256) {
        return Err(format!("The download of {} did not match its checksum and was discarded.", plugin.name));
    }
    Ok(())
}

const CACHE_PREFIX: &str = "ironjaw-cache-";

/// The launcher's own name for a cached zip (never a name taken from the list).
pub fn cache_name(plugin: &ReleasePlugin) -> String {
    format!("{CACHE_PREFIX}{}-{}-{}.zip", plugin.slug, plugin.version, &plugin.sha256[..16])
}

/// Delete cached zips that are not part of the current list. Only files with the launcher's own
/// cache names are touched, whatever folder the cache was pointed at.
pub fn clean_cache(dir: &Path, list: &ReleaseList) {
    let keep: HashSet<String> = list.plugins.iter().map(cache_name).collect();
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let ours = name.starts_with(CACHE_PREFIX) && (name.ends_with(".zip") || name.ends_with(".part"));
        if ours && !keep.contains(&name) && entry.file_type().is_ok_and(|t| t.is_file()) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Everything one run needs for the network side: where to ask, the list once it has been
/// fetched (success or failure is remembered, so one run asks once), and the cache folder.
pub struct Net {
    pub endpoint: Endpoint,
    pub cache_dir: Option<PathBuf>,
    /// The elevated install step reads the cache but never writes or deletes there.
    pub write_cache: bool,
    list: Option<Result<ReleaseList, NetError>>,
    /// (slug, bytes received, bytes expected) while a zip downloads
    pub on_progress: Option<Box<dyn FnMut(&str, u64, u64) + Send>>,
}

impl Net {
    pub fn new(endpoint: Endpoint, cache_dir: Option<PathBuf>, write_cache: bool) -> Net {
        Net { endpoint, cache_dir, write_cache, list: None, on_progress: None }
    }

    /// Start from a list this same process fetched a moment ago.
    pub fn with_list(mut self, list: ReleaseList) -> Net {
        self.list = Some(Ok(list));
        self
    }

    pub fn list(&mut self) -> Result<&ReleaseList, NetError> {
        if self.list.is_none() {
            self.list = Some(fetch_list(&self.endpoint));
        }
        match self.list.as_ref() {
            Some(Ok(list)) => Ok(list),
            Some(Err(e)) => Err(e.clone()),
            None => Err(NetError::plain(UNREACHABLE)),
        }
    }

    /// The verified zip of one plugin, in memory: from the cache when the file there passes the
    /// size and checksum test, otherwise downloaded (and then cached, if this process may write).
    pub fn zip_for(&mut self, plugin: &ReleasePlugin) -> Result<Vec<u8>, String> {
        // the list was validated against this run's prefix; check again right where it is used
        if !url_allowed(&plugin.url, &self.endpoint.prefixes()) || !sha256_ok(&plugin.sha256) {
            return Err(format!("The download address of {} is not allowed.", plugin.name));
        }
        let cached = self.cache_dir.as_ref().map(|dir| dir.join(cache_name(plugin)));
        if let Some(path) = &cached {
            // the size test first, so an oversized file is never read into memory
            if std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() == plugin.bytes) {
                if let Ok(bytes) = std::fs::read(path) {
                    if verify(&bytes, plugin).is_ok() {
                        if let Some(report) = self.on_progress.as_mut() {
                            report(&plugin.slug, plugin.bytes, plugin.bytes);
                        }
                        return Ok(bytes);
                    }
                }
            }
            if self.write_cache {
                let _ = std::fs::remove_file(path); // missing is fine; wrong must not stay
            }
        }

        let slug = plugin.slug.clone();
        let expected = plugin.bytes;
        let on_progress = &mut self.on_progress;
        let mut progress = |received: u64, _total: Option<u64>| {
            if let Some(report) = on_progress.as_mut() {
                report(&slug, received.min(expected), expected);
            }
        };
        progress(0, None);
        // the size is known: one byte more than that is already wrong. 20 minutes covers a slow line.
        let bytes = get(&self.endpoint, &plugin.url, plugin.bytes + 1, Duration::from_secs(20 * 60), &mut progress)
            .map_err(|e| match e {
                GetError::TooLarge(_) => format!("The download of {} is the wrong size and was discarded.", plugin.name),
                GetError::Failed(detail) => format!("Could not download {} from GitHub ({detail}).", plugin.name),
            })?;
        verify(&bytes, plugin)?;

        if let (true, Some(path)) = (self.write_cache, &cached) {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let part = path.with_extension("part");
            if std::fs::write(&part, &bytes).is_ok() && std::fs::rename(&part, path).is_err() {
                let _ = std::fs::remove_file(&part);
            }
        }
        Ok(bytes)
    }
}

// ---------- tests ----------

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::{
        collections::HashMap,
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        sync::{Arc, Mutex},
    };

    /// A tiny HTTP server on 127.0.0.1 that serves fixed bodies by path and counts requests.
    #[derive(Clone)]
    enum Reply {
        Body(Vec<u8>),
        /// no Content-Length: the body ends when the connection closes
        Unsized(Vec<u8>),
        Redirect(String),
    }

    pub struct Server {
        pub base: String,
        files: Arc<Mutex<HashMap<String, Reply>>>,
        hits: Arc<Mutex<Vec<String>>>,
    }

    impl Server {
        pub fn start() -> Server {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let files: Arc<Mutex<HashMap<String, Reply>>> = Arc::default();
            let hits: Arc<Mutex<Vec<String>>> = Arc::default();
            let (f, h) = (files.clone(), hits.clone());
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { continue };
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut request = String::new();
                    if reader.read_line(&mut request).is_err() {
                        continue;
                    }
                    let mut agent = String::new();
                    let mut line = String::new();
                    while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
                        if line.to_ascii_lowercase().starts_with("user-agent:") {
                            agent = line[11..].trim().to_string();
                        }
                        line.clear();
                    }
                    let path = request.split(' ').nth(1).unwrap_or("/").to_string();
                    h.lock().unwrap().push(format!("{path} [{agent}]"));
                    let reply = f.lock().unwrap().get(&path).cloned();
                    let (head, body) = match reply {
                        Some(Reply::Body(b)) => {
                            (format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", b.len()), b)
                        }
                        Some(Reply::Unsized(b)) => ("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n".to_string(), b),
                        Some(Reply::Redirect(to)) => (
                            format!("HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
                            vec![],
                        ),
                        None => ("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string(), vec![]),
                    };
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&body);
                }
            });
            Server { base, files, hits }
        }

        pub fn put(&self, path: &str, body: impl Into<Vec<u8>>) {
            self.files.lock().unwrap().insert(path.to_string(), Reply::Body(body.into()));
        }
        /// the same body, but sent without a Content-Length (it ends when the connection closes)
        pub fn put_unsized(&self, path: &str, body: impl Into<Vec<u8>>) {
            self.files.lock().unwrap().insert(path.to_string(), Reply::Unsized(body.into()));
        }
        pub fn put_redirect(&self, path: &str, to: &str) {
            self.files.lock().unwrap().insert(path.to_string(), Reply::Redirect(to.to_string()));
        }
        pub fn endpoint(&self) -> Endpoint {
            Endpoint { list_url: format!("{}/manifest.json", self.base), download_prefixes: vec![format!("{}/dl/", self.base)] }
        }
        /// requests so far, as "path [user agent]"
        pub fn hits(&self) -> Vec<String> {
            self.hits.lock().unwrap().clone()
        }
        pub fn count(&self, path: &str) -> usize {
            self.hits().iter().filter(|h| h.starts_with(&format!("{path} "))).count()
        }

        /// Publish a plugin zip under /dl/ and return its list entry (as JSON).
        pub fn publish(&self, slug: &str, name: &str, version: &str, zip: &[u8]) -> serde_json::Value {
            let file = format!("{slug}-{version}.zip");
            self.put(&format!("/dl/{file}"), zip.to_vec());
            serde_json::json!({
                "slug": slug, "name": name, "type": "Test", "version": version, "file": file,
                "url": format!("{}/dl/{file}", self.base), "bytes": zip.len(), "sha256": sha256_hex(zip),
                "some_future_field": true,
            })
        }

        /// Publish the list itself.
        pub fn publish_list(&self, launcher_version: &str, plugins: Vec<serde_json::Value>) {
            let list = serde_json::json!({
                "schema": 1, "version": "9.9.9", "released": "2026-12-03", "unknown": [1, 2, 3],
                "launcher": { "version": launcher_version, "file": "x.exe", "url": "ignored", "bytes": 1, "sha256": "ignored" },
                "plugins": plugins,
            });
            self.put("/manifest.json", list.to_string());
        }
    }

    /// A release zip the way the site packs them: "<name>.vst3/..." and "<name>.clap" plus README.txt.
    pub fn plugin_zip(name: &str, body: &[u8]) -> Vec<u8> {
        zip_with(&[
            (&format!("{name}.vst3/"), None),
            (&format!("{name}.vst3/Contents/"), None),
            (&format!("{name}.vst3/Contents/x86_64-win/{name}.vst3"), Some(body)),
            (&format!("{name}.clap"), Some(body)),
            ("README.txt", Some(b"read me")),
        ])
    }

    /// (entry name, Some(bytes) for a file or None for a folder entry)
    pub fn zip_with(entries: &[(&str, Option<&[u8]>)]) -> Vec<u8> {
        let mut zw = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for (name, data) in entries {
            match data {
                Some(data) => {
                    zw.start_file(name.to_string(), opts).unwrap();
                    zw.write_all(data).unwrap();
                }
                None => zw.add_directory(name.trim_end_matches('/').to_string(), opts).unwrap(),
            }
        }
        zw.finish().unwrap().into_inner()
    }

    const PREFIX: &str = DOWNLOAD_PREFIX;
    const PREFIXES: &[&str] = &[DOWNLOAD_PREFIX, OLD_DOWNLOAD_PREFIX];

    fn entry(url: &str) -> serde_json::Value {
        serde_json::json!({
            "slug": "g-bus", "name": "Topology G-Bus", "type": "Bus compressor", "version": "0.2.0",
            "file": "x.zip", "url": url, "bytes": 4424754,
            "sha256": "7bfad76fe0600a657265e531ab37f2acb1c7fd9da141ca6313fba9321df3c5d4",
        })
    }

    fn list_of(plugins: serde_json::Value) -> Vec<u8> {
        serde_json::json!({ "schema": 1, "version": "0.2.0", "launcher": { "version": "0.2.0" }, "plugins": plugins })
            .to_string()
            .into_bytes()
    }

    #[test]
    fn the_published_list_shape_is_read() {
        let good = format!("{PREFIX}v0.3.0/topology-g-bus-0.3.0-win64.zip");
        let list = parse_list(&list_of(serde_json::json!([entry(&good)])), PREFIXES).unwrap();
        assert_eq!(list.version, "0.2.0");
        assert_eq!(list.launcher_version.as_deref(), Some("0.2.0"));
        assert_eq!(list.plugins.len(), 1);
        assert_eq!((list.plugins[0].slug.as_str(), list.plugins[0].kind.as_str()), ("g-bus", "Bus compressor"));
        assert_eq!(list.plugin("g-bus").unwrap().bytes, 4424754);
        assert!(list.plugin("nope").is_none());

        // the list published before the rename: old names, download URLs under the old address
        let mut old = entry(&format!("{OLD_DOWNLOAD_PREFIX}v0.2.0/ironjaw-g-bus-0.2.0-win64.zip"));
        old["name"] = "IronJaw G-Bus".into();
        let list = parse_list(&list_of(serde_json::json!([old])), &Endpoint::official().prefixes()).unwrap();
        assert_eq!((list.plugins[0].name.as_str(), list.plugins[0].version.as_str()), ("IronJaw G-Bus", "0.2.0"));
    }

    #[test]
    fn download_urls_outside_the_release_prefix_are_refused() {
        // the new address and the old one (lists published before the move) are both allowed
        assert_eq!(PREFIX, "https://github.com/topologyaudio/plugins/releases/download/");
        assert_eq!(OLD_DOWNLOAD_PREFIX, "https://github.com/ironjawaudio/ironjaw/releases/download/");
        for prefix in PREFIXES {
            let good = format!("{prefix}v0.2.0/ironjaw-g-bus-0.2.0-win64.zip");
            assert!(url_ok(&good, prefix) && url_allowed(&good, PREFIXES), "{good}");
            assert!(parse_list(&list_of(serde_json::json!([entry(&good)])), PREFIXES).is_ok());
        }
        let mut bad_urls: Vec<String> = Vec::new();
        for repo in ["topologyaudio/plugins", "ironjawaudio/ironjaw"] {
            for tail in [
                "/releases/download",
                "/releases/download/",
                "/releases/download/../../../evil/x.zip",
                "/releases/download/v1/x.zip?redirect=https://evil.example",
                "/releases/download/v1/x.zip#frag",
                "/releases/download/v1/%2e%2e/x.zip",
                "/releases/download//evil.example/x.zip",
                "/releases/download/@evil.example/x.zip",
                "/releases/latest/download/x.zip",
            ] {
                bad_urls.push(format!("https://github.com/{repo}{tail}"));
            }
            bad_urls.push(format!("https://github.com.evil.example/{repo}/releases/download/v1/x.zip"));
            bad_urls.push(format!("http://github.com/{repo}/releases/download/v1/x.zip"));
        }
        for bad in [
            "https://github.com/someone-else/ironjaw/releases/download/v1/x.zip",
            "https://github.com/someone-else/plugins/releases/download/v1/x.zip",
            "https://github.com/topologyaudio/ironjaw/releases/download/v1/x.zip",
            "https://github.com/ironjawaudio/plugins/releases/download/v1/x.zip",
            "https://evil.example/x.zip",
            "http://127.0.0.1:8000/dl/x.zip",
            "file:///C:/Windows/x.zip",
            "",
        ] {
            bad_urls.push(bad.to_string());
        }
        for bad in &bad_urls {
            assert!(!url_allowed(bad, PREFIXES), "accepted {bad:?}");
            let err = parse_list(&list_of(serde_json::json!([entry(bad)])), PREFIXES).unwrap_err();
            assert!(err.contains("download address"), "{err}");
        }
        // a normal build always resolves to GitHub: the new list address, both download prefixes
        assert_eq!(Endpoint::official().list_url, LIST_URL);
        assert_eq!(LIST_URL, "https://github.com/topologyaudio/plugins/releases/latest/download/topology-manifest.json");
        assert_eq!(RELEASES_PAGE, "https://github.com/topologyaudio/plugins/releases/latest");
        assert_eq!(Endpoint::official().prefixes(), PREFIXES);
        assert!(Endpoint::official().https_only());
        #[cfg(not(feature = "devtools"))]
        assert_eq!(Endpoint::resolve(), Endpoint::official());
    }

    #[test]
    fn every_list_field_is_validated() {
        let good = format!("{PREFIX}v0.2.0/x.zip");
        let with = |field: &str, value: serde_json::Value| {
            let mut e = entry(&good);
            e[field] = value;
            parse_list(&list_of(serde_json::json!([e])), PREFIXES)
        };
        assert!(with("slug", "g-bus".into()).is_ok());
        // both the new and the old name of a plugin pass, with the same character rules
        assert!(with("name", "Topology G-Bus".into()).is_ok() && with("name", "IronJaw G-Bus".into()).is_ok());
        assert!(name_ok("Topology P-EQ 1A") && name_ok("IronJaw P-EQ 1A") && name_ok("IronJaw Tamer"));
        for (field, value) in [
            ("slug", serde_json::json!("G-Bus")),
            ("slug", serde_json::json!("../x")),
            ("slug", serde_json::json!("")),
            ("slug", serde_json::json!("a".repeat(41))),
            ("name", serde_json::json!("IJ G-Bus")),
            ("name", serde_json::json!("Topology ")),
            ("name", serde_json::json!("IronJaw ")),
            ("name", serde_json::json!("IronJaw ../x")),
            ("name", serde_json::json!("IronJaw G/Bus")),
            ("name", serde_json::json!("Ironjaw G-Bus")),
            ("name", serde_json::json!("topology G-Bus")),
            ("name", serde_json::json!("TopologyG-Bus")),
            ("name", serde_json::json!("IronJaw G-Bus.")),
            ("name", serde_json::json!("Topology ../x")),
            ("name", serde_json::json!("Topology G/Bus")),
            ("name", serde_json::json!("Topology G\\Bus")),
            ("name", serde_json::json!("Topology G-Bus.")),
            ("name", serde_json::json!("Topology G-Bus ")),
            ("name", serde_json::json!("Topology C:x")),
            ("name", serde_json::json!(format!("Topology {}", "a".repeat(41)))),
            ("type", serde_json::json!("x".repeat(41))),
            ("type", serde_json::json!("<b>")),
            ("version", serde_json::json!("0.2.0-beta")),
            ("version", serde_json::json!("")),
            ("version", serde_json::json!("1..2")),
            ("sha256", serde_json::json!("abc")),
            ("sha256", serde_json::json!("z".repeat(64))),
            ("bytes", serde_json::json!(0)),
            ("bytes", serde_json::json!(MAX_ZIP_BYTES + 1)),
            ("bytes", serde_json::json!(-5)),
            ("bytes", serde_json::json!("many")),
        ] {
            assert!(with(field, value.clone()).is_err(), "accepted {field} = {value}");
        }
        // repeated ids or names
        let twice = serde_json::json!([entry(&good), entry(&good)]);
        assert!(parse_list(&list_of(twice), PREFIXES).is_err());
        // not a list at all
        assert!(parse_list(b"<html>Not Found</html>", PREFIXES).is_err());
        assert!(parse_list(b"{}", PREFIXES).is_err());
    }

    #[test]
    fn a_newer_schema_is_refused_in_plain_words() {
        let list = serde_json::json!({ "schema": 2, "plugins": "something this launcher cannot read" });
        assert_eq!(parse_list(list.to_string().as_bytes(), PREFIXES).unwrap_err(), TOO_OLD);

        let server = Server::start();
        server.put("/manifest.json", list.to_string());
        let err = fetch_list(&server.endpoint()).unwrap_err();
        assert_eq!(err.message, TOO_OLD);
    }

    #[test]
    fn an_oversized_list_is_refused() {
        let server = Server::start();
        let mut big = list_of(serde_json::json!([]));
        big.extend(std::iter::repeat_n(b' ', MAX_LIST_BYTES as usize));
        assert!(parse_list(&big, PREFIXES).unwrap_err().contains("too large"));
        let too_large = "The update list is not valid (too large). Nothing was changed.";

        // announced by the server: refused before the body is read
        server.put("/manifest.json", big.clone());
        let err = fetch_list(&server.endpoint()).unwrap_err();
        assert_eq!(err.message, too_large);
        assert!(err.detail.contains("announced"), "{}", err.detail);

        // no Content-Length at all: the cap on what actually arrives stops it
        server.put_unsized("/manifest.json", big.clone());
        let err = fetch_list(&server.endpoint()).unwrap_err();
        assert_eq!(err.message, too_large);
        assert!(err.detail.contains("sent more than"), "{}", err.detail);
        // far more than the cap: reading stops early, the rest is never taken in
        let mut huge = big.clone();
        huge.extend(std::iter::repeat_n(b' ', 8 * 1024 * 1024));
        server.put_unsized("/manifest.json", huge);
        assert_eq!(fetch_list(&server.endpoint()).unwrap_err().message, too_large);

        // a list of ordinary size without a length still reads
        server.put_unsized("/manifest.json", list_of(serde_json::json!([])));
        assert!(fetch_list(&server.endpoint()).unwrap().plugins.is_empty());
    }

    #[test]
    fn an_oversized_zip_is_refused_with_or_without_a_length() {
        let server = Server::start();
        let tmp = crate::ops::tests::Tmp::new();
        let cache = tmp.0.join("cache");
        let zip = plugin_zip("Topology Alpha", b"alpha 0.3.0");
        let good: ReleasePlugin = serde_json::from_value(server.publish("alpha", "Topology Alpha", "0.3.0", &zip)).unwrap();
        let mut net = Net::new(server.endpoint(), Some(cache.clone()), true);
        let wrong_size = "The download of Topology Alpha is the wrong size and was discarded.";

        // the right bytes followed by megabytes more
        let mut padded = zip.clone();
        padded.extend(std::iter::repeat_n(0u8, 4 * 1024 * 1024));
        server.put("/dl/alpha-0.3.0.zip", padded.clone());
        assert_eq!(net.zip_for(&good).unwrap_err(), wrong_size);
        server.put_unsized("/dl/alpha-0.3.0.zip", padded);
        assert_eq!(net.zip_for(&good).unwrap_err(), wrong_size);
        // one byte too many, no length announced
        let mut one_more = zip.clone();
        one_more.push(0);
        server.put_unsized("/dl/alpha-0.3.0.zip", one_more);
        assert_eq!(net.zip_for(&good).unwrap_err(), wrong_size);
        assert!(std::fs::read_dir(&cache).map(|d| d.count()).unwrap_or(0) == 0, "something was cached");

        // the exact bytes without a length are fine
        server.put_unsized("/dl/alpha-0.3.0.zip", zip.clone());
        assert_eq!(net.zip_for(&good).unwrap(), zip);
    }

    #[test]
    fn only_github_hosts_may_be_reached() {
        for good in [
            "https://github.com/ironjawaudio/ironjaw/releases/latest/download/manifest.json",
            "https://GitHub.com/x",
            "https://github.com",
            "https://release-assets.githubusercontent.com/github-production-release-asset/1/2?sp=r&sig=abc",
            "https://objects.githubusercontent.com/x",
            "https://a.b.githubusercontent.com/x",
        ] {
            assert!(github_host_ok(good), "refused {good}");
        }
        for bad in [
            "https://githubusercontent.com.evil.example/x",
            "https://evilgithubusercontent.com/x",
            "https://githubusercontent.com/x",
            "https://github.com.evil.example/x",
            "https://evilgithub.com/x",
            "https://www.github.com/x",
            "https://api.github.com/x",
            "http://github.com/x",
            "http://release-assets.githubusercontent.com/x",
            "https://github.com@evil.example/x",
            "https://user:pass@github.com/x",
            "https://evil.example/x?https://github.com/",
            "https://evil.example#@github.com/",
            "https://github.com:443/x",
            "https://github.com:8443/x",
            "https://release-assets.githubusercontent.com:444/x",
            "https://github.com\\@evil.example/x",
            "https://github.com./x",
            "https://[::1]/x",
            "https:///github.com/x",
            "ftp://github.com/x",
            "file:///C:/github.com/x",
            "//github.com/x",
            "github.com/x",
            "",
        ] {
            assert!(!github_host_ok(bad), "accepted {bad}");
            // the official endpoint has no exceptions
            assert!(!hop_allowed(&Endpoint::official(), bad), "official endpoint would go to {bad}");
        }
        // a test endpoint may also use its own server, and nothing else
        let test = Endpoint { list_url: "http://127.0.0.1:4000/manifest.json".into(), download_prefixes: vec!["http://127.0.0.1:4000/dl/".into()] };
        assert!(hop_allowed(&test, "http://127.0.0.1:4000/dl/x.zip"));
        assert!(hop_allowed(&test, "https://github.com/x"));
        assert!(!hop_allowed(&test, "http://127.0.0.1:4001/dl/x.zip"));
        assert!(!hop_allowed(&test, "http://127.0.0.1:4000.evil.example/x"));
        assert!(!hop_allowed(&test, "http://localhost:4000/dl/x.zip"));
        assert!(!hop_allowed(&Endpoint::official(), "http://127.0.0.1:4000/dl/x.zip"));

        assert_eq!(redirect_target("https://github.com/a/b", "https://x.githubusercontent.com/c").as_deref(), Some("https://x.githubusercontent.com/c"));
        assert_eq!(redirect_target("https://github.com/a/b", "/c?d").as_deref(), Some("https://github.com/c?d"));
        assert_eq!(redirect_target("https://github.com/a/b", "//evil.example/c").as_deref(), Some("https://evil.example/c"));
        assert_eq!(redirect_target("https://github.com/a/b", "c"), None);
        assert_eq!(redirect_target("https://github.com/a/b", ""), None);
    }

    #[test]
    fn redirects_are_followed_one_checked_hop_at_a_time() {
        let server = Server::start();
        let other = Server::start();
        let zip = plugin_zip("Topology Alpha", b"alpha 0.3.0");
        let entry = server.publish("alpha", "Topology Alpha", "0.3.0", &zip);
        let good: ReleasePlugin = serde_json::from_value(entry.clone()).unwrap();
        server.put("/real/list.json", serde_json::json!({ "schema": 1, "version": "0.3.0", "plugins": [entry] }).to_string());

        // the way GitHub answers: the list and the zip both redirect (absolute and path-only)
        server.put_redirect("/manifest.json", &format!("{}/hop", server.base));
        server.put_redirect("/hop", "/real/list.json");
        server.put("/real/alpha.zip", zip.clone());
        server.put_redirect("/dl/alpha-0.3.0.zip", "/real/alpha.zip");
        let mut net = Net::new(server.endpoint(), None, true);
        assert_eq!(net.list().unwrap().plugins[0].slug, "alpha");
        assert_eq!(net.zip_for(&good).unwrap(), zip);
        assert_eq!(server.hits().len(), 5, "{:?}", server.hits());

        // a redirect to any other host is not followed: nothing is ever sent there
        other.put("/manifest.json", serde_json::json!({ "schema": 1, "plugins": [] }).to_string());
        other.put("/alpha.zip", zip.clone());
        server.put_redirect("/manifest.json", &format!("{}/manifest.json", other.base));
        server.put_redirect("/dl/alpha-0.3.0.zip", &format!("{}/alpha.zip", other.base));
        let err = fetch_list(&server.endpoint()).unwrap_err();
        assert_eq!(err.message, UNREACHABLE);
        assert!(err.detail.contains("refused to connect"), "{}", err.detail);
        assert!(Net::new(server.endpoint(), None, true).zip_for(&good).unwrap_err().contains("refused to connect"));
        server.put_redirect("/manifest.json", "http://example.invalid/manifest.json");
        assert!(fetch_list(&server.endpoint()).unwrap_err().detail.contains("refused to connect"));
        assert!(other.hits().is_empty(), "{:?}", other.hits());

        // no more than five hops, and a redirect with no address goes nowhere
        for i in 0..7 {
            server.put_redirect(&format!("/loop{i}"), &format!("/loop{}", i + 1));
        }
        server.put("/loop7", serde_json::json!({ "schema": 1, "plugins": [] }).to_string());
        server.put_redirect("/manifest.json", "/loop0");
        let before = server.hits().len();
        assert!(fetch_list(&server.endpoint()).unwrap_err().detail.contains("redirects"));
        assert_eq!(server.hits().len() - before, 6);
        // exactly five hops is still fine
        server.put_redirect("/manifest.json", "/loop3");
        assert!(fetch_list(&server.endpoint()).is_ok());
        server.put_redirect("/manifest.json", "");
        assert!(fetch_list(&server.endpoint()).unwrap_err().detail.contains("without a usable address"));
    }

    #[test]
    fn a_good_list_is_fetched_with_a_plain_user_agent() {
        let server = Server::start();
        let zip = plugin_zip("Topology Alpha", b"alpha 0.3.0");
        server.publish_list("0.9.0", vec![server.publish("alpha", "Topology Alpha", "0.3.0", &zip)]);
        let list = fetch_list(&server.endpoint()).unwrap();
        assert_eq!(list.launcher_version.as_deref(), Some("0.9.0"));
        assert_eq!(list.plugins[0].version, "0.3.0");
        assert_eq!(server.hits(), [format!("/manifest.json [IronJaw-Launcher/{}]", env!("CARGO_PKG_VERSION"))]);

        // nothing listening: the calm sentence, with the reason kept for the log
        let nowhere = Endpoint { list_url: "http://127.0.0.1:9/manifest.json".into(), download_prefixes: vec!["http://127.0.0.1:9/dl/".into()] };
        let err = fetch_list(&nowhere).unwrap_err();
        assert_eq!(err.message, UNREACHABLE);
        assert!(!err.detail.is_empty());
        // missing list on a server that answers
        let empty = Server::start();
        assert_eq!(fetch_list(&empty.endpoint()).unwrap_err().message, UNREACHABLE);
    }

    #[test]
    fn bad_checksum_and_wrong_size_are_discarded() {
        let server = Server::start();
        let tmp = crate::ops::tests::Tmp::new();
        let cache = tmp.0.join("cache");
        let zip = plugin_zip("Topology Alpha", b"alpha 0.3.0");
        let entry = server.publish("alpha", "Topology Alpha", "0.3.0", &zip);
        let good: ReleasePlugin = serde_json::from_value(entry).unwrap();
        let mut net = Net::new(server.endpoint(), Some(cache.clone()), true);

        // the server now hands out different bytes of the same length
        let mut tampered = zip.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0xff;
        server.put("/dl/alpha-0.3.0.zip", tampered);
        let err = net.zip_for(&good).unwrap_err();
        assert_eq!(err, "The download of Topology Alpha did not match its checksum and was discarded.");
        assert!(!cache.join(cache_name(&good)).exists());

        // shorter and longer than the list says
        server.put("/dl/alpha-0.3.0.zip", zip[..zip.len() - 10].to_vec());
        assert_eq!(net.zip_for(&good).unwrap_err(), "The download of Topology Alpha is the wrong size and was discarded.");
        let mut longer = zip.clone();
        longer.extend_from_slice(&[0u8; 4096]);
        server.put("/dl/alpha-0.3.0.zip", longer);
        assert!(net.zip_for(&good).is_err());
        assert!(std::fs::read_dir(&cache).map(|d| d.count()).unwrap_or(0) == 0, "something was cached");

        // the real bytes: accepted, cached, and the second call does not download
        server.put("/dl/alpha-0.3.0.zip", zip.clone());
        assert_eq!(net.zip_for(&good).unwrap(), zip);
        let before = server.count("/dl/alpha-0.3.0.zip");
        assert_eq!(net.zip_for(&good).unwrap(), zip);
        assert_eq!(server.count("/dl/alpha-0.3.0.zip"), before);

        // a cache file somebody swapped is not believed: fetched again and replaced
        std::fs::write(cache.join(cache_name(&good)), vec![7u8; zip.len()]).unwrap();
        assert_eq!(net.zip_for(&good).unwrap(), zip);
        assert_eq!(server.count("/dl/alpha-0.3.0.zip"), before + 1);
        assert_eq!(std::fs::read(cache.join(cache_name(&good))).unwrap(), zip);

        // the elevated step may read the cache but never writes or deletes there
        let mut elevated = Net::new(server.endpoint(), Some(cache.clone()), false);
        std::fs::write(cache.join(cache_name(&good)), vec![7u8; zip.len()]).unwrap();
        assert_eq!(elevated.zip_for(&good).unwrap(), zip);
        assert_eq!(std::fs::read(cache.join(cache_name(&good))).unwrap(), vec![7u8; zip.len()]);

        // an address outside this run's prefix is refused at the point of use too
        let mut elsewhere = good.clone();
        elsewhere.url = "http://127.0.0.1:9/other/alpha.zip".into();
        assert!(net.zip_for(&elsewhere).unwrap_err().contains("not allowed"));
    }

    #[test]
    fn a_plugin_zip_may_hold_only_its_own_bundles() {
        use crate::payload::{Format, Payload, MAX_ZIP_ENTRIES};
        let open = |zip: Vec<u8>| Payload::from_plugin_zip(zip, "alpha", "Topology Alpha", "Test", "0.3.0");

        let good = open(plugin_zip("Topology Alpha", b"body")).unwrap();
        let plugin = &good.manifest.plugins[0];
        assert_eq!((plugin.name.as_str(), plugin.version.as_str(), plugin.bundles.len()), ("Topology Alpha", "0.3.0", 2));
        assert_eq!(plugin.bundle(Format::Vst3).unwrap().files[0].path, "Topology Alpha.vst3/Contents/x86_64-win/Topology Alpha.vst3");
        assert!(plugin.bundle(Format::Clap).unwrap().is_single_file());
        // the README is skipped, never unpacked
        assert!(plugin.bundles.iter().all(|b| b.files.iter().all(|f| !f.path.contains("README"))));

        for (why, entries) in [
            ("parent folder", vec![("Topology Alpha.vst3/../x.dll", Some(&b"x"[..]))]),
            ("parent folder", vec![("../Topology Alpha.clap", Some(&b"x"[..]))]),
            ("backslash", vec![("Topology Alpha.vst3\\..\\x.dll", Some(&b"x"[..]))]),
            ("drive letter", vec![("C:/Windows/x.dll", Some(&b"x"[..]))]),
            ("Unexpected file", vec![("Topology Alpha.clap", Some(&b"x"[..])), ("setup.exe", Some(&b"x"[..]))]),
            ("Unexpected file", vec![("Topology Alpha.clap/inside", Some(&b"x"[..]))]),
            ("Unexpected file", vec![("Topology Alpha.vst3", Some(&b"a file, not a folder"[..]))]),
            ("Unexpected file", vec![("IJ Alpha.vst3/x.vst3", Some(&b"x"[..]))]),
            ("Unexpected file", vec![("Topology Alpha.clap", Some(&b"x"[..])), ("Docs/", None)]),
            ("no plugin", vec![("README.txt", Some(&b"x"[..]))]),
        ] {
            let err = open(zip_with(&entries)).err().unwrap_or_else(|| panic!("accepted {entries:?}"));
            assert!(err.contains(why), "{entries:?}: {err}");
        }
        assert!(open(b"not a zip".to_vec()).is_err());

        // more entries than any real plugin has
        let names: Vec<String> = (0..=MAX_ZIP_ENTRIES).map(|i| format!("Topology Alpha.vst3/f{i}")).collect();
        let many: Vec<(&str, Option<&[u8]>)> = names.iter().map(|n| (n.as_str(), Some(&b"x"[..]))).collect();
        assert!(open(zip_with(&many)).err().unwrap().contains("too many files"));
    }

    #[test]
    fn the_cache_is_cleaned_of_files_not_in_the_list() {
        let tmp = crate::ops::tests::Tmp::new();
        let server = Server::start();
        let zip = plugin_zip("Topology Alpha", b"a");
        let current: ReleasePlugin = serde_json::from_value(server.publish("alpha", "Topology Alpha", "0.3.0", &zip)).unwrap();
        let list = ReleaseList { version: "0.3.0".into(), launcher_version: None, plugins: vec![current.clone()] };
        let keep = tmp.0.join(cache_name(&current));
        let old = tmp.0.join("ironjaw-cache-alpha-0.2.0-0123456789abcdef.zip");
        let part = tmp.0.join("ironjaw-cache-alpha-0.2.0-0123456789abcdef.part");
        let foreign = tmp.0.join("holiday-photos.zip");
        for f in [&keep, &old, &part, &foreign] {
            std::fs::write(f, b"x").unwrap();
        }
        clean_cache(&tmp.0, &list);
        assert!(keep.exists() && foreign.exists());
        assert!(!old.exists() && !part.exists());
    }
}
