//! Thin scrcpy orchestration. The Rust side owns no video: scrcpy creates one
//! virtual display and mirrors it in a single window. On Samsung that display
//! becomes a DeX desktop (secondary home + taskbar). Apps are launched onto it
//! with `am start --display <id>` (see `adb::start_on_display`).

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;

/// The desktop window: one scrcpy process owning the virtual display.
pub struct Window {
    pub title: String,
    pub child: Child,
    /// Display id reported by the scrcpy server, set asynchronously.
    display: Arc<Mutex<Option<i64>>>,
}

impl Window {
    pub fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    /// The virtual display id, once the server has reported it.
    pub fn display(&self) -> Option<i64> {
        *self.display.lock().unwrap()
    }
}

/// Start scrcpy on a fresh virtual display and mirror it in one window.
pub fn launch_desktop(
    serial: &str,
    title: &str,
    width: u32,
    height: u32,
    dpi: u32,
) -> std::io::Result<Window> {
    let mut child = Command::new("scrcpy")
        .args([
            "-s",
            serial,
            &format!("--new-display={width}x{height}/{dpi}"),
            &format!("--window-title={title}"),
            "--no-audio",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;

    let display = Arc::new(Mutex::new(None));
    if let Some(err) = child.stderr.take() {
        let cell = display.clone();
        thread::spawn(move || {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                if let Some(id) = parse_display_id(&line) {
                    *cell.lock().unwrap() = Some(id);
                }
            }
        });
    }

    Ok(Window {
        title: title.to_string(),
        child,
        display,
    })
}

/// `[server] INFO: New display: 1920x1080/420 (id=77)` → `77`.
fn parse_display_id(line: &str) -> Option<i64> {
    let rest = &line[line.find("New display")?..];
    let rest = &rest[rest.find("(id=")? + 4..];
    rest.split(')').next()?.trim().parse().ok()
}

/// Bring an already-open window to the front. niri IPC, wmctrl fallback.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_window_by_title() {
        let json = r#"[{"id":77,"title":"OC | Greeting","app_id":"kitty"},
                       {"id":78,"title":"Android DEX Desktop","app_id":"scrcpy"}]"#;
        assert_eq!(find_window_id(json, "Android DEX Desktop"), Some(78));
        assert_eq!(find_window_id(json, "nope"), None);
        assert_eq!(find_window_id("not json", "x"), None);
    }

    #[test]
    fn display_id_parsed() {
        assert_eq!(
            parse_display_id("[server] INFO: New display: 1920x1080/420 (id=77)"),
            Some(77)
        );
        assert_eq!(parse_display_id("Device: [samsung] SM-F731B"), None);
    }
}
