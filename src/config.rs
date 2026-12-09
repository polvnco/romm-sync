//! Config file (same location/format as the Python savesync) and token storage.
use anyhow::{Context, Result};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const APP: &str = "savesync";
const KEYRING_SERVICE: &str = "savesync";
const KEYRING_USER: &str = "romm-token";

/// %APPDATA%\savesync on Windows, ~/.config/savesync on Linux.
pub fn app_dir() -> PathBuf {
    #[cfg(windows)]
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join("AppData/Roaming"));
    #[cfg(not(windows))]
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".config"));
    base.join(APP)
}

pub fn home() -> PathBuf {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Expand a leading `~` and normalise slashes.
pub fn expand(p: &str) -> PathBuf {
    let p = p.trim();
    if let Some(rest) = p.strip_prefix("~/").or_else(|| p.strip_prefix("~\\")) {
        home().join(rest)
    } else if p == "~" {
        home()
    } else {
        PathBuf::from(p)
    }
}

fn one_or_many<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        One(String),
        Many(Vec<String>),
    }
    Ok(match OneOrMany::deserialize(d)? {
        OneOrMany::One(s) if s.trim().is_empty() => vec![],
        OneOrMany::One(s) => vec![s],
        OneOrMany::Many(v) => v,
    })
}

fn yes() -> bool {
    true
}
fn fifteen() -> u64 {
    15
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct RommCfg {
    #[serde(default, deserialize_with = "one_or_many")]
    pub url: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// Only used if the OS keyring and ROMM_TOKEN are both empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u64>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct AppCfg {
    /// Sync automatically: on start-up, when an emulator closes, and every `sync_interval_min`.
    #[serde(default = "yes")]
    pub auto_sync: bool,
    #[serde(default = "fifteen")]
    pub sync_interval_min: u64,
    /// Start hidden in the tray.
    #[serde(default)]
    pub start_minimized: bool,
}

impl Default for AppCfg {
    fn default() -> Self {
        Self { auto_sync: true, sync_interval_min: 15, start_minimized: false }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    #[default]
    Firelight,
    Skyemu,
}

impl Kind {
    pub fn label(&self) -> &'static str {
        match self {
            Kind::Firelight => "Firelight",
            Kind::Skyemu => "SkyEmu",
        }
    }
    pub fn tag(&self) -> &'static str {
        match self {
            Kind::Firelight => "firelight",
            Kind::Skyemu => "skyemu",
        }
    }
    pub fn default_process(&self) -> &'static str {
        self.tag()
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct EmuCfg {
    #[serde(rename = "type")]
    pub kind: Kind,
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Firelight only: folder holding library.db / userdata.db.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub data_dir: String,
    /// Where save files live (Firelight: the per-game-hash folder; SkyEmu: its save path).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub save_dir: String,
    /// ROM folder(s). Downloads go into the first one, under <platform>/.
    #[serde(default, deserialize_with = "one_or_many")]
    pub rom_dir: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub exe: String,
    /// Process name used to tell whether the emulator is running.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub process: String,
    /// Emulator tag stored in RomM (defaults to the type name).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub romm_emulator: String,
}

impl EmuCfg {
    pub fn tag(&self) -> String {
        if self.romm_emulator.is_empty() { self.kind.tag().to_string() } else { self.romm_emulator.clone() }
    }
    pub fn process_name(&self) -> String {
        if self.process.is_empty() { self.kind.default_process().to_string() } else { self.process.clone() }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Config {
    #[serde(default)]
    pub romm: RommCfg,
    #[serde(default)]
    pub app: AppCfg,
    #[serde(default)]
    pub emulators: BTreeMap<String, EmuCfg>,
}

pub fn config_path() -> PathBuf {
    app_dir().join("config.toml")
}

impl Config {
    pub fn load() -> Result<Config> {
        Self::load_from(&config_path())
    }

    pub fn load_from(path: &Path) -> Result<Config> {
        if !path.is_file() {
            return Ok(Config::default());
        }
        let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }

    pub fn save(&self) -> Result<()> {
        let path = config_path();
        std::fs::create_dir_all(path.parent().unwrap())?;
        let body = toml::to_string_pretty(self)?;
        let text = format!("# savesync config - edited by the savesync app\n\n{body}");
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }
}

// ---------------------------------------------------------------- token

/// Token lookup order: OS keyring, ROMM_TOKEN env var, config file.
pub fn get_token(cfg: &Config) -> Option<String> {
    if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER) {
        if let Ok(t) = entry.get_password() {
            if !t.trim().is_empty() {
                return Some(t.trim().to_string());
            }
        }
    }
    if let Ok(t) = std::env::var("ROMM_TOKEN") {
        if !t.trim().is_empty() {
            return Some(t.trim().to_string());
        }
    }
    cfg.romm.token.clone().filter(|t| !t.trim().is_empty())
}

/// Store the token in the OS keyring (Windows Credential Manager / Secret Service).
pub fn set_token(token: &str) -> Result<()> {
    let entry = keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER).map_err(|e| anyhow::anyhow!("{e}"))?;
    if token.trim().is_empty() {
        let _ = entry.delete_credential();
        Ok(())
    } else {
        entry.set_password(token.trim()).map_err(|e| anyhow::anyhow!("{e}"))
    }
}

pub fn token_in_keyring() -> bool {
    keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER)
        .and_then(|e| e.get_password())
        .map(|t| !t.is_empty())
        .unwrap_or(false)
}
