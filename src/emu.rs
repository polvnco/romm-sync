//! Emulator adapters: where each game's save lives and how to write it back.
use crate::config::{app_dir, expand, EmuCfg, Kind};
use anyhow::{bail, Context, Result};
use md5::{Digest, Md5};
use rusqlite::{Connection, OpenFlags};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

pub fn md5_hex(data: &[u8]) -> String {
    Md5::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

#[derive(Clone, Debug)]
pub struct LocalGame {
    /// Stable local id (Firelight content hash / SkyEmu ROM path).
    pub key: String,
    pub name: String,
    pub rom_md5: Option<String>,
    pub rom_filename: String,
    pub save_path: PathBuf,
    /// Firelight save slot.
    pub slot: i64,
}

impl LocalGame {
    pub fn read(&self) -> Option<Vec<u8>> {
        std::fs::read(&self.save_path).ok()
    }
}

pub struct Emulator {
    pub name: String,
    pub cfg: EmuCfg,
}

/// ROM file types SkyEmu can open.
const SKYEMU_EXTS: &[&str] = &["gb", "gbc", "gba", "nds", "zip"];
pub const SKYEMU_PLATFORMS: &[&str] = &["gb", "gbc", "gba", "nds"];

impl Emulator {
    pub fn new(name: &str, cfg: &EmuCfg) -> Self {
        Self { name: name.to_string(), cfg: cfg.clone() }
    }

    pub fn tag(&self) -> String {
        self.cfg.tag()
    }

    pub fn label(&self) -> String {
        if self.name.eq_ignore_ascii_case(self.cfg.kind.tag()) {
            self.cfg.kind.label().to_string()
        } else {
            self.name.clone()
        }
    }

    pub fn rom_dirs(&self) -> Vec<PathBuf> {
        self.cfg.rom_dir.iter().filter(|d| !d.trim().is_empty()).map(|d| expand(d)).collect()
    }

    /// Where a downloaded ROM goes: <first rom_dir>/<platform>/
    pub fn rom_dest(&self, platform: &str) -> Option<PathBuf> {
        self.rom_dirs().into_iter().next().map(|d| d.join(platform))
    }

    pub fn can_play(&self, platform: &str) -> bool {
        match self.cfg.kind {
            Kind::Skyemu => SKYEMU_PLATFORMS.contains(&platform),
            Kind::Firelight => true,
        }
    }

    pub fn save_filename(&self, g: &LocalGame) -> String {
        let stem = Path::new(&g.rom_filename).file_stem().unwrap_or_default().to_string_lossy().to_string();
        match self.cfg.kind {
            Kind::Firelight => format!("{stem}.srm"),
            Kind::Skyemu => format!("{stem}.sav"),
        }
    }

    pub fn games(&self) -> Result<Vec<LocalGame>> {
        match self.cfg.kind {
            Kind::Firelight => self.firelight_games(),
            Kind::Skyemu => self.skyemu_games(),
        }
    }

    pub fn write(&self, g: &LocalGame, data: &[u8]) -> Result<()> {
        if let Some(parent) = g.save_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = g.save_path.with_extension("savesync-tmp");
        std::fs::write(&tmp, data)?;
        std::fs::rename(&tmp, &g.save_path)?;
        if self.cfg.kind == Kind::Firelight {
            // Keep Firelight's own checksum in step so it doesn't skip the next write.
            let db = self.firelight_data_dir().join("userdata.db");
            if db.is_file() {
                let conn = Connection::open(&db)?;
                conn.busy_timeout(std::time::Duration::from_secs(5))?;
                conn.execute(
                    "UPDATE savefile_metadata SET savefile_md5=?1 WHERE content_id=?2 AND slot_number=?3",
                    (md5_hex(data), &g.key, g.slot),
                )?;
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------ Firelight
    pub fn firelight_data_dir(&self) -> PathBuf {
        if !self.cfg.data_dir.trim().is_empty() {
            return expand(&self.cfg.data_dir);
        }
        #[cfg(windows)]
        {
            std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_default().join("Firelight")
        }
        #[cfg(not(windows))]
        {
            crate::config::home().join(".local/share/Firelight")
        }
    }

    fn firelight_db(&self, name: &str) -> Result<Connection> {
        let p = self.firelight_data_dir().join(name);
        if !p.is_file() {
            bail!("{} not found - check Firelight's data folder in Settings", p.display());
        }
        Ok(Connection::open_with_flags(&p, OpenFlags::SQLITE_OPEN_READ_ONLY)?)
    }

    pub fn firelight_save_dir(&self) -> Result<PathBuf> {
        if !self.cfg.save_dir.trim().is_empty() {
            return Ok(expand(&self.cfg.save_dir));
        }
        let ini = self.firelight_data_dir().join("firelight-emulator.com/Firelight.ini");
        if let Ok(text) = std::fs::read_to_string(&ini) {
            let mut in_saves = false;
            for line in text.lines() {
                let line = line.trim();
                if line.starts_with('[') {
                    in_saves = line.eq_ignore_ascii_case("[Saves]");
                } else if in_saves {
                    if let Some(v) = line.strip_prefix("SaveDirectory=") {
                        let v = v.trim().trim_matches('"');
                        if !v.is_empty() {
                            return Ok(PathBuf::from(v));
                        }
                    }
                }
            }
        }
        let home = crate::config::home();
        for c in [home.join("Documents/Firelight/saves"), self.firelight_data_dir().join("saves")] {
            if c.is_dir() {
                return Ok(c);
            }
        }
        bail!("Couldn't find Firelight's save folder - set it in Settings")
    }

    fn firelight_games(&self) -> Result<Vec<LocalGame>> {
        let save_dir = self.firelight_save_dir()?;
        let db = self.firelight_db("library.db")?;
        let mut stmt = db.prepare(
            "SELECT e.content_hash, e.display_name, e.active_save_slot,
                    r.file_md5, r.file_path, r.in_archive, r.archive_file_path
             FROM entriesv1 e JOIN rom_files r ON r.content_hash = e.content_hash
             ORDER BY r.id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<i64>>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<i64>>(5)?,
                r.get::<_, Option<String>>(6)?,
            ))
        })?;
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for row in rows {
            let (hash, name, slot, md5, path, in_arc, arc) = row?;
            if !seen.insert(hash.clone()) {
                continue;
            }
            let src = match (in_arc.unwrap_or(0), arc) {
                (1, Some(a)) if !a.is_empty() => a,
                _ => path,
            };
            let rom_filename = file_name(&src);
            let slot = slot.filter(|s| *s > 0).unwrap_or(1);
            out.push(LocalGame {
                save_path: save_dir.join(&hash).join(format!("slot{slot}")).join("savefile.srm"),
                key: hash,
                name,
                rom_md5: Some(md5),
                rom_filename,
                slot,
            });
        }
        Ok(out)
    }

    // ------------------------------------------------------------ SkyEmu
    fn skyemu_games(&self) -> Result<Vec<LocalGame>> {
        let save_dir = Some(self.cfg.save_dir.trim()).filter(|s| !s.is_empty()).map(expand);
        let mut cache = HashCache::load(&self.name);
        let mut out = Vec::new();
        let dirs = self.rom_dirs();
        if dirs.is_empty() {
            bail!("No ROM folder set for {} - add one in Settings", self.label());
        }
        for dir in dirs {
            if !dir.is_dir() && std::fs::create_dir_all(&dir).is_err() {
                bail!("ROM folder not found: {}", dir.display());
            }
            let mut files = Vec::new();
            walk(&dir, &mut files, 0);
            files.sort();
            for rom in files {
                let ext = rom.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
                if !SKYEMU_EXTS.contains(&ext.as_str()) {
                    continue;
                }
                let stem = rom.file_stem().unwrap_or_default().to_string_lossy().to_string();
                let save_path = match &save_dir {
                    Some(d) => d.join(format!("{stem}.sav")),
                    None => rom.with_extension("sav"),
                };
                let rom_md5 = if ext == "zip" { None } else { cache.md5(&rom).ok() };
                out.push(LocalGame {
                    key: rom.to_string_lossy().replace('\\', "/"),
                    name: stem,
                    rom_md5,
                    rom_filename: file_name(&rom.to_string_lossy()),
                    save_path,
                    slot: 1,
                });
            }
        }
        cache.save();
        Ok(out)
    }
}

fn file_name(p: &str) -> String {
    p.rsplit(['/', '\\']).next().unwrap_or(p).to_string()
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>, depth: usize) {
    if depth > 6 {
        return;
    }
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out, depth + 1);
            } else {
                out.push(p);
            }
        }
    }
}

