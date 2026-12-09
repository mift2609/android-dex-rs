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
}
