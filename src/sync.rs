//! Sync engine: decides push / pull / conflict per game, same rules as savesync.py.
use crate::config::app_dir;
use crate::emu::{md5_hex, Emulator, LocalGame, ProcessWatcher};
use crate::romm::{RemoteSave, Romm, Rom};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Sync,
    Push,
    Pull,
    Status,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prefer {
    Local,
    Remote,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
struct Entry {
    md5: String,
    remote_id: Option<u64>,
    remote_updated: Option<String>,
    at: String,
}

struct State {
    path: PathBuf,
    data: HashMap<String, Entry>,
}

impl State {
    fn load(emu: &str) -> Self {
        let path = app_dir().join(format!("state-{emu}.json"));
        let data = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        Self { path, data }
    }

    fn get(&self, rom_id: u64) -> Option<&Entry> {
        self.data.get(&rom_id.to_string())
    }

    fn set(&mut self, rom_id: u64, md5: String, remote: &RemoteSave) -> Result<()> {
        self.data.insert(
            rom_id.to_string(),
            Entry {
                md5,
                remote_id: Some(remote.id),
                remote_updated: Some(remote.updated_at.clone()),
                at: chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string(),
            },
        );
        std::fs::create_dir_all(self.path.parent().unwrap())?;
        let tmp = self.path.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(&self.data)?)?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct Conflict {
    pub emulator: String,
    pub rom_id: u64,
    pub game: String,
    pub local_path: PathBuf,
}

#[derive(Clone, Debug, Default)]
pub struct Report {
    pub pushed: Vec<String>,
    pub pulled: Vec<String>,
    pub in_sync: usize,
    pub conflicts: Vec<Conflict>,
    pub unmatched: Vec<String>,
    pub would_push: Vec<String>,
    pub would_pull: Vec<String>,
}

impl Report {
    pub fn summary(&self) -> String {
        if !self.would_push.is_empty() || !self.would_pull.is_empty() {
            return format!("would push {}, would pull {}", self.would_push.len(), self.would_pull.len());
        }
        let mut parts = vec![];
        if !self.pushed.is_empty() {
            parts.push(format!("pushed {}", self.pushed.len()));
        }
        if !self.pulled.is_empty() {
            parts.push(format!("pulled {}", self.pulled.len()));
        }
        if !self.conflicts.is_empty() {
            parts.push(format!("{} conflict(s)", self.conflicts.len()));
        }
        if parts.is_empty() {
            "up to date".into()
        } else {
            parts.join(", ")
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Action {
    Push,
    Pull,
    Compare,
}

fn backup(emu: &Emulator, g: &LocalGame, stamp: &str) -> Option<PathBuf> {
    if !g.save_path.is_file() {
        return None;
    }
    let key: String = g.key.chars().rev().take(12).collect::<String>().chars().rev().collect();
    let key = key.replace(['/', '\\', ':'], "_");
    let ext = g.save_path.extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_default();
    let safe_name: String = g.name.chars().map(|c| if r#"<>:"/\|?*"#.contains(c) { '_' } else { c }).collect();
    let dir = app_dir().join("backups").join(&emu.name).join(stamp);
    let mut dest = dir.join(format!("{safe_name} [{key}].{ext}"));
    let mut n = 2;
    while dest.exists() {
        dest = dir.join(format!("{safe_name} [{key}] ({n}).{ext}"));
        n += 1;
    }
    std::fs::create_dir_all(&dir).ok()?;
    std::fs::copy(&g.save_path, &dest).ok()?;
    Some(dest)
}

/// Run one sync pass for one emulator.
/// `only` limits it to one RomM ROM id (used to resolve a single conflict).
pub fn run(
    emu: &Emulator,
    romm: &mut Romm,
    mode: Mode,
    prefer: Option<Prefer>,
    only: Option<u64>,
    log: &mut dyn FnMut(String),
) -> Result<Report> {
    let mut rep = Report::default();
    let label = emu.label();
    if mode != Mode::Status {
        let mut pw = ProcessWatcher::new();
        pw.refresh();
        if pw.running(&emu.cfg.process_name()) {
            anyhow::bail!("{label} is running - close it first so saves aren't half-written");
        }
    }
    let mut state = State::load(&emu.name);
    let remote = romm.saves(&emu.tag())?;
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();

    // Build the plan.
    let mut seen: HashSet<u64> = HashSet::new();
    let mut plan: Vec<(Action, LocalGame, Rom, Option<RemoteSave>, Option<Vec<u8>>, &'static str)> = vec![];
    for g in emu.games()? {
        let local = g.read();
        let Some(rom) = romm.match_rom(g.rom_md5.as_deref(), &g.rom_filename)? else {
            if local.is_some() {
                rep.unmatched.push(g.name.clone());
            }
            continue;
        };
        if only.is_some_and(|id| id != rom.id) || !seen.insert(rom.id) {
            continue;
        }
        let rs = remote.get(&rom.id).cloned();
        if local.is_none() && rs.is_none() {
            continue;
        }
        let lmd5 = local.as_deref().map(md5_hex);
        let action = match state.get(rom.id) {
            None => match (&local, &rs) {
                (Some(_), None) => Some((Action::Push, "new local save")),
                (None, Some(_)) => Some((Action::Pull, "save only on RomM")),
                _ => Some((Action::Compare, "exists on both sides, never synced")),
            },
            Some(st) => {
                let local_changed = lmd5.as_ref().is_some_and(|m| *m != st.md5);
                let remote_changed = rs.as_ref().is_some_and(|r| {
                    (Some(r.id), Some(r.updated_at.clone())) != (st.remote_id, st.remote_updated.clone())
                });
                if local_changed && remote_changed {
                    Some((Action::Compare, "changed on both sides"))
                } else if local_changed || (rs.is_none() && local.is_some()) {
                    Some((Action::Push, "local save changed"))
                } else if remote_changed {
                    Some((Action::Pull, "RomM save is newer"))
                } else {
                    None
                }
            }
        };
        if let Some((a, why)) = action {
            plan.push((a, g, rom, rs, local, why));
        }
    }

    // Execute it.
    for (mut action, g, rom, rs, local, why) in plan {
        let mut why = why.to_string();
        if action == Action::Compare {
            let (rs_ref, local_ref) = (rs.as_ref().unwrap(), local.as_ref().unwrap());
            let remote_bytes = romm.save_bytes(rs_ref)?;
            if md5_hex(&remote_bytes) == md5_hex(local_ref) {
                rep.in_sync += 1;
                if mode != Mode::Status {
                    state.set(rom.id, md5_hex(local_ref), rs_ref)?;
                }
                continue;
            }
            match prefer {
                Some(Prefer::Local) => {
                    action = Action::Push;
                    why = format!("{why}; kept this PC's save");
                }
                Some(Prefer::Remote) => {
                    action = Action::Pull;
                    why = format!("{why}; kept RomM's save");
                }
                None => {
                    log(format!("! {label}: {} - CONFLICT ({why})", g.name));
                    rep.conflicts.push(Conflict {
                        emulator: emu.name.clone(),
                        rom_id: rom.id,
                        game: g.name.clone(),
                        local_path: g.save_path.clone(),
                    });
                    continue;
                }
            }
        }
        if (mode == Mode::Push && action == Action::Pull) || (mode == Mode::Pull && action == Action::Push) {
            continue;
        }
        if mode == Mode::Status {
            match action {
                Action::Push => rep.would_push.push(g.name.clone()),
                _ => rep.would_pull.push(g.name.clone()),
            }
            continue;
        }
        match action {
            Action::Push => {
                let data = local.unwrap();
                let m = md5_hex(&data);
                let saved = romm.upload_save(rom.id, &emu.tag(), &emu.save_filename(&g), data)?;
                state.set(rom.id, m, &saved)?;
                log(format!("-> {label}: {} uploaded ({why})", g.name));
                rep.pushed.push(g.name.clone());
            }
            _ => {
                let rs = rs.unwrap();
                let data = romm.save_bytes(&rs)?;
                let b = backup(emu, &g, &stamp);
                emu.write(&g, &data)?;
                state.set(rom.id, md5_hex(&data), &rs)?;
                log(format!("<- {label}: {} downloaded ({why})", g.name));
                if let Some(b) = b {
                    log(format!("   previous save backed up to {}", b.display()));
                }
                rep.pulled.push(g.name.clone());
            }
        }
    }
    Ok(rep)
}
