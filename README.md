# Android DEX · Rust

Samsung-DeX-style desktop for Linux, written in Rust. Free/open clean-room
alternative to [Android-DEX](https://github.com/Shrey113/Android-Dex) (closed
source, Flutter+Kotlin).

## How it works

Lazy architecture: reuse the ecosystem instead of rebuilding it.

- **Desktop UI** — Rust + egui (`eframe`). Launcher, taskbar, device panel.
- **Per-app window** — one `scrcpy --new-display=WxH/DPI --start-app=+<pkg>`
  process per app. scrcpy 5.x owns the virtual display, video, audio and input;
  each app gets a real resizable desktop window.
- **Device control** — `adb shell` (launch/kill/query) and `dumpsys` (battery,
  notifications, media). Root (`su -c`) is used when present.

No H.264 decoding, no scrcpy protocol reimplementation, no on-device helper.

## Run

```sh
cargo run --release          # needs: adb, scrcpy>=3, a connected device with USB debugging
```

## Roadmap

- [x] device detect, app grid, launch in virtual display, taskbar, battery
- [x] real app labels/icons (APK pulled once, parsed with `apk-info`, disk-cached)
- [ ] window focus/raise for an already-running app (currently one window per click)
- [x] notification stream (`dumpsys notification` parser)
- [x] media session panel (`dumpsys media_session`)
- [x] volume / wake / sleep / kill-app shortcuts, screenshot viewer
- [ ] per-app keyboard-mapping / gaming profile

## vs. Android DEX

Android DEX ships 5 Kotlin dex servers (`app_process`) + a 42 MB Kotlin
companion APK for shell- and app-context APIs. This project starts with plain
`adb shell` + `dumpsys`; an on-device Rust helper (or a thin APK shim) is added
only where adb cannot reach.
