//! Builds the embedded payload (a zip of the plugin bundles in `target/bundled` plus `manifest.json`)
//! and the Windows resources (icon, version info, asInvoker manifest).
//!
//! The payload is written to `$OUT_DIR/payload.zip` and pulled in with `include_bytes!`. When the
//! bundles have not been built yet the payload is empty (the launcher then says so) and the crate
//! still compiles, so the rest of the workspace is never blocked by this crate.
//! `IJ_LAUNCHER_BUNDLED_DIR` overrides where the bundles are read from.
use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
};

/// (bundle name, slug, type shown in the list)
const PLUGINS: &[(&str, &str, &str)] = &[
    ("Topology G-Bus", "g-bus", "Bus compressor"),
    ("Topology P-EQ 1A", "p-eq-1a", "Program EQ"),
    ("Topology FET-76", "fet-76", "FET limiter"),
    ("Topology Opto-2A", "opto-2a", "Opto leveler"),
    ("Topology 2500", "vca-2500", "VCA bus compressor"),
    ("Topology Tape 800", "tape-800", "Tape machine"),
    ("Topology Spacemaker", "spacemaker", "Dynamic EQ"),
    ("Topology Limiter", "limiter", "True-peak limiter"),
    ("Topology Meter", "meter", "Loudness meter"),
    ("Topology Align", "align", "Time and polarity"),
    ("Topology Unmask", "unmask", "Masking analyzer"),
    ("Topology Mono", "mono", "Mono check"),
];

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    // The plugins carry the workspace version; the launcher has its own (CARGO_PKG_VERSION).
    let workspace_toml = manifest_dir.join("..").join("..").join("Cargo.toml");
    println!("cargo:rerun-if-changed={}", workspace_toml.display());
    let version = workspace_version(&workspace_toml);
    let bundled = env::var_os("IJ_LAUNCHER_BUNDLED_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| manifest_dir.join("..").join("..").join("target").join("bundled"));

    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/ironjaw.ico");
    println!("cargo:rerun-if-env-changed=IJ_LAUNCHER_BUNDLED_DIR");
    // tools/build_launcher.ps1 sets this to force a fresh payload
    println!("cargo:rerun-if-env-changed=IJ_LAUNCHER_REBUILD");
    // a directory is scanned recursively; a missing one simply reruns the script next time
    println!("cargo:rerun-if-changed={}", bundled.display());

    build_payload(&bundled, &out_dir.join("payload.zip"), &version);

    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/ironjaw.ico");
        res.set("ProductName", "Topology Launcher");
        res.set("FileDescription", "Topology Launcher");
        res.set("CompanyName", "Topology Audio");
        res.set("LegalCopyright", "GPL-3.0-or-later");
        // asInvoker on purpose: the window runs unelevated and only the install step asks for
        // administrator rights (ShellExecuteW "runas"), see src/elevate.rs
        res.set_manifest(MANIFEST);
        if let Err(e) = res.compile() {
            println!("cargo:warning=ij-launcher: no icon/manifest embedded ({e})");
        }
    }
}

const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
    </application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
      <longPathAware xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">true</longPathAware>
    </windowsSettings>
  </application>
</assembly>
"#;

/// `version = "x.y.z"` from the `[workspace.package]` table of the root Cargo.toml.
fn workspace_version(root_toml: &Path) -> String {
    let text = fs::read_to_string(root_toml).expect("the workspace Cargo.toml");
    let mut in_table = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_table = line == "[workspace.package]";
        } else if in_table {
            if let Some((key, value)) = line.split_once('=') {
                if key.trim() == "version" {
                    return value.trim().trim_matches('"').to_string();
                }
            }
        }
    }
    panic!("no [workspace.package] version in {}", root_toml.display());
}

/// One file that goes into a bundle: `rel` is its path below the format folder (forward slashes).
struct SrcFile {
    rel: String,
    abs: PathBuf,
}

fn collect(root: &Path, rel: &str, out: &mut Vec<SrcFile>) {
    let abs = root.join(rel);
    if abs.is_dir() {
        let mut names: Vec<String> = fs::read_dir(&abs)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        for n in names {
            collect(root, &format!("{rel}/{n}"), out);
        }
    } else if abs.is_file() {
        out.push(SrcFile { rel: rel.to_string(), abs });
    }
}

fn build_payload(bundled: &Path, out: &Path, version: &str) {
    use zip::{write::SimpleFileOptions, CompressionMethod, ZipWriter};
    let opts = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .compression_level(Some(6));
    let mut zw = ZipWriter::new(fs::File::create(out).unwrap());
    // nih-plug's VST3 and CLAP are the same binary, so identical files are stored once and the
    // manifest points both bundles at the same zip entry (halves the exe).
    let mut stored: Vec<(String, Vec<u8>)> = Vec::new();
    let mut plugins = Vec::new();

    for (name, slug, kind) in PLUGINS {
        let mut bundles = Vec::new();
        for (format, ext) in [("vst3", "vst3"), ("clap", "clap")] {
            let root = format!("{name}.{ext}");
            let mut files = Vec::new();
            collect(bundled, &root, &mut files);
            if files.is_empty() {
                continue;
            }
            let mut listed = Vec::new();
            for f in files {
                let data = fs::read(&f.abs).unwrap();
                let entry = match stored.iter().find(|(_, d)| *d == data) {
                    Some((e, _)) => e.clone(),
                    None => {
                        let entry = format!("{format}/{}", f.rel);
                        zw.start_file(entry.clone(), opts).unwrap();
                        zw.write_all(&data).unwrap();
                        stored.push((entry.clone(), data.clone()));
                        entry
                    }
                };
                listed.push(serde_json::json!({ "path": f.rel, "entry": entry, "size": data.len() }));
            }
            bundles.push(serde_json::json!({ "format": format, "root": root, "files": listed }));
        }
        if bundles.is_empty() {
            println!("cargo:warning=ij-launcher: {name} is not in {} and is left out of the payload", bundled.display());
            continue;
        }
        plugins.push(serde_json::json!({
            "name": name, "slug": slug, "type": kind, "version": version, "bundles": bundles,
        }));
    }

    let manifest = serde_json::json!({ "schema": 1, "version": version, "plugins": plugins });
    zw.start_file("manifest.json", opts).unwrap();
    zw.write_all(serde_json::to_string_pretty(&manifest).unwrap().as_bytes()).unwrap();
    zw.finish().unwrap();
}
