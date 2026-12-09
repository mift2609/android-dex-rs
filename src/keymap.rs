//! Per-app keyboard macros. Maps a host key to an `adb shell input` action,
//! e.g. `F1 -> tap 540 1200`, `W -> swipe 540 1600 540 1200 200`.
//!
//! ponytail: keys are captured while the launcher window is focused, so this is
//! a macro pad, not an in-game overlay. Real-time remapping would need to hook
//! the scrcpy window's input (Wayland global grab — not portable). Upgrade path:
//! ship a keymap to scrcpy via a custom control-socket client.

use std::collections::BTreeMap;
use std::path::PathBuf;

/// pkg -> (key name -> action)
pub type Keymap = BTreeMap<String, BTreeMap<String, String>>;

fn path() -> PathBuf {
    crate::labels::cache_dir().join("keymap.json")
}

pub fn load() -> Keymap {
    std::fs::read_to_string(path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save(m: &Keymap) -> std::io::Result<()> {
    let p = path();
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(p, serde_json::to_string_pretty(m).unwrap_or_default())
}

/// Translate a macro action into the full `adb shell` command, or None if the
/// verb is unknown / has no arguments.
pub fn command(action: &str) -> Option<String> {
    let mut it = action.split_whitespace();
    let verb = it.next()?;
    let rest = action.trim_start()[verb.len()..].trim();
    if rest.is_empty() {
        return None;
    }
    match verb {
        "tap" | "swipe" | "text" => Some(format!("input {action}")),
        "key" => Some(format!("input keyevent {rest}")),
        _ => None,
    }
}

#[derive(Default, Clone, Debug, PartialEq)]
pub struct Row {
    pub key: String,
    pub action: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands() {
        assert_eq!(command("tap 540 1200").as_deref(), Some("input tap 540 1200"));
        assert_eq!(command("key HOME").as_deref(), Some("input keyevent HOME"));
        assert_eq!(command("swipe 1 2 3 4 200").as_deref(), Some("input swipe 1 2 3 4 200"));
        assert_eq!(command("key"), None);
        assert_eq!(command("bogus 1"), None);
    }

    #[test]
    fn roundtrip() {
        let mut m = Keymap::new();
        m.entry("com.x".into())
            .or_default()
            .insert("F1".into(), "tap 1 2".into());
        let s = serde_json::to_string(&m).unwrap();
        assert_eq!(serde_json::from_str::<Keymap>(&s).unwrap(), m);
    }
}
