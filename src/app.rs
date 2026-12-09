//! The window: Overview, Games, Settings and Log tabs, plus tray handling.
use crate::config::{self, expand, Config, EmuCfg, Kind};
use crate::emu::Emulator;
use crate::platform;
use crate::sync::Prefer;
use crate::worker::{self, Cmd, ConfigRef, SharedRef};
use eframe::egui::{self, Color32, RichText};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex, RwLock};

#[derive(PartialEq, Clone, Copy)]
enum Tab {
    Overview,
    Games,
    Settings,
    Log,
}

enum TrayMsg {
    Show,
    Sync,
    Quit,
}

pub struct App {
    cfg: ConfigRef,
    shared: SharedRef,
    tx: Sender<Cmd>,
    tab: Tab,
    tray: Option<platform::Tray>,
    tray_rx: Receiver<TrayMsg>,
    quitting: bool,
    // games tab
    search: String,
    platform: String,
    roms_requested: bool,
    // settings tab
    draft: Config,
    draft_urls: String,
    token_input: String,
    autostart: bool,
    settings_msg: Option<(bool, String)>,
    last_tooltip: String,
}

const OK: Color32 = Color32::from_rgb(70, 170, 110);
const WARN: Color32 = Color32::from_rgb(220, 160, 40);
const BAD: Color32 = Color32::from_rgb(220, 80, 70);

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, cfg: Config) -> Self {
        let ctx = cc.egui_ctx.clone();
        let draft = cfg.clone();
        let draft_urls = cfg.romm.url.join("\n");
        let cfg: ConfigRef = Arc::new(RwLock::new(cfg));
        let shared: SharedRef = Arc::new(Mutex::new(Default::default()));
        let repaint_ctx = ctx.clone();
        let tx = worker::spawn(cfg.clone(), shared.clone(), move || repaint_ctx.request_repaint());

        // Tray: events arrive on another thread, so forward them and wake the UI.
        let (tray_tx, tray_rx) = std::sync::mpsc::channel();
        let tray = match platform::build_tray() {
            Ok(t) => {
                let (open_id, sync_id, quit_id) = (t.open_id.clone(), t.sync_id.clone(), t.quit_id.clone());
                let (tx1, ctx1) = (tray_tx.clone(), ctx.clone());
                tray_icon::menu::MenuEvent::set_event_handler(Some(Arc::new(move |e: tray_icon::menu::MenuEvent| {
                    let msg = if e.id == open_id {
                        TrayMsg::Show
                    } else if e.id == sync_id {
                        TrayMsg::Sync
                    } else if e.id == quit_id {
                        TrayMsg::Quit
                    } else {
                        return;
                    };
                    let _ = tx1.send(msg);
                    ctx1.request_repaint();
                })));
                let (tx2, ctx2) = (tray_tx, ctx.clone());
                tray_icon::TrayIconEvent::set_event_handler(Some(move |e: tray_icon::TrayIconEvent| {
                    if let tray_icon::TrayIconEvent::Click {
                        button: tray_icon::MouseButton::Left,
                        button_state: tray_icon::MouseButtonState::Up,
                        ..
                    } = e
                    {
                        let _ = tx2.send(TrayMsg::Show);
                        ctx2.request_repaint();
                    }
                }));
                Some(t)
            }
            Err(e) => {
                shared.lock().unwrap().push_log(format!("Tray icon unavailable ({e}); closing the window will quit."));
                None
            }
        };

        Self {
            cfg,
            shared,
            tx,
            tab: Tab::Overview,
            tray,
            tray_rx,
            quitting: false,
            search: String::new(),
            platform: String::new(),
            roms_requested: false,
            draft,
            draft_urls,
            token_input: String::new(),
            autostart: platform::autostart_enabled(),
            settings_msg: None,
            last_tooltip: String::new(),
        }
    }

    fn send(&self, cmd: Cmd) {
        let _ = self.tx.send(cmd);
    }

    fn emulators(&self) -> Vec<Emulator> {
        let cfg = self.cfg.read().unwrap();
        cfg.emulators.iter().filter(|(_, e)| e.enabled).map(|(n, e)| Emulator::new(n, e)).collect()
    }

    // ------------------------------------------------------------ overview
    fn overview(&mut self, ui: &mut egui::Ui) {
        let (emus, conflicts, connection) = {
            let sh = self.shared.lock().unwrap();
            (sh.emus.clone(), sh.conflicts.clone(), sh.connection.clone())
        };
        match &connection {
            Some(Ok(base)) => ui.colored_label(OK, format!("Connected to RomM at {base}")),
            Some(Err(e)) => ui.colored_label(BAD, format!("RomM: {e}")),
            None => ui.weak("Connecting to RomM…"),
        };
        ui.add_space(8.0);

        if emus.is_empty() {
            ui.label("No emulators set up yet. Add them in Settings.");
        }
        for (name, st) in &emus {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.heading(&st.label);
                    if st.running {
                        ui.colored_label(WARN, "● running - will sync when closed");
                    }
                });
                match (&st.error, &st.last_sync) {
                    (Some(e), _) => {
                        ui.colored_label(BAD, e);
                    }
                    (None, Some(t)) => {
                        ui.label(format!("Last sync {t}: {}", st.summary));
                    }
                    (None, None) => {
                        ui.weak("Not synced yet");
                    }
                }
                ui.horizontal(|ui| {
                    if ui.add_enabled(!st.running, egui::Button::new("Sync now")).clicked() {
                        self.send(Cmd::Sync(name.clone()));
                    }
                    if ui.add_enabled(!st.running, egui::Button::new("▶ Launch")).clicked() {
                        self.send(Cmd::Launch { emu: name.clone(), rom: None });
                    }
                });
            });
            ui.add_space(6.0);
        }

        if !conflicts.is_empty() {
            ui.add_space(8.0);
            ui.heading(RichText::new("Needs your decision").color(WARN));
            ui.label("These saves changed both on this PC and on RomM since the last sync. Pick which one to keep; the other is backed up first.");
            for c in conflicts {
                let label = emus.get(&c.emulator).map(|s| s.label.clone()).unwrap_or(c.emulator.clone());
                ui.horizontal(|ui| {
                    ui.label(format!("{} ({label})", c.game));
                    if ui.button("Keep this PC's save").clicked() {
                        self.send(Cmd::Resolve { emu: c.emulator.clone(), rom_id: c.rom_id, prefer: Prefer::Local });
                    }
                    if ui.button("Keep RomM's save").clicked() {
                        self.send(Cmd::Resolve { emu: c.emulator.clone(), rom_id: c.rom_id, prefer: Prefer::Remote });
                    }
                });
            }
        }
    }

    // ------------------------------------------------------------ games
    fn games(&mut self, ui: &mut egui::Ui) {
        if !self.roms_requested {
            self.roms_requested = true;
            self.send(Cmd::LoadRoms);
        }
        let (roms, status, downloads) = {
            let sh = self.shared.lock().unwrap();
            (sh.roms.clone(), sh.roms_status.clone(), sh.downloads.clone())
        };
        let emus = self.emulators();
        let mut platforms: Vec<String> = roms.iter().map(|r| r.platform.clone()).collect();
        platforms.sort();
        platforms.dedup();

        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut self.search).hint_text("Search games").desired_width(220.0));
            egui::ComboBox::from_id_salt("platform")
                .selected_text(if self.platform.is_empty() { "All platforms".to_string() } else { self.platform.clone() })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.platform, String::new(), "All platforms");
                    for p in &platforms {
                        ui.selectable_value(&mut self.platform, p.clone(), p);
                    }
                });
            if ui.button("⟳ Refresh").clicked() {
                self.send(Cmd::LoadRoms);
            }
            ui.weak(&status);
        });
        ui.add_space(6.0);

        let q = self.search.to_lowercase();
        let shown: Vec<_> = roms
            .iter()
            .filter(|r| self.platform.is_empty() || r.platform == self.platform)
            .filter(|r| q.is_empty() || r.name.to_lowercase().contains(&q) || r.fs_name.to_lowercase().contains(&q))
            .collect();
        let row_h = ui.text_style_height(&egui::TextStyle::Button) + 10.0;
        egui::ScrollArea::vertical().auto_shrink(false).show_rows(ui, row_h, shown.len(), |ui, range| {
            for rom in &shown[range] {
                ui.horizontal(|ui| {
                    ui.set_height(row_h);
                    ui.label(RichText::new(&rom.platform).monospace().weak());
                    ui.label(&rom.name);
                    ui.weak(human_size(rom.size));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        for e in emus.iter().rev() {
                            if !e.can_play(&rom.platform) {
                                continue;
                            }
                            let local = e.rom_dest(&rom.platform).map(|d| d.join(&rom.fs_name));
                            if let Some(p) = downloads.get(&rom.id) {
                                ui.label(format!("downloading {p}"));
                            } else if let Some(path) = local.filter(|p| p.is_file()) {
                                if ui.button(format!("▶ {}", e.label())).clicked() {
                                    let rom_arg = (e.cfg.kind == Kind::Skyemu).then_some(path);
                                    self.send(Cmd::Launch { emu: e.name.clone(), rom: rom_arg });
                                }
                            } else if ui.button(format!("⬇ {}", e.label())).clicked() {
                                self.send(Cmd::Download { emu: e.name.clone(), rom_id: rom.id });
                            }
                        }
                    });
                });
            }
        });
    }

    // ------------------------------------------------------------ settings
    fn settings(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.heading("RomM");
            ui.label("Server address(es), one per line. The first one that answers is used, e.g. LAN first, then the public address.");
            ui.add(egui::TextEdit::multiline(&mut self.draft_urls).desired_rows(2).desired_width(420.0));
            ui.horizontal(|ui| {
                ui.label("API token");
                ui.add(
                    egui::TextEdit::singleline(&mut self.token_input)
                        .password(true)
                        .hint_text(if config::token_in_keyring() { "saved - paste to replace" } else { "rmm_…" })
                        .desired_width(300.0),
                );
                if ui.button("Save token").clicked() {
                    self.settings_msg = Some(match config::set_token(&self.token_input) {
                        Ok(()) => {
                            self.token_input.clear();
                            self.send(Cmd::ConfigChanged);
                            (true, "Token saved to the system credential store.".into())
                        }
                        Err(e) => (false, format!("Couldn't save token: {e}")),
                    });
                }
                if ui.button("Test connection").clicked() {
                    self.send(Cmd::TestConnection);
                    self.tab = Tab::Log;
                }
            });

            ui.add_space(10.0);
            ui.heading("Behaviour");
            ui.checkbox(&mut self.draft.app.auto_sync, "Sync automatically (at start-up, when an emulator closes, and on a timer)");
            ui.horizontal(|ui| {
                ui.label("Timer: every");
                ui.add(egui::DragValue::new(&mut self.draft.app.sync_interval_min).range(1..=240));
                ui.label("minutes");
            });
            ui.checkbox(&mut self.draft.app.start_minimized, "Start hidden in the tray");
            ui.checkbox(&mut self.autostart, if cfg!(windows) { "Start with Windows" } else { "Start on login" });

            ui.add_space(10.0);
            ui.heading("Emulators");
            let mut remove = None;
            for (name, e) in self.draft.emulators.iter_mut() {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.strong(format!("{} ({name})", e.kind.label()));
                        ui.checkbox(&mut e.enabled, "enabled");
                        if ui.small_button("remove").clicked() {
                            remove = Some(name.clone());
                        }
                    });
                    path_row(ui, "Program", &mut e.exe, false);
                    if e.kind == Kind::Firelight {
                        path_row(ui, "Firelight data folder", &mut e.data_dir, true);
                    }
                    path_row(ui, "Save folder", &mut e.save_dir, true);
                    let mut rom = e.rom_dir.join(";");
                    path_row(ui, "ROM folder(s)", &mut rom, true);
                    e.rom_dir = rom.split(';').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
                    if e.kind == Kind::Skyemu {
                        ui.weak("Set SkyEmu's \"Save File/State Path\" to the same save folder and tick \"Create new files in paths\".");
                    }
                });
                ui.add_space(4.0);
            }
            if let Some(n) = remove {
                self.draft.emulators.remove(&n);
            }
            ui.horizontal(|ui| {
                for kind in [Kind::Firelight, Kind::Skyemu] {
                    if !self.draft.emulators.values().any(|e| e.kind == kind)
                        && ui.button(format!("+ Add {}", kind.label())).clicked()
                    {
                        self.draft.emulators.insert(kind.tag().into(), default_emu(kind));
                    }
                }
            });

            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if ui.button(RichText::new("Save settings").strong()).clicked() {
                    self.save_settings();
                }
                if ui.button("Discard changes").clicked() {
                    self.draft = self.cfg.read().unwrap().clone();
                    self.draft_urls = self.draft.romm.url.join("\n");
                    self.autostart = platform::autostart_enabled();
                }
            });
            if let Some((ok, msg)) = &self.settings_msg {
                ui.colored_label(if *ok { OK } else { BAD }, msg);
            }
            ui.add_space(8.0);
            ui.weak(format!("Config file: {}", config::config_path().display()));
        });
    }

    fn save_settings(&mut self) {
        self.draft.romm.url =
            self.draft_urls.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        let result = self.draft.save().and_then(|_| {
            if self.autostart != platform::autostart_enabled() {
                platform::set_autostart(self.autostart)?;
            }
            Ok(())
        });
        self.settings_msg = Some(match result {
            Ok(()) => {
                *self.cfg.write().unwrap() = self.draft.clone();
                self.send(Cmd::ConfigChanged);
                (true, "Saved.".into())
            }
            Err(e) => (false, format!("Couldn't save: {e}")),
        });
    }

    fn log_tab(&mut self, ui: &mut egui::Ui) {
        let lines: Vec<String> = self.shared.lock().unwrap().log.iter().cloned().collect();
        egui::ScrollArea::vertical().auto_shrink(false).stick_to_bottom(true).show(ui, |ui| {
            for l in lines {
                let color = if l.contains('!') || l.contains("failed") || l.contains("Couldn't") { Some(WARN) } else { None };
                let text = RichText::new(l).monospace();
                ui.label(if let Some(c) = color { text.color(c) } else { text });
            }
        });
    }
}

