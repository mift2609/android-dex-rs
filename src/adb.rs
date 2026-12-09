use std::process::Command;

/// Thin wrapper over the `adb` binary. All calls are synchronous; the UI
/// keeps them off the render thread by calling them from worker threads.
pub fn run(args: &[&str]) -> Result<String, String> {
    let out = Command::new("adb")
        .args(args)
        .output()
        .map_err(|e| format!("adb not runnable: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

pub fn sh(serial: &str, cmd: &str) -> Result<String, String> {
    run(&["-s", serial, "shell", cmd])
}

#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub serial: String,
    pub model: String,
}

pub fn devices() -> Result<Vec<Device>, String> {
    let text = run(&["devices", "-l"])?;
    Ok(parse_devices(&text))
}

pub fn parse_devices(text: &str) -> Vec<Device> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with("List of devices") {
                return None;
            }
            let mut it = line.split_whitespace();
            let serial = it.next()?.to_string();
            let rest: Vec<&str> = it.collect();
            if rest.first() != Some(&"device") && !rest.iter().any(|t| *t == "device") {
                return None; // offline / unauthorized
            }
            let model = rest
                .iter()
                .find_map(|t| t.strip_prefix("model:"))
                .unwrap_or(&serial)
                .replace('_', " ");
            Some(Device { serial, model })
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq)]
pub struct App {
    pub pkg: String,
    pub activity: String,
    pub label: String,
}

/// Launchable activities, one per package (first activity wins).
pub fn launchable_apps(serial: &str) -> Result<Vec<App>, String> {
    let text = sh(
        serial,
        "cmd package query-activities -a android.intent.action.MAIN -c android.intent.category.LAUNCHER",
    )?;
    Ok(parse_apps(&text))
}

pub fn parse_apps(text: &str) -> Vec<App> {
    let mut apps: Vec<App> = Vec::new();
    let mut pending_name: Option<String> = None;
    for line in text.lines() {
        let line = line.trim();
        if let Some(name) = line.strip_prefix("name=") {
            pending_name = Some(name.to_string());
        } else if let Some(pkg) = line.strip_prefix("packageName=") {
            if let Some(name) = pending_name.take() {
                if !apps.iter().any(|a| a.pkg == pkg) {
                    apps.push(App {
                        pkg: pkg.to_string(),
                        activity: name,
                        label: pretty_label(pkg),
                    });
                }
            }
        }
    }
    apps.sort_by(|a, b| a.label.to_lowercase().cmp(&b.label.to_lowercase()));
    apps
}

/// Best-effort display name from a package id: last segment, de-camelCased.
/// ponytail: no real app labels (needs PackageManager / aapt); derive from id
/// until the on-device helper lands.
pub fn pretty_label(pkg: &str) -> String {
    let seg = pkg.rsplit('.').next().unwrap_or(pkg);
    let mut out = String::new();
    for (i, c) in seg.chars().enumerate() {
        if i > 0 && c.is_uppercase() {
            out.push(' ');
        }
        out.push(if i == 0 { c.to_ascii_uppercase() } else { c });
    }
    if out.is_empty() {
        pkg.to_string()
    } else {
        out
    }
}

pub fn battery(serial: &str) -> Option<u8> {
    let text = sh(serial, "dumpsys battery").ok()?;
    parse_battery(&text)
}

pub fn parse_battery(text: &str) -> Option<u8> {
    text.lines()
        .find_map(|l| l.trim().strip_prefix("level:"))
        .and_then(|v| v.trim().parse().ok())
}

pub fn is_root(serial: &str) -> bool {
    sh(serial, "su -c id")
        .map(|s| s.contains("uid=0"))
        .unwrap_or(false)
}

