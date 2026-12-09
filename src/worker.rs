//! Background worker: runs syncs/downloads off the UI thread and watches the
//! emulator processes so saves are pushed as soon as a game is closed.
use crate::config::{app_dir, Config};
use crate::emu::{Emulator, ProcessWatcher};
use crate::romm::{Rom, Romm};
use crate::sync::{self, Conflict, Mode, Prefer};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::Write;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

pub enum Cmd {
    SyncAll,
    Sync(String),
    Resolve { emu: String, rom_id: u64, prefer: Prefer },
    LoadRoms,
    Download { emu: String, rom_id: u64 },
    Launch { emu: String, rom: Option<PathBuf> },
    TestConnection,
    ConfigChanged,
}

#[derive(Clone, Default)]
pub struct EmuStatus {
    pub label: String,
    pub running: bool,
    pub last_sync: Option<String>,
    pub summary: String,
    pub error: Option<String>,
}

#[derive(Default)]
pub struct Shared {
    pub log: VecDeque<String>,
    pub emus: BTreeMap<String, EmuStatus>,
    pub conflicts: Vec<Conflict>,
    pub busy: Option<String>,
    pub roms: Vec<Rom>,
    pub roms_status: String,
    pub downloads: HashMap<u64, String>,
    pub connection: Option<Result<String, String>>,
}

impl Shared {
    pub fn push_log(&mut self, msg: impl Into<String>) {
        let line = format!("{}  {}", chrono::Local::now().format("%m-%d %H:%M:%S"), msg.into());
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(app_dir().join("savesync.log")) {
            let _ = writeln!(f, "{line}");
        }
        self.log.push_back(line);
        while self.log.len() > 500 {
            self.log.pop_front();
        }
    }
}

pub type SharedRef = Arc<Mutex<Shared>>;
pub type ConfigRef = Arc<RwLock<Config>>;

pub fn spawn(cfg: ConfigRef, shared: SharedRef, repaint: impl Fn() + Send + 'static) -> Sender<Cmd> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("savesync-worker".into())
        .spawn(move || Worker::new(cfg, shared, Box::new(repaint)).run(rx))
        .expect("spawn worker");
    tx
}

struct Worker {
    cfg: ConfigRef,
    shared: SharedRef,
    repaint: Box<dyn Fn() + Send>,
    romm: Option<(Romm, Instant)>,
    procs: ProcessWatcher,
    was_running: HashMap<String, bool>,
    pending: HashMap<String, Instant>,
    last_auto: Instant,
}

impl Worker {
    fn new(cfg: ConfigRef, shared: SharedRef, repaint: Box<dyn Fn() + Send>) -> Self {
        Self {
            cfg,
            shared,
            repaint,
            romm: None,
            procs: ProcessWatcher::new(),
            was_running: HashMap::new(),
            pending: HashMap::new(),
            last_auto: Instant::now(),
        }
    }

    fn log(&self, msg: impl Into<String>) {
        self.shared.lock().unwrap().push_log(msg);
        (self.repaint)();
    }

    fn set_busy(&self, what: Option<&str>) {
        self.shared.lock().unwrap().busy = what.map(str::to_string);
        (self.repaint)();
    }

    fn emulators(&self) -> Vec<Emulator> {
        let cfg = self.cfg.read().unwrap();
        cfg.emulators.iter().filter(|(_, e)| e.enabled).map(|(n, e)| Emulator::new(n, e)).collect()
    }

    /// Reuse the RomM connection (and its ROM list) for 10 minutes.
    fn romm(&mut self) -> anyhow::Result<&mut Romm> {
        let stale = self.romm.as_ref().is_none_or(|(_, t)| t.elapsed() > Duration::from_secs(600));
        if stale {
            let cfg = self.cfg.read().unwrap().clone();
            match Romm::connect(&cfg) {
                Ok(r) => {
                    self.shared.lock().unwrap().connection = Some(Ok(r.base.clone()));
                    self.romm = Some((r, Instant::now()));
                }
                Err(e) => {
                    self.shared.lock().unwrap().connection = Some(Err(e.to_string()));
                    return Err(e);
                }
            }
        }
        Ok(&mut self.romm.as_mut().unwrap().0)
    }