fn default_emu(kind: Kind) -> EmuCfg {
    let home = config::home();
    let docs = |p: &str| home.join("Documents").join(p).to_string_lossy().replace('\\', "/");
    match kind {
        Kind::Firelight => EmuCfg { kind, enabled: true, save_dir: docs("Firelight/saves"), ..Default::default() },
        Kind::Skyemu => EmuCfg {
            kind,
            enabled: true,
            save_dir: docs("SkyEmu/saves"),
            rom_dir: vec![docs("SkyEmu/roms")],
            ..Default::default()
        },
    }
}

fn path_row(ui: &mut egui::Ui, label: &str, value: &mut String, folder: bool) {
    ui.horizontal(|ui| {
        ui.add_sized([140.0, 20.0], egui::Label::new(label));
        ui.add(egui::TextEdit::singleline(value).desired_width((ui.available_width() - 80.0).max(120.0)));
        browse(ui, value, folder);
    });
}

fn browse(ui: &mut egui::Ui, value: &mut String, folder: bool) {
    if ui.small_button("Browse…").clicked() {
        let start = expand(value.split(';').next().unwrap_or(""));
        let mut dlg = rfd::FileDialog::new();
        if start.is_dir() {
            dlg = dlg.set_directory(&start);
        } else if let Some(parent) = start.parent().filter(|p| p.is_dir()) {
            dlg = dlg.set_directory(parent);
        }
        let picked = if folder { dlg.pick_folder() } else { dlg.pick_file() };
        if let Some(p) = picked {
            *value = p.to_string_lossy().replace('\\', "/");
        }
    }
}