/// Globals that make the virtual display behave like a desktop: freeform
/// windows on external displays, and apps that don't declare multi-display
/// support allowed to run there anyway (Samsung DeX needs both).
pub fn enable_desktop(serial: &str) -> Result<String, String> {
    sh(
        serial,
        "settings put global enable_freeform_support 1; \
         settings put global force_allow_on_external_displays 1",
    )
}

/// Launch an app onto the virtual desktop display as a freeform window.
pub fn start_on_display(
    serial: &str,
    display: i64,
    pkg: &str,
    activity: &str,
) -> Result<String, String> {
    sh(
        serial,
        &format!("am start --display {display} --windowingMode 5 -n {pkg}/{activity}"),
    )
}

/// Inject an `input` event into a specific display (mouse/keyboard on the DeX
/// desktop). `args` is the command + operands, e.g. `tap 100 200`.
pub fn input_display(serial: &str, display: i64, args: &str) -> Result<String, String> {
    sh(serial, &format!("input -d {display} {args}"))
}

#[derive(Clone, Debug, PartialEq)]
pub struct Notif {
    pub pkg: String,
    pub title: String,
    pub text: String,
}

/// Active notifications from `dumpsys notification --noredact`.
pub fn notifications(serial: &str) -> Vec<Notif> {
    let Ok(text) = sh(serial, "dumpsys notification --noredact") else {
        return vec![];
    };
    parse_notifications(&text)
}

pub fn parse_notifications(text: &str) -> Vec<Notif> {
    let mut out: Vec<Notif> = Vec::new();
    for line in text.lines() {
        if line.trim_start().starts_with("StatusBarNotification(") {
            break; // second listing: duplicates, no extras
        }
        let t = line.trim();
        if t.starts_with("NotificationRecord(") {
            out.push(Notif { pkg: field(t, "pkg="), title: String::new(), text: String::new() });
            continue;
        }
        let Some(cur) = out.last_mut() else { continue };
        if cur.title.is_empty() {
            if let Some(v) = paren_value(t, "android.title=") {
                cur.title = v;
                continue;
            }
        }
        if cur.text.is_empty() {
            if let Some(v) = paren_value(t, "android.text=") {
                cur.text = v;
            }
        }
    }
    out.retain(|n| !n.title.is_empty() || !n.text.is_empty());
    out
}

/// First whitespace-delimited token after `key`.
fn field(line: &str, key: &str) -> String {
    line.find(key)
        .map(|i| line[i + key.len()..].split_whitespace().next().unwrap_or("").to_string())
        .unwrap_or_default()
}

/// `android.title=String (Hello)` / `=SpannableString (Hi)` → `Hello`.
fn paren_value(line: &str, key: &str) -> Option<String> {
    let rest = &line[line.find(key)? + key.len()..];
    let open = rest.find('(')?;
    let close = rest.rfind(')')?;
    if close <= open {
        return None;
    }
    Some(rest[open + 1..close].to_string())
}

#[derive(Clone, Debug, PartialEq)]
pub struct Media {
    pub pkg: String,
    pub state: Option<i32>,
    pub title: String,
    pub artist: String,
}

/// Current media sessions from `dumpsys media_session`.
pub fn media(serial: &str) -> Vec<Media> {
    let Ok(text) = sh(serial, "dumpsys media_session") else {
        return vec![];
    };
    parse_media(&text)
}

pub fn parse_media(text: &str) -> Vec<Media> {
    let mut out: Vec<Media> = Vec::new();
    for line in text.lines() {
        let t = line.trim();
        if let Some(pkg) = t.strip_prefix("package=") {
            out.push(Media {
                pkg: pkg.trim().to_string(),
                state: None,
                title: String::new(),
                artist: String::new(),
            });
            continue;
        }
        let Some(cur) = out.last_mut() else { continue };
        if let Some(rest) = t.strip_prefix("state=PlaybackState {") {
            cur.state = rest
                .split(',')
                .find_map(|kv| kv.trim().strip_prefix("state="))
                .and_then(|v| v.trim().parse().ok());
        } else if let Some(rest) = t.strip_prefix("metadata:") {
            if let Some(i) = rest.find("description=") {
                let desc = &rest[i + "description=".len()..];
                let mut parts = desc.splitn(2, ", ");
                cur.title = parts.next().unwrap_or("").trim().to_string();
                cur.artist = parts.next().unwrap_or("").trim().to_string();
            }
        }
    }
    out.retain(|m| !m.title.is_empty() || m.state.is_some());
    out
}

