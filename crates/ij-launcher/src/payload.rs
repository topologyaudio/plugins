//! The embedded payload: a zip with the plugin bundles and `manifest.json` (built by build.rs).
//!
//! Everything that later becomes a path on disk is validated here, once, when the payload is
//! opened: bundle names must be `IronJaw <something>.vst3|.clap`, and no path may leave its bundle
//! (zip-slip: no `..`, no absolute paths, no drive letters).
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    collections::HashSet,
    io::{Cursor, Read, Write},
    sync::OnceLock,
};

/// Every bundle this launcher writes or deletes starts with this. Older builds were named
/// "IJ <name>" and must never be touched.
pub const NAME_PREFIX: &str = "IronJaw ";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Vst3,
    Clap,
}

impl Format {
    pub const ALL: [Format; 2] = [Format::Vst3, Format::Clap];

    pub fn ext(self) -> &'static str {
        match self {
            Format::Vst3 => "vst3",
            Format::Clap => "clap",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Format::Vst3 => "VST3",
            Format::Clap => "CLAP",
        }
    }
    pub fn parse(s: &str) -> Option<Format> {
        match s.trim().to_ascii_lowercase().as_str() {
            "vst3" => Some(Format::Vst3),
            "clap" => Some(Format::Clap),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Manifest {
    pub version: String,
    pub plugins: Vec<Plugin>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Plugin {
    /// "IronJaw G-Bus"
    pub name: String,
    /// "g-bus"
    pub slug: String,
    /// "Bus compressor"
    #[serde(rename = "type")]
    pub kind: String,
    pub version: String,
    pub bundles: Vec<Bundle>,
}

impl Plugin {
    pub fn bundle(&self, format: Format) -> Option<&Bundle> {
        self.bundles.iter().find(|b| b.format == format)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Bundle {
    pub format: Format,
    /// The one name created in the format folder: "IronJaw G-Bus.vst3" (a folder) or
    /// "IronJaw G-Bus.clap" (a file).
    pub root: String,
    pub files: Vec<BundleFile>,
}

impl Bundle {
    /// A bundle that is one file named like the bundle itself (CLAP) rather than a folder.
    pub fn is_single_file(&self) -> bool {
        self.files.len() == 1 && self.files[0].path == self.root
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BundleFile {
    /// Path below the format folder, forward slashes; equals `root` or starts with `root/`.
    pub path: String,
    /// Name of the zip entry holding the bytes (identical files share one entry).
    pub entry: String,
    pub size: u64,
}

pub struct Payload {
    pub manifest: Manifest,
    zip: Cow<'static, [u8]>,
}

static EMBEDDED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/payload.zip"));

impl Payload {
    /// The payload compiled into this exe.
    pub fn embedded() -> Result<&'static Payload, String> {
        static CELL: OnceLock<Result<Payload, String>> = OnceLock::new();
        CELL.get_or_init(|| Payload::from_bytes(Cow::Borrowed(EMBEDDED))).as_ref().map_err(|e| e.clone())
    }

    pub fn from_bytes(zip: Cow<'static, [u8]>) -> Result<Payload, String> {
        let mut archive =
            zip::ZipArchive::new(Cursor::new(&zip[..])).map_err(|e| format!("The embedded payload is damaged ({e})."))?;
        let mut entries = HashSet::new();
        for name in archive.file_names() {
            let name = name.map_err(|e| format!("The embedded payload is damaged ({e})."))?.into_owned();
            safe_rel_path(&name).map_err(|e| format!("Unsafe path in the payload: {e}"))?;
            entries.insert(name);
        }
        let mut text = String::new();
        archive
            .by_name("manifest.json")
            .map_err(|_| "The embedded payload has no manifest.".to_string())?
            .read_to_string(&mut text)
            .map_err(|e| format!("The payload manifest cannot be read ({e})."))?;
        let manifest: Manifest =
            serde_json::from_str(&text).map_err(|e| format!("The payload manifest is not valid ({e})."))?;
        validate(&manifest, &entries)?;
        drop(archive);
        Ok(Payload { manifest, zip })
    }

    pub fn plugin(&self, slug: &str) -> Option<&Plugin> {
        self.manifest.plugins.iter().find(|p| p.slug == slug)
    }

    /// Decompress one zip entry into `out`; returns the number of bytes written.
    pub fn extract(&self, entry: &str, out: &mut dyn Write) -> std::io::Result<u64> {
        let mut archive = zip::ZipArchive::new(Cursor::new(&self.zip[..])).map_err(std::io::Error::other)?;
        let mut file = archive.by_name(entry).map_err(std::io::Error::other)?;
        std::io::copy(&mut file, out)
    }
}

/// Split a payload path into components, refusing anything that could leave its folder.
pub fn safe_rel_path(path: &str) -> Result<Vec<&str>, String> {
    let bad = |why: &str| Err(format!("\"{path}\" ({why})"));
    if path.is_empty() {
        return bad("empty");
    }
    if path.starts_with('/') || path.starts_with('\\') {
        return bad("absolute path");
    }
    if path.contains(':') {
        return bad("drive letter or stream");
    }
    if path.contains('\\') {
        return bad("backslash");
    }
    if path.chars().any(|c| c.is_control()) {
        return bad("control character");
    }
    let parts: Vec<&str> = path.split('/').collect();
    for part in &parts {
        if *part == ".." {
            return bad("parent folder");
        }
        // "." and names Windows would silently trim ("x." / "x ") are aliases of other names
        if part.is_empty() || *part == "." || part.ends_with('.') || part.ends_with(' ') {
            return bad("empty or ambiguous name");
        }
    }
    Ok(parts)
}

fn validate(manifest: &Manifest, entries: &HashSet<String>) -> Result<(), String> {
    let mut slugs = HashSet::new();
    let mut roots = HashSet::new();
    for p in &manifest.plugins {
        let slug_ok =
            !p.slug.is_empty() && p.slug.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if !slug_ok || !slugs.insert(p.slug.as_str()) {
            return Err(format!("Bad or repeated plugin id \"{}\" in the payload.", p.slug));
        }
        if !p.name.starts_with(NAME_PREFIX) || p.name.len() == NAME_PREFIX.len() {
            return Err(format!("Plugin \"{}\" is not an IronJaw plugin name.", p.name));
        }
        let mut formats = HashSet::new();
        for b in &p.bundles {
            if !formats.insert(b.format) {
                return Err(format!("{} lists {} twice.", p.name, b.format.label()));
            }
            // the bundle name is derived from the plugin name, never taken on trust
            if b.root != format!("{}.{}", p.name, b.format.ext()) {
                return Err(format!("Unexpected bundle name \"{}\" for {}.", b.root, p.name));
            }
            if safe_rel_path(&b.root).map(|parts| parts.len()) != Ok(1) {
                return Err(format!("Unsafe bundle name \"{}\".", b.root));
            }
            if !roots.insert(b.root.to_ascii_lowercase()) {
                return Err(format!("Bundle \"{}\" is listed twice.", b.root));
            }
            if b.files.is_empty() {
                return Err(format!("Bundle \"{}\" has no files.", b.root));
            }
            let mut seen = HashSet::new();
            for f in &b.files {
                safe_rel_path(&f.path).map_err(|e| format!("Unsafe path in the payload: {e}"))?;
                let inside = f.path == b.root
                    || f.path.strip_prefix(b.root.as_str()).is_some_and(|rest| rest.starts_with('/'));
                if !inside {
                    return Err(format!("Unsafe path in the payload: \"{}\" is outside \"{}\".", f.path, b.root));
                }
                if !seen.insert(f.path.to_ascii_lowercase()) {
                    return Err(format!("\"{}\" is listed twice.", f.path));
                }
                if !entries.contains(&f.entry) {
                    return Err(format!("The payload is missing \"{}\".", f.entry));
                }
            }
            if b.files.len() > 1 && b.files.iter().any(|f| f.path == b.root) {
                return Err(format!("Bundle \"{}\" is both a file and a folder.", b.root));
            }
        }
    }
    Ok(())
}
