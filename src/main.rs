mod adb;
mod keymap;
mod labels;
mod scrcpy;

use std::collections::HashMap;
use std::sync::mpsc::{channel, Receiver};
use std::thread;

use adb::{App, Device, Media, Notif};
use scrcpy::Window;

const DESKTOP_TITLE: &str = "Android DEX Desktop";

/// Everything pulled from the device in one background pass.
struct Report {
    devices: Vec<Device>,
    apps: Vec<App>,
    battery: Option<u8>,
    root: bool,
    notifs: Vec<Notif>,
    media: Vec<Media>,
    error: Option<String>,
}

/// An app waiting for the desktop display id to arrive.
struct Pending {
    pkg: String,
    label: String,
    activity: String,
}

struct DexApp {
    devices: Vec<Device>,
    device: usize,
    apps: Vec<App>,
    desktop: Option<Window>,
    pending: Option<Pending>,
    battery: Option<u8>,
    root: bool,
    notifs: Vec<Notif>,
    media: Vec<Media>,
    shot: Option<eframe::egui::TextureHandle>,
    show_shot: bool,
    labels: HashMap<String, String>,
    icons: HashMap<String, eframe::egui::TextureHandle>,
    label_rx: Option<Receiver<(String, String, Option<Vec<u8>>)>>,
    keymap: keymap::Keymap,
    km_pkg: Option<String>,
    km_rows: Vec<keymap::Row>,
    status: String,
    rx: Option<Receiver<Report>>,
    filter: String,
    width: u32,
    height: u32,
    dpi: u32,
}

impl DexApp {
    fn new() -> Self {
        let mut app = Self {
            devices: Vec::new(),
            device: 0,
            apps: Vec::new(),
            desktop: None,
            pending: None,
            battery: None,
            root: false,
            notifs: Vec::new(),
            media: Vec::new(),
            shot: None,
            show_shot: false,
            labels: HashMap::new(),
            icons: HashMap::new(),
            label_rx: None,
            keymap: keymap::load(),
            km_pkg: None,
            km_rows: Vec::new(),
            status: "starting…".into(),
            rx: None,
            filter: String::new(),
            width: 1920,
            height: 1080,
            dpi: 420,
        };
        app.refresh();
        app
    }

    fn serial(&self) -> Option<String> {
        self.devices.get(self.device).map(|d| d.serial.clone())
    }

    /// Kick off a background refresh; results arrive via the channel.
    fn refresh(&mut self) {
        if self.rx.is_some() {
            return;
        }
        let (tx, rx) = channel();
        self.rx = Some(rx);
        self.status = "loading device…".into();
        thread::spawn(move || {
            let report = match adb::devices() {
                Err(e) => Report {
                    devices: vec![],
                    apps: vec![],
                    battery: None,
                    root: false,
                    notifs: vec![],
                    media: vec![],
                    error: Some(e),
                },
                Ok(devices) => {
                    let serial = devices.first().map(|d| d.serial.clone());
                    let s = serial.as_deref();
                    let apps = s.and_then(|s| adb::launchable_apps(s).ok()).unwrap_or_default();
                    let battery = s.and_then(adb::battery);
                    let root = s.map(adb::is_root).unwrap_or(false);
                    let notifs = s.map(adb::notifications).unwrap_or_default();
                    let media = s.map(adb::media).unwrap_or_default();
                    Report { devices, apps, battery, root, notifs, media, error: None }
                }
            };
            let _ = tx.send(report);
        });
    }

    /// Grab a PNG from the device and turn it into a texture.
    fn screenshot(&mut self, ctx: &eframe::egui::Context) {
        let Some(serial) = self.serial() else {
            self.status = "no device".into();
            return;
        };
        match adb::screenshot(&serial) {
            Ok(bytes) => match image::load_from_memory(&bytes) {
                Ok(img) => {
                    let rgba = img.to_rgba8();
                    let size = [rgba.width() as usize, rgba.height() as usize];
                    let color = eframe::egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
                    self.shot = Some(ctx.load_texture("shot", color, eframe::egui::TextureOptions::LINEAR));
                    self.show_shot = true;
                    self.status = "screenshot".into();
                }
                Err(e) => self.status = format!("decode: {e}"),
            },
            Err(e) => self.status = e,
        }
    }