// ---- actions ----

pub fn force_stop(serial: &str, pkg: &str) -> Result<String, String> {
    sh(serial, &format!("am force-stop {pkg}"))
}

pub fn media_dispatch(serial: &str, key: &str) -> Result<String, String> {
    sh(serial, &format!("cmd media_session dispatch {key}"))
}

/// dir: raise | lower | mute | same
pub fn volume(serial: &str, dir: &str) -> Result<String, String> {
    sh(serial, &format!("cmd media_session volume --stream 3 --adj {dir}"))
}

pub fn keyevent(serial: &str, code: &str) -> Result<String, String> {
    sh(serial, &format!("input keyevent {code}"))
}

pub fn run_bytes(args: &[&str]) -> Result<Vec<u8>, String> {
    let out = Command::new("adb")
        .args(args)
        .output()
        .map_err(|e| format!("adb not runnable: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(out.stdout)
}

/// PNG screenshot of the device's main display.
pub fn screenshot(serial: &str) -> Result<Vec<u8>, String> {
    run_bytes(&["-s", serial, "exec-out", "screencap", "-p"])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn devices_parsed() {
        let t = "List of devices attached\nRRCRB00Z6MV        device usb:1-1 product:b5qxxx model:SM_F731B device:b2q transport_id:2\n";
        let d = parse_devices(t);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].serial, "RRCRB00Z6MV");
        assert_eq!(d[0].model, "SM F731B");
    }

    #[test]
    fn apps_dedup_and_label() {
        let t = "      name=com.samsung.android.dialer.DialtactsActivity\n      packageName=com.samsung.android.dialer\n        name=com.samsung.android.dialer.DialerApplication\n      packageName=com.samsung.android.dialer\n";
        let a = parse_apps(t);
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].pkg, "com.samsung.android.dialer");
        assert_eq!(a[0].label, "Dialer");
    }

    #[test]
    fn battery_level() {
        assert_eq!(parse_battery("  status: 2\n  level: 53\n"), Some(53));
    }

    #[test]
    fn notif_parsed() {
        let t = "  Notification List:\n    NotificationRecord(0x1: pkg=com.sec.android.daemonapp user=UserHandle{0} id=5 tag=null importance=3 key=x)\n      icon=Icon(typ=RESOURCE pkg=com.sec.android.daemonapp id=0x1)\n            extras={\n                android.title=String (Jakarta | Hujan)\n                android.text=String (Hujan akan berhenti semalam)\n            }\n    StatusBarNotification(pkg=android id=47 key=y)\n";
        let n = parse_notifications(t);
        assert_eq!(n.len(), 1);
        assert_eq!(n[0].pkg, "com.sec.android.daemonapp");
        assert_eq!(n[0].title, "Jakarta | Hujan");
        assert_eq!(n[0].text, "Hujan akan berhenti semalam");
    }

    #[test]
    fn media_parsed() {
        let t = "Sessions Stack - have 1 sessions:\n  Player com.spotify.music/Player/1 (userId=0)\n    package=com.spotify.music\n    launchIntent=null\n    state=PlaybackState {state=3, position=1, speed=1.0}\n    metadata: size=1, description=Song, Artist\n";
        let m = parse_media(t);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].pkg, "com.spotify.music");
        assert_eq!(m[0].state, Some(3));
        assert_eq!(m[0].title, "Song");
        assert_eq!(m[0].artist, "Artist");
    }
}