    fn run(mut self, rx: Receiver<Cmd>) {
        self.tick(true);
        if self.cfg.read().unwrap().app.auto_sync {
            self.sync_all(true);
        }
        loop {
            match rx.recv_timeout(Duration::from_secs(2)) {
                Ok(cmd) => self.handle(cmd),
                Err(RecvTimeoutError::Timeout) => self.tick(false),
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn handle(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::SyncAll => self.sync_all(false),
            Cmd::Sync(name) => self.sync_one(&name, Mode::Sync, None, None),
            Cmd::Resolve { emu, rom_id, prefer } => self.sync_one(&emu, Mode::Sync, Some(prefer), Some(rom_id)),
            Cmd::LoadRoms => self.load_roms(),
            Cmd::Download { emu, rom_id } => self.download(&emu, rom_id),
            Cmd::Launch { emu, rom } => self.launch(&emu, rom),
            Cmd::TestConnection => {
                self.romm = None;
                self.set_busy(Some("Connecting to RomM"));
                match self.romm().and_then(|r| r.roms().map(|l| l.len())) {
                    Ok(n) => self.log(format!("Connected to RomM - {n} games in the library")),
                    Err(e) => self.log(format!("RomM connection failed: {e}")),
                }
                self.set_busy(None);
            }
            Cmd::ConfigChanged => {
                self.romm = None;
                self.shared.lock().unwrap().emus.clear();
                self.tick(true);
            }
        }
    }

    /// Process watch: when an emulator closes, sync it a few seconds later.
    fn tick(&mut self, first: bool) {
        self.procs.refresh();
        let emus = self.emulators();
        let auto = self.cfg.read().unwrap().app.auto_sync;
        {
            let mut sh = self.shared.lock().unwrap();
            sh.emus.retain(|k, _| emus.iter().any(|e| &e.name == k));
            for e in &emus {
                let running = self.procs.running(&e.cfg.process_name());
                let st = sh.emus.entry(e.name.clone()).or_default();
                st.label = e.label();
                st.running = running;
                let was = self.was_running.insert(e.name.clone(), running).unwrap_or(running);
                if !first && was && !running && auto {
                    self.pending.insert(e.name.clone(), Instant::now() + Duration::from_secs(3));
                }
            }
        }
        (self.repaint)();
        let due: Vec<String> =
            self.pending.iter().filter(|(_, t)| Instant::now() >= **t).map(|(n, _)| n.clone()).collect();
        for name in due {
            self.pending.remove(&name);
            let label = self.shared.lock().unwrap().emus.get(&name).map(|s| s.label.clone()).unwrap_or(name.clone());
            self.log(format!("{label} closed - syncing saves"));
            self.sync_one(&name, Mode::Sync, None, None);
        }
        let interval = self.cfg.read().unwrap().app.sync_interval_min.max(1);
        if auto && self.last_auto.elapsed() > Duration::from_secs(interval * 60) {
            self.sync_all(true);
        }
    }

    fn sync_all(&mut self, automatic: bool) {
        self.last_auto = Instant::now();
        for e in self.emulators() {
            if automatic && self.procs.running(&e.cfg.process_name()) {
                continue; // it'll sync when it closes
            }
            self.sync_one(&e.name, Mode::Sync, None, None);
        }
    }

    fn sync_one(&mut self, name: &str, mode: Mode, prefer: Option<Prefer>, only: Option<u64>) {
        let Some(emu) = self.emulators().into_iter().find(|e| e.name == name) else { return };
        self.set_busy(Some(&format!("Syncing {}", emu.label())));
        let result = match self.romm().map(|_| ()) {
            Err(e) => Err(e),
            Ok(()) => {
                let shared = self.shared.clone();
                let repaint = &self.repaint;
                let romm = &mut self.romm.as_mut().unwrap().0;
                let mut logf = |m: String| {
                    shared.lock().unwrap().push_log(m);
                    repaint();
                };
                sync::run(&emu, romm, mode, prefer, only, &mut logf)
            }
        };
        {
            let mut sh = self.shared.lock().unwrap();
            let now = chrono::Local::now().format("%b %d, %H:%M").to_string();
            match result {
                Ok(rep) => {
                    if only.is_none() {
                        sh.conflicts.retain(|c| c.emulator != emu.name);
                    } else {
                        sh.conflicts.retain(|c| !(c.emulator == emu.name && Some(c.rom_id) == only));
                    }
                    sh.conflicts.extend(rep.conflicts.clone());
                    let st = sh.emus.entry(emu.name.clone()).or_default();
                    st.label = emu.label();
                    st.last_sync = Some(now);
                    st.summary = rep.summary();
                    st.error = None;
                    let summary = rep.summary();
                    let mut extra = String::new();
                    if !rep.unmatched.is_empty() {
                        extra = format!(" ({} save(s) for games not in RomM)", rep.unmatched.len());
                    }
                    sh.push_log(format!("{}: {summary}{extra}", emu.label()));
                }
                Err(e) => {
                    let st = sh.emus.entry(emu.name.clone()).or_default();
                    st.label = emu.label();
                    st.error = Some(e.to_string());
                    sh.push_log(format!("{}: {e}", emu.label()));
                }
            }
        }
        self.set_busy(None);
    }

    fn load_roms(&mut self) {
        self.set_busy(Some("Loading RomM library"));
        self.romm = None;
        let res = self.romm().and_then(|r| r.roms().map(|l| l.to_vec()));
        {
            let mut sh = self.shared.lock().unwrap();
            match res {
                Ok(list) => {
                    sh.roms_status = format!("{} games", list.len());
                    sh.roms = list;
                }
                Err(e) => sh.roms_status = format!("Couldn't load: {e}"),
            }
        }
        self.set_busy(None);
    }

    fn download(&mut self, name: &str, rom_id: u64) {
        let Some(emu) = self.emulators().into_iter().find(|e| e.name == name) else { return };
        let rom = self.shared.lock().unwrap().roms.iter().find(|r| r.id == rom_id).cloned();
        let Some(rom) = rom else { return };
        let Some(dest) = emu.rom_dest(&rom.platform) else {
            self.log(format!("{}: no ROM folder set - add one in Settings", emu.label()));
            return;
        };
        self.set_busy(Some(&format!("Downloading {}", rom.name)));
        let result = match self.romm().map(|_| ()) {
            Err(e) => Err(e),
            Ok(()) => {
                let shared = self.shared.clone();
                let repaint = &self.repaint;
                let romm = &self.romm.as_ref().unwrap().0;
                let total = rom.size.max(1);
                let mut last = 0;
                romm.download_rom(&rom, &dest, |done| {
                    let pct = (done * 100 / total).min(100);
                    if pct != last {
                        last = pct;
                        shared.lock().unwrap().downloads.insert(rom.id, format!("{pct}%"));
                        repaint();
                    }
                })
            }
        };
        self.shared.lock().unwrap().downloads.remove(&rom.id);
        match result {
            Ok(p) => {
                self.log(format!("Downloaded {} to {}", rom.name, p.display()));
                // Pull any existing save for it straight away.
                self.sync_one(name, Mode::Pull, None, Some(rom.id));
            }
            Err(e) => self.log(format!("Download of {} failed: {e}", rom.name)),
        }
        self.set_busy(None);
    }

    fn launch(&mut self, name: &str, rom: Option<PathBuf>) {
        let Some(emu) = self.emulators().into_iter().find(|e| e.name == name) else { return };
        if emu.cfg.exe.trim().is_empty() {
            self.log(format!("{}: set the program path in Settings first", emu.label()));
            return;
        }
        if !self.procs.running(&emu.cfg.process_name()) {
            self.sync_one(name, Mode::Pull, None, None);
        }
        let exe = crate::config::expand(&emu.cfg.exe);
        let mut cmd = std::process::Command::new(&exe);
        if let Some(r) = &rom {
            cmd.arg(r);
        }
        if let Some(dir) = exe.parent() {
            cmd.current_dir(dir);
        }
        match cmd.spawn() {
            Ok(_) => {
                self.log(format!("Started {} - saves upload when you close it", emu.label()));
                self.was_running.insert(name.to_string(), true);
                if let Some(st) = self.shared.lock().unwrap().emus.get_mut(name) {
                    st.running = true;
                }
            }
            Err(e) => self.log(format!("Couldn't start {}: {e}", exe.display())),
        }
    }
}
