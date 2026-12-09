use std::process::{Child, Command};

/// One mirrored app: a running scrcpy instance owning its own desktop window.
pub struct Window {
    #[allow(dead_code)]
    pub pkg: String,
    pub title: String,
    pub child: Child,
}

impl Window {
    pub fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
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
        title: format!("{title} ({pkg})"),
        child,
    })
}
