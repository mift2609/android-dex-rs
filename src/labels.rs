//! Real app labels + icons by parsing each app's APK (no aapt2 needed).
//!
//! Pulling an APK is expensive, so every result is cached on disk in
//! `$XDG_CACHE_HOME/android-dex-rs/meta/` and reused on later runs.

use crate::adb;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};

const MAX_APK_BYTES: u64 = 60 * 1024 * 1024;

pub fn cache_dir() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("android-dex-rs")
}

fn meta_dir() -> PathBuf {
    cache_dir().join("meta")
}

fn safe(pkg: &str) -> String {
    pkg.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '_' { c } else { '_' })
        .collect()
}

pub fn load_cached() -> HashMap<String, (String, Option<Vec<u8>>)> {
    let mut out = HashMap::new();
    let Ok(dir) = std::fs::read_dir(meta_dir()) else {
        return out;
    };
    for e in dir.flatten() {
        let p = e.path();
        if p.extension().and_then(|x| x.to_str()) != Some("label") {
            continue;
        }
        let Some(pkg) = p.file_stem().and_then(|x| x.to_str()) else {
            continue;
        };
        let Some(label) = std::fs::read_to_string(&p).ok() else {
            continue;
        };
        let icon = std::fs::read(meta_dir().join(format!("{}.icon", safe(pkg)))).ok();
        out.insert(pkg.to_string(), (label, icon));
    }
    out
}

fn save(pkg: &str, label: &str, icon: Option<&[u8]>) {
    let dir = meta_dir();
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(dir.join(format!("{}.label", safe(pkg))), label);
    let icon_path = dir.join(format!("{}.icon", safe(pkg)));
    match icon {
        Some(bytes) => {
            let _ = std::fs::write(icon_path, bytes);
        }
        None => {
            let _ = std::fs::remove_file(icon_path);
        }
    }
}

pub fn is_cached(pkg: &str) -> bool {
    meta_dir().join(format!("{}.label", safe(pkg))).exists()
}

/// Resolve one APK into (label, icon bytes). Pulls it to the cache first.
fn resolve(serial: &str, pkg: &str) -> Option<(String, Option<Vec<u8>>)> {
    let listing = adb::sh(serial, &format!("pm path {pkg}")).ok()?;
    let remote = listing
        .lines()
        .find_map(|l| l.trim().strip_prefix("package:"))?
        .to_string();
    let size: u64 = adb::sh(serial, &format!("stat -c %s {remote}"))
        .ok()?
        .trim()
        .parse()
        .unwrap_or(0);
    if size == 0 || size > MAX_APK_BYTES {
        return None;
    }

    let local = cache_dir().join("pull.apk");
    let _ = std::fs::create_dir_all(cache_dir());
    let ok = std::process::Command::new("adb")
        .args(["-s", serial, "pull", &remote])
        .arg(&local)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        return None;
    }

    let parsed = apk_info::Apk::new(&local).ok().map(|apk| {
        let label = apk
            .get_application_label()
            .filter(|l| !l.trim().is_empty())
            .unwrap_or_else(|| adb::pretty_label(pkg));
        let icon = apk.get_application_icon().and_then(|p| {
            if p.to_ascii_lowercase().ends_with(".xml") {
                None // adaptive icon: layers are XML, skip
            } else {
                apk.read(&p).ok().map(|(data, _)| data)
            }
        });
        (label, icon)
    });
    let _ = std::fs::remove_file(&local);
    parsed
}

/// Background fetch. Emits `(pkg, label, icon)` as each app resolves.
pub fn fetch(serial: String, pkgs: Vec<String>) -> Receiver<(String, String, Option<Vec<u8>>)> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        for pkg in pkgs {
            if let Some((label, icon)) = resolve(&serial, &pkg) {
                save(&pkg, &label, icon.as_deref());
                if tx.send((pkg, label, icon)).is_err() {
                    break;
                }
            }
        }
    });
    rx
}