    /// Open (or raise) the DeX desktop window.
    fn open_desktop(&mut self) {
        let Some(serial) = self.serial() else {
            self.status = "no device".into();
            return;
        };
        if let Some(w) = &self.desktop {
            let title = w.title.clone();
            self.status = if scrcpy::focus(&title) {
                "desktop focused".into()
            } else {
                "desktop already open".into()
            };
            return;
        }
        if let Err(e) = adb::enable_desktop(&serial) {
            self.status = e;
        }
        match scrcpy::launch_desktop(&serial, DESKTOP_TITLE, self.width, self.height, self.dpi) {
            Ok(w) => {
                self.desktop = Some(w);
                self.status = "desktop starting…".into();
            }
            Err(e) => self.status = format!("scrcpy failed: {e}"),
        }
    }

    /// Launch an app as a freeform window on the desktop display, starting the
    /// desktop first if needed.
    fn open_app(&mut self, pkg: &str, label: &str, activity: &str) {
        if self.serial().is_none() {
            self.status = "no device".into();
            return;
        }
        if self.desktop.is_none() {
            self.open_desktop();
            if self.desktop.is_none() {
                return;
            }
        }
        self.pending = Some(Pending {
            pkg: pkg.to_string(),
            label: label.to_string(),
            activity: activity.to_string(),
        });
        self.flush_pending();
    }

    /// Once the display id is known, start the pending app on it.
    fn flush_pending(&mut self) {
        let Some(p) = self.pending.as_ref() else { return };
        let Some(id) = self.desktop.as_ref().and_then(|w| w.display()) else {
            return;
        };
        let Some(serial) = self.serial() else { return };
        let (pkg, label, activity) = (p.pkg.clone(), p.label.clone(), p.activity.clone());
        self.status = match adb::start_on_display(&serial, id, &pkg, &activity) {
            Ok(_) => {
                if let Some(w) = &self.desktop {
                    scrcpy::focus(&w.title);
                }
                format!("{label} → display {id}")
            }
            Err(e) => e,
        };
        self.pending = None;
    }

    /// Real label when known, else the package-derived fallback.
    fn app_label(&self, a: &App) -> String {
        self.labels.get(&a.pkg).cloned().unwrap_or_else(|| a.label.clone())
    }

    /// Decode PNG/WebP/JPEG icon bytes and keep the texture for this package.
    fn set_icon(&mut self, ctx: &eframe::egui::Context, pkg: &str, bytes: &[u8]) {
        if self.icons.contains_key(pkg) {
            return;
        }
        let Ok(img) = image::load_from_memory(bytes) else {
            return;
        };
        let rgba = img.to_rgba8();
        let size = [rgba.width() as usize, rgba.height() as usize];
        let color = eframe::egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
        let tex = ctx.load_texture(format!("icon:{pkg}"), color, eframe::egui::TextureOptions::LINEAR);
        self.icons.insert(pkg.to_string(), tex);
    }

    /// Resolve labels/icons for apps not yet in the on-disk cache.
    fn fetch_labels(&mut self, serial: &str) {
        if self.label_rx.is_some() {
            return;
        }
        let missing: Vec<String> = self
            .apps
            .iter()
            .filter(|a| !labels::is_cached(&a.pkg))
            .map(|a| a.pkg.clone())
            .collect();
        if missing.is_empty() {
            return;
        }
        self.label_rx = Some(labels::fetch(serial.to_string(), missing));
    }

    fn open_keymap(&mut self, pkg: &str) {
        self.km_rows = self
            .keymap
            .get(pkg)
            .map(|m| {
                m.iter()
                    .map(|(k, a)| keymap::Row { key: k.clone(), action: a.clone() })
                    .collect()
            })
            .unwrap_or_default();
        self.km_pkg = Some(pkg.to_string());
    }

    /// Send a macro action to the device via `adb shell input`.
    fn run_action(&mut self, action: &str) {
        let Some(serial) = self.serial() else {
            self.status = "no device".into();
            return;
        };
        let Some(cmd) = keymap::command(action) else {
            self.status = format!("bad action: {action}");
            return;
        };
        self.status = match adb::sh(&serial, &cmd) {
            Ok(_) => format!("→ {action}"),
            Err(e) => e,
        };
    }