fn human_size(b: u64) -> String {
    match b {
        0 => String::new(),
        b if b >= 1 << 30 => format!("{:.1} GB", b as f64 / (1u64 << 30) as f64),
        b if b >= 1 << 20 => format!("{:.1} MB", b as f64 / (1u64 << 20) as f64),
        b => format!("{} KB", b.div_ceil(1024)),
    }
}

impl eframe::App for App {
    /// Runs even while the window is hidden in the tray (on request_repaint).
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        while let Ok(msg) = self.tray_rx.try_recv() {
            match msg {
                TrayMsg::Show => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                TrayMsg::Sync => self.send(Cmd::SyncAll),
                TrayMsg::Quit => {
                    self.quitting = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
        // Closing the window hides it to the tray instead of quitting.
        if ctx.input(|i| i.viewport().close_requested()) && !self.quitting && self.tray.is_some() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }
        // Tray tooltip mirrors the state.
        if let Some(tray) = &self.tray {
            let sh = self.shared.lock().unwrap();
            let tip = match (&sh.busy, sh.conflicts.len()) {
                (Some(b), _) => format!("savesync - {b}…"),
                (None, 0) => "savesync - up to date".to_string(),
                (None, n) => format!("savesync - {n} save conflict(s) need a decision"),
            };
            if tip != self.last_tooltip {
                tray.set_tooltip(&tip);
                self.last_tooltip = tip;
            }
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let busy = self.shared.lock().unwrap().busy.clone();
        let n_conflicts = self.shared.lock().unwrap().conflicts.len();
        egui::Panel::top("top").show(ui, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.heading("savesync");
                ui.separator();
                let overview = if n_conflicts > 0 { format!("Overview ({n_conflicts})") } else { "Overview".into() };
                ui.selectable_value(&mut self.tab, Tab::Overview, overview);
                ui.selectable_value(&mut self.tab, Tab::Games, "Games");
                ui.selectable_value(&mut self.tab, Tab::Settings, "Settings");
                ui.selectable_value(&mut self.tab, Tab::Log, "Log");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add_enabled(busy.is_none(), egui::Button::new("Sync all")).clicked() {
                        self.send(Cmd::SyncAll);
                    }
                    if let Some(b) = &busy {
                        ui.label(b);
                        ui.spinner();
                    }
                });
            });
            ui.add_space(4.0);
        });
        egui::CentralPanel::default_margins().show(ui, |ui| match self.tab {
            Tab::Overview => self.overview(ui),
            Tab::Games => self.games(ui),
            Tab::Settings => self.settings(ui),
            Tab::Log => self.log_tab(ui),
        });
    }
}
