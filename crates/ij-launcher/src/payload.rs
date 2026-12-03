//! The embedded payload: a zip with the plugin bundles and `manifest.json` (built by build.rs).
//!
//! Everything that later becomes a path on disk is validated here, once, when the payload is
//! opened: bundle names must be `Topology <something>.vst3|.clap` (or the `IronJaw ...` names of
//! launcher 0.3.0 and older), and no path may leave its bundle (zip-slip: no `..`, no absolute
//! paths, no drive letters).
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    collections::HashSet,
    io::{Cursor, Read, Write},
    sync::OnceLock,
};

/// Every bundle this launcher writes starts with this. Much older builds were named "IJ <name>"
/// and must never be touched.
pub const NAME_PREFIX: &str = "Topology ";

/// What the same plugins were called up to launcher 0.3.0 (plugins 0.2.0). Names with this prefix
/// are still read (installed.json, an older update list, its zips), and an "IronJaw <product>"
/// bundle of one of the `RENAMED` products is that product's older copy: it is updated to the new
/// name and removed with it. Any other "IronJaw ..." bundle is somebody else's and is left alone.
pub const OLD_NAME_PREFIX: &str = "IronJaw ";

/// The products that changed their name from "IronJaw <product>" to "Topology <product>":
/// (id, product). Only these exact names, under these exact ids, have an old name.
const RENAMED: &[(&str, &str)] = &[
    ("g-bus", "G-Bus"),
    ("p-eq-1a", "P-EQ 1A"),
    ("fet-76", "FET-76"),
    ("opto-2a", "Opto-2A"),
    ("vca-2500", "2500"),
    ("tape-800", "Tape 800"),
    ("spacemaker", "Spacemaker"),
];

/// The two small plugins of the tests stand in for renamed products.
#[cfg(test)]
const RENAMED_IN_TESTS: &[(&str, &str)] = &[("alpha", "Alpha"), ("beta", "Beta")];

fn renamed() -> impl Iterator<Item = &'static (&'static str, &'static str)> {
    #[cfg(test)]
    let extra = RENAMED_IN_TESTS;
    #[cfg(not(test))]
    let extra: &[(&str, &str)] = &[];
    RENAMED.iter().chain(extra)
}

/// The part after "Topology " or "IronJaw ", and which of the two it had.
pub fn split_prefix(name: &str) -> Option<(&'static str, &str)> {
    [NAME_PREFIX, OLD_NAME_PREFIX]
        .into_iter()
        .find_map(|prefix| name.strip_prefix(prefix).filter(|rest| !rest.is_empty()).map(|rest| (prefix, rest)))
}

/// The other name of the same product: "Topology G-Bus" <-> "IronJaw G-Bus", only for one of the
/// renamed products under its own id; none for anything else.
pub fn other_name(slug: &str, name: &str) -> Option<String> {
    let (prefix, product) = split_prefix(name)?;
    if !renamed().any(|(s, p)| *s == slug && *p == product) {
        return None;
    }
    let other = if prefix == NAME_PREFIX { OLD_NAME_PREFIX } else { NAME_PREFIX };
    Some(format!("{other}{product}"))
}

/// `a` (the name of the plugin with id `slug`) and `b` name the same plugin: equal apart from
/// letter case, or one is the other's old name.
pub fn same_name(slug: &str, a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b) || other_name(slug, a).is_some_and(|o| o.eq_ignore_ascii_case(b))
}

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
    /// "Topology G-Bus"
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
    /// The one name created in the format folder: "Topology G-Bus.vst3" (a folder) or
    /// "Topology G-Bus.clap" (a file).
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

    /// A payload made from one plugin's release zip (already checked against the release list's
    /// size and SHA-256 by the caller). The zip may hold only `<name>.vst3/...`, `<name>.clap` and
    /// a `README.txt`; anything else, any path that could leave its bundle and any absurd size is
    /// refused. `name` and `slug` come from the validated release list.
    pub fn from_plugin_zip(zip: Vec<u8>, slug: &str, name: &str, kind: &str, version: &str) -> Result<Payload, String> {
        let damaged = |e: zip::result::ZipError| format!("The download of {name} is damaged ({e}).");
        let mut archive = zip::ZipArchive::new(Cursor::new(&zip[..])).map_err(damaged)?;
        if archive.len() > MAX_ZIP_ENTRIES {
            return Err(format!("The download of {name} has too many files to be real."));
        }
        // The bundles carry the name from the list or, for a renamed product only, its other name
        // ("Topology X" / "IronJaw X"): a list and its zips need not agree on which one. Whichever
        // the zip uses is what gets installed; both in one zip is refused (the second is unexpected).
        let in_zip = |archive: &zip::ZipArchive<Cursor<&[u8]>>, n: &str| {
            let (clap, vst3) = (format!("{n}.clap"), format!("{n}.vst3/"));
            archive.file_names().any(|f| f.is_ok_and(|f| f == clap || f.starts_with(&vst3)))
        };
        let bundle_name = match other_name(slug, name) {
            Some(other) if !in_zip(&archive, name) && in_zip(&archive, &other) => other,
            _ => name.to_string(),
        };
        let roots = [(Format::Vst3, format!("{bundle_name}.vst3")), (Format::Clap, format!("{bundle_name}.clap"))];
        let mut files: [Vec<BundleFile>; 2] = [Vec::new(), Vec::new()];
        let mut entries = HashSet::new();
        let mut unpacked = 0u64;
        for i in 0..archive.len() {
            let entry = archive.by_index(i).map_err(damaged)?;
            let raw = entry.name().map_err(damaged)?.into_owned();
            let is_dir = raw.ends_with('/');
            let path = raw.strip_suffix('/').unwrap_or(&raw);
            safe_rel_path(path).map_err(|e| format!("Unsafe path in the download of {name}: {e}"))?;
            let unexpected = || format!("Unexpected file \"{raw}\" in the download of {name}.");
            let under_vst3 = path.strip_prefix(roots[0].1.as_str()).is_some_and(|rest| rest.starts_with('/'));
            if is_dir {
                if path != roots[0].1 && !under_vst3 {
                    return Err(unexpected());
                }
                continue;
            }
            if path == "README.txt" {
                continue;
            }
            let slot = if under_vst3 {
                0
            } else if path == roots[1].1 {
                1
            } else {
                return Err(unexpected());
            };
            unpacked = unpacked.saturating_add(entry.size());
            if unpacked > MAX_UNPACKED_BYTES {
                return Err(format!("The download of {name} unpacks to more than is plausible."));
            }
            files[slot].push(BundleFile { path: path.to_string(), entry: raw.clone(), size: entry.size() });
            entries.insert(raw);
        }
        drop(archive);
        let mut bundles = Vec::new();
        for ((format, root), files) in roots.into_iter().zip(files) {
            if !files.is_empty() {
                bundles.push(Bundle { format, root, files });
            }
        }
        if bundles.is_empty() {
            return Err(format!("The download of {name} has no plugin in it."));
        }
        let plugin = Plugin {
            name: bundle_name,
            slug: slug.to_string(),
            kind: kind.to_string(),
            version: version.to_string(),
            bundles,
        };
        let manifest = Manifest { version: version.to_string(), plugins: vec![plugin] };
        validate(&manifest, &entries)?;
        Ok(Payload { manifest, zip: Cow::Owned(zip) })
    }

    pub fn plugin(&self, slug: &str) -> Option<&Plugin> {
        self.manifest.plugins.iter().find(|p| p.slug == slug)
    }

    /// Decompress one zip entry into `out`, never more than `limit` bytes plus one (so a file
    /// that is larger than the manifest says is noticed, not unpacked). Returns the bytes written.
    pub fn extract(&self, entry: &str, limit: u64, out: &mut dyn Write) -> std::io::Result<u64> {
        let mut archive = zip::ZipArchive::new(Cursor::new(&self.zip[..])).map_err(std::io::Error::other)?;
        let file = archive.by_name(entry).map_err(std::io::Error::other)?;
        let mut capped = file.take(limit.saturating_add(1));
        let written = std::io::copy(&mut capped, out)?;
        Ok(written)
    }
}