    fn save_keymap(&mut self) {
        let Some(pkg) = self.km_pkg.clone() else {
            return;
        };
        let map: std::collections::BTreeMap<String, String> = self
            .km_rows
            .iter()
            .filter(|r| !r.key.trim().is_empty() && !r.action.trim().is_empty())
            .map(|r| (r.key.trim().to_string(), r.action.trim().to_string()))
            .collect();
        self.keymap.insert(pkg, map);
        self.status = match keymap::save(&self.keymap) {
            Ok(_) => "keymap saved".into(),
            Err(e) => e.to_string(),
        };
    }
}

enum Act {
    Dispatch(&'static str),
    Vol(&'static str),
    Key(&'static str),
    Stop(String),
}

impl DexApp {
    fn act(&mut self, a: Act) {
        let Some(serial) = self.serial() else { return };
        let r = match a {
            Act::Dispatch(k) => adb::media_dispatch(&serial, k),
            Act::Vol(d) => adb::volume(&serial, d),
            Act::Key(k) => adb::keyevent(&serial, k),
            Act::Stop(pkg) => adb::force_stop(&serial, &pkg),
        };
        self.status = match r {
            Ok(_) => "ok".into(),
            Err(e) => e,
        };
    }
}

impl eframe::App for DexApp {
    fn ui(&mut self, ui: &mut eframe::egui::Ui, _frame: &mut eframe::Frame) {
        use eframe::egui;
        let ctx = ui.ctx().clone();

        // Drain background report.
        if let Some(rx) = &self.rx {
            if let Ok(r) = rx.try_recv() {
                self.devices = r.devices;
                self.apps = r.apps;
                self.battery = r.battery;
                self.root = r.root;
                self.notifs = r.notifs;
                self.media = r.media;
                self.device = self.device.min(self.devices.len().saturating_sub(1));
                self.status = match r.error {
                    Some(e) => e,
                    None => format!("{} apps · {} device(s)", self.apps.len(), self.devices.len()),
                };
                self.rx = None;

                for (pkg, (lbl, icon)) in labels::load_cached() {
                    self.labels.insert(pkg.clone(), lbl);
                    if let Some(bytes) = &icon {
                        self.set_icon(&ctx, &pkg, bytes);
                    }
                }
                if let Some(serial) = self.serial() {
                    self.fetch_labels(&serial);
                }
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(200));
            }
        }

        // Drop the desktop window when its scrcpy exited; then start any app
        // that was waiting for the display id.
        if let Some(w) = &mut self.desktop {
            if !w.alive() {
                self.desktop = None;
            }
        }
        self.flush_pending();

        // Drain incremental label/icon results as they resolve.
        if self.label_rx.is_some() {
            let mut got = Vec::new();
            if let Some(rx) = &self.label_rx {
                while let Ok(x) = rx.try_recv() {
                    got.push(x);
                }
            }
            for (pkg, lbl, icon) in got {
                self.labels.insert(pkg.clone(), lbl);
                if let Some(bytes) = &icon {
                    self.set_icon(&ctx, &pkg, bytes);
                }
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(500));
        }

        egui::Panel::top("bar").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading("Android DEX · Rust");
                ui.separator();
                let current = self
                    .devices
                    .get(self.device)
                    .map(|d| d.model.clone())
                    .unwrap_or_else(|| "no device".into());
                egui::ComboBox::from_id_salt("dev")
                    .selected_text(current)
                    .show_ui(ui, |ui| {
                        for (i, d) in self.devices.iter().enumerate() {
                            ui.selectable_value(&mut self.device, i, &d.model);
                        }
                    });
                if let Some(b) = self.battery {
                    ui.label(format!("🔋 {b}%"));
                }
                if self.root {
                    ui.label("root");
                }
                if ui.button("Refresh").clicked() {
                    self.refresh();
                }
                if ui.button("Desktop").clicked() {
                    self.open_desktop();
                }
                if ui.button("Screenshot").clicked() {
                    self.screenshot(&ctx);
                }
                ui.separator();
                ui.label("display");
                ui.add(egui::DragValue::new(&mut self.width).speed(1.0).range(320..=4096));
                ui.label("x");
                ui.add(egui::DragValue::new(&mut self.height).speed(1.0).range(320..=4096));
                ui.label("dpi");
                ui.add(egui::DragValue::new(&mut self.dpi).speed(1.0).range(120..=640));
            });
        });

        egui::Panel::bottom("tasks").show(ui, |ui| {
            let mut close = false;
            let mut focus = false;
            ui.horizontal_wrapped(|ui| {
                match &self.desktop {
                    None => {
                        ui.weak("no desktop — press Desktop or pick an app");
                    }
                    Some(w) => {
                        ui.group(|ui| {
                            let id = w
                                .display()
                                .map(|d| format!("  (display {d})"))
                                .unwrap_or_default();
                            ui.label(format!("{}{id}", w.title));
                            if ui.small_button("⬈").clicked() {
                                focus = true;
                            }
                            if ui.small_button("✕").clicked() {
                                close = true;
                            }
                        });
                    }
                }
            });
            if focus {
                if let Some(w) = &self.desktop {
                    scrcpy::focus(&w.title);
                }
            }
            if close {
                if let Some(mut w) = self.desktop.take() {
                    let _ = w.child.kill();
                    self.status = "desktop closed".into();
                }
            }
            ui.horizontal(|ui| {
                ui.weak(&self.status);
            });
        });

        egui::Panel::right("side").default_size(320.0).show(ui, |ui| {
            let mut acts: Vec<Act> = Vec::new();
            ui.horizontal(|ui| {
                ui.strong(format!("Notifications ({})", self.notifs.len()));
                if ui.small_button("⟳").clicked() {
                    self.refresh();
                }
            });
            egui::ScrollArea::vertical().max_height(240.0).id_salt("notifs")
                .show(ui, |ui| {
                    for n in &self.notifs {
                        ui.group(|ui| {
                            ui.strong(&n.title);
                            if !n.text.is_empty() {
                                ui.label(&n.text);
                            }
                            ui.weak(&n.pkg);
                        });
                    }
                });
            ui.separator();
            ui.strong("Media");
            if self.media.is_empty() {
                ui.weak("no active session");
            }
            for m in &self.media {
                ui.group(|ui| {
                    ui.strong(if m.title.is_empty() { &m.pkg } else { &m.title });
                    if !m.artist.is_empty() {
                        ui.label(&m.artist);
                    }
                    ui.horizontal(|ui| {
                        if ui.button("⏮").clicked() {
                            acts.push(Act::Dispatch("previous"));
                        }
                        if ui.button("⏯").clicked() {
                            acts.push(Act::Dispatch("play-pause"));
                        }
                        if ui.button("⏭").clicked() {
                            acts.push(Act::Dispatch("next"));
                        }
                    });
                });
            }
            ui.separator();
            ui.horizontal(|ui| {
                if ui.button("Vol −").clicked() {
                    acts.push(Act::Vol("lower"));
                }
                if ui.button("Vol +").clicked() {
                    acts.push(Act::Vol("raise"));
                }
                if ui.button("Mute").clicked() {
                    acts.push(Act::Key("KEYCODE_VOLUME_MUTE"));
                }
            });
            ui.horizontal(|ui| {
                if ui.button("Wake").clicked() {
                    acts.push(Act::Key("KEYCODE_WAKEUP"));
                }
                if ui.button("Sleep").clicked() {
                    acts.push(Act::Key("KEYCODE_SLEEP"));
                }
                if ui.button("Home").clicked() {
                    acts.push(Act::Key("KEYCODE_HOME"));
                }
                if ui.button("Back").clicked() {
                    acts.push(Act::Key("KEYCODE_BACK"));
                }
            });
            for a in acts {
                self.act(a);
            }
        });

        egui::CentralPanel::default().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label("Filter");
                ui.text_edit_singleline(&mut self.filter);
            });
            ui.separator();
            let filter = self.filter.to_lowercase();
            let mut to_launch: Option<(String, String, String)> = None;
            let mut to_stop: Option<String> = None;
            let mut to_keymap: Option<String> = None;
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    for a in &self.apps {
                        let lbl = self.app_label(a);
                        if !filter.is_empty()
                            && !lbl.to_lowercase().contains(&filter)
                            && !a.pkg.to_lowercase().contains(&filter)
                        {
                            continue;
                        }
                        let b = match self.icons.get(&a.pkg) {
                            Some(tex) => {
                                let img = egui::Image::from_texture(tex)
                                    .fit_to_exact_size(egui::vec2(32.0, 32.0));
                                egui::Button::image_and_text(img, &lbl)
                            }
                            None => egui::Button::new(&lbl),
                        };
                        let btn = ui.add_sized([180.0, 64.0], b);
                        if btn.clicked() {
                            to_launch = Some((a.pkg.clone(), lbl.clone(), a.activity.clone()));
                        }
                        let btn = btn.on_hover_text(&a.pkg);
                        btn.context_menu(|ui| {
                            if ui.button("Open").clicked() {
                                to_launch = Some((a.pkg.clone(), lbl.clone(), a.activity.clone()));
                                ui.close();
                            }
                            if ui.button("Stop app").clicked() {
                                to_stop = Some(a.pkg.clone());
                                ui.close();
                            }
                            if ui.button("Keymap…").clicked() {
                                to_keymap = Some(a.pkg.clone());
                                ui.close();
                            }
                        });
                    }
                });
            });
            if let Some((pkg, label, activity)) = to_launch {
                self.open_app(&pkg, &label, &activity);
            }
            if let Some(pkg) = to_stop {
                self.act(Act::Stop(pkg));
            }
            if let Some(pkg) = to_keymap {
                self.open_keymap(&pkg);
            }
        });

        if self.show_shot {
            let mut open = true;
            if let Some(tex) = &self.shot {
                let img = egui::load::SizedTexture::new(tex.id(), tex.resolution_vec2());
                egui::Window::new("Screenshot").open(&mut open).show(&ctx, |ui| {
                    ui.image(img);
                });
            }
            self.show_shot = open;
        }

        if let Some(pkg) = self.km_pkg.clone() {
            let mut open = true;
            let mut remove: Option<usize> = None;
            egui::Window::new(format!("Keymap · {pkg}"))
                .open(&mut open)
                .show(&ctx, |ui| {
                    ui.label(
                        "host key → adb input   (tap X Y · swipe X1 Y1 X2 Y2 [ms] · key CODE · text STR)",
                    );
                    for (i, row) in self.km_rows.iter_mut().enumerate() {
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut row.key)
                                    .desired_width(70.0)
                                    .hint_text("key"),
                            );
                            ui.label("→");
                            ui.add(
                                egui::TextEdit::singleline(&mut row.action)
                                    .desired_width(240.0)
                                    .hint_text("tap 540 1200"),
                            );
                            if ui.small_button("✕").clicked() {
                                remove = Some(i);
                            }
                        });
                    }
                    if let Some(i) = remove {
                        self.km_rows.remove(i);
                    }
                    ui.horizontal(|ui| {
                        if ui.button("+ row").clicked() {
                            self.km_rows.push(keymap::Row::default());
                        }
                        if ui.button("Save").clicked() {
                            self.save_keymap();
                        }
                    });

                    ui.separator();
                    ui.weak("focus this window and press a mapped key to fire it");
                    let pressed: Vec<String> = ctx.input(|i| {
                        i.events
                            .iter()
                            .filter_map(|e| match e {
                                egui::Event::Key { key, pressed: true, .. } => {
                                    Some(key.name().to_string())
                                }
                                _ => None,
                            })
                            .collect()
                    });
                    let mut fire: Vec<String> = Vec::new();
                    if !pressed.is_empty() && ctx.memory(|m| m.focused().is_none()) {
                        for k in pressed {
                            if let Some(r) =
                                self.km_rows.iter().find(|r| r.key.eq_ignore_ascii_case(&k))
                            {
                                fire.push(r.action.clone());
                            }
                        }
                    }
                    for a in fire {
                        self.run_action(&a);
                    }
                });
            if !open {
                self.km_pkg = None;
            }
        }
    }
}

fn main() -> eframe::Result<()> {
    let opts = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default().with_inner_size([1100.0, 720.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Android DEX · Rust",
        opts,
        Box::new(|_cc| Ok(Box::new(DexApp::new()))),
    )
}
