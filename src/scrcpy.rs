use std::process::{Child, Command};

/// One mirrored app: a running scrcpy instance owning its own desktop window.
pub struct Window {
    pub pkg: String,
    pub title: String,
    pub child: Child,
}

impl Window {
    pub fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

/// Bring an already-open scrcpy window to the front.
/// niri (Wayland) via its IPC; wmctrl fallback on X11. Returns false if the
/// window is not in the compositor's list (e.g. closed already).
pub fn focus(title: &str) -> bool {
    niri_focus(title) || wmctrl_focus(title)
}

fn niri_focus(title: &str) -> bool {
    let Ok(out) = Command::new("niri").args(["msg", "--json", "windows"]).output() else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let Ok(json) = String::from_utf8(out.stdout) else {
        return false;
    };
    let Some(id) = find_window_id(&json, title) else {
        return false;
    };
    Command::new("niri")
        .args(["msg", "action", "focus-window", "--id", &id.to_string()])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Window id whose title matches exactly (`niri msg --json windows` shape).
fn find_window_id(json: &str, title: &str) -> Option<u64> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    v.as_array()?
        .iter()
        .find(|w| w.get("title").and_then(|t| t.as_str()) == Some(title))
        .and_then(|w| w.get("id"))
        .and_then(|i| i.as_u64())
}

fn wmctrl_focus(title: &str) -> bool {
    Command::new("wmctrl")
        .args(["-a", title])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Launch an app on a fresh virtual display (DeX-style window).
/// scrcpy does the video/input/audio work; we only orchestrate.
pub fn launch(
    serial: &str,
    pkg: &str,
    title: &str,
    width: u32,
    height: u32,
    dpi: u32,
) -> std::io::Result<Window> {
    let child = Command::new("scrcpy")
        .args([
            "-s",
            serial,
            &format!("--new-display={width}x{height}/{dpi}"),
            &format!("--start-app=+{pkg}"),
            &format!("--window-title={title}"),
        ])
        .spawn()?;
    Ok(Window {
        pkg: pkg.to_string(),
        title: title.to_string(),
        child,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_window_by_title() {
        let json = r#"[{"id":77,"title":"OC | Greeting","app_id":"kitty"},
                       {"id":78,"title":"Dialer (com.samsung.android.dialer)","app_id":"scrcpy"}]"#;
        assert_eq!(find_window_id(json, "Dialer (com.samsung.android.dialer)"), Some(78));
        assert_eq!(find_window_id(json, "nope"), None);
        assert_eq!(find_window_id("not json", "x"), None);
    }
}