/// Caps for a downloaded plugin zip: far above any real plugin, far below a zip bomb.
pub const MAX_ZIP_ENTRIES: usize = 2000;
pub const MAX_UNPACKED_BYTES: u64 = 500 * 1024 * 1024;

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
        if is_device_name(part) {
            return bad("reserved device name");
        }
    }
    Ok(parts)
}

/// Windows treats these names as devices, with or without an extension and in any letter case:
/// a file called "NUL" or "nul.txt" is never created, the bytes just disappear.
pub fn is_device_name(component: &str) -> bool {
    // the name up to the first dot, without the spaces Windows ignores before it
    let stem = component.split('.').next().unwrap_or("").trim_end_matches(' ').to_ascii_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") {
        return true;
    }
    // COM0-COM9 and LPT0-LPT9 (Windows also accepts the superscript digits 1, 2 and 3 there)
    let mut chars = stem.chars();
    let prefix: String = chars.by_ref().take(3).collect();
    let digit = chars.next();
    (prefix == "COM" || prefix == "LPT")
        && chars.next().is_none()
        && digit.is_some_and(|d| d.is_ascii_digit() || matches!(d, '\u{b9}' | '\u{b2}' | '\u{b3}'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserved_device_names_are_refused_in_any_component() {
        for name in [
            "CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$", "COM0", "COM1", "COM9", "LPT0", "LPT1", "LPT9", "nul", "Nul",
            "con", "aux", "com3", "lpt7", "conin$", "NUL.txt", "nul.tar.gz", "con.vst3", "COM1.dll", "LPT9.x", "NUL .txt",
            "COM\u{b9}", "lpt\u{b3}.txt",
        ] {
            assert!(is_device_name(name), "{name} not recognised");
            assert!(safe_rel_path(name).is_err(), "accepted {name}");
            let inside = format!("Topology X.vst3/Contents/{name}");
            assert!(safe_rel_path(&inside).unwrap_err().contains("reserved device name"), "accepted {inside}");
            assert!(safe_rel_path(&format!("{name}/x.dll")).is_err(), "accepted {name}/x.dll");
        }
        // ordinary names that only look similar
        for name in ["CONSOLE", "NULL", "COM", "COM10", "LPT", "LPT10", "AUXILIARY", "icon", "x.nul", "COMA", "Topology CON.vst3", "nul_", "CONIN"] {
            assert!(!is_device_name(name), "{name} refused");
            assert!(safe_rel_path(&format!("Topology X.vst3/Contents/{name}")).is_ok(), "{name} refused");
        }
        // and a plugin zip carrying one is refused as a whole
        let zip = crate::release::tests::zip_with(&[
            ("Topology Alpha.clap", Some(&b"x"[..])),
            ("Topology Alpha.vst3/Contents/NUL", Some(&b"x"[..])),
        ]);
        let err = Payload::from_plugin_zip(zip, "alpha", "Topology Alpha", "Test", "0.3.0").err().unwrap();
        assert!(err.contains("reserved device name"), "{err}");
    }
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
        if split_prefix(&p.name).is_none() {
            return Err(format!("Plugin \"{}\" is not a Topology plugin name.", p.name));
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