/// ROM MD5 cache so large DS ROMs are only hashed once.
struct HashCache {
    path: PathBuf,
    map: HashMap<String, (u64, u64, String)>,
    dirty: bool,
}

impl HashCache {
    fn load(emu: &str) -> Self {
        let path = app_dir().join(format!("romhash-{emu}.json"));
        let map = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        Self { path, map, dirty: false }
    }

    fn md5(&mut self, rom: &Path) -> Result<String> {
        let meta = std::fs::metadata(rom)?;
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let key = rom.to_string_lossy().to_string();
        if let Some((size, mt, h)) = self.map.get(&key) {
            if *size == meta.len() && *mt == mtime {
                return Ok(h.clone());
            }
        }
        let mut hasher = Md5::new();
        let mut f = std::fs::File::open(rom).with_context(|| format!("opening {}", rom.display()))?;
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = std::io::Read::read(&mut f, &mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        let h: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
        self.map.insert(key, (meta.len(), mtime, h.clone()));
        self.dirty = true;
        Ok(h)
    }

    fn save(&self) {
        if self.dirty {
            let _ = std::fs::create_dir_all(self.path.parent().unwrap());
            let _ = std::fs::write(&self.path, serde_json::to_string(&self.map).unwrap_or_default());
        }
    }
}

// ---------------------------------------------------------------- process check

pub struct ProcessWatcher {
    sys: Option<sysinfo::System>,
}

impl ProcessWatcher {
    pub fn new() -> Self {
        Self { sys: sysinfo::System::new().ok() }
    }

    pub fn refresh(&mut self) {
        if let Some(sys) = self.sys.as_mut() {
            sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
        }
    }

    pub fn running(&self, process: &str) -> bool {
        let target = process.to_lowercase();
        let Some(sys) = self.sys.as_ref() else { return false };
        if target.is_empty() {
            return false;
        }
        sys
            .processes()
            .values()
            .any(|p| p.name().to_string_lossy().to_lowercase().contains(&target))
    }
}
