//! Minimal RomM API client (blocking).
use crate::config::{get_token, Config};
use anyhow::{anyhow, bail, Context, Result};
use reqwest::blocking::{multipart, Client, Response};
use serde_json::Value;
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct Rom {
    pub id: u64,
    pub fs_name: String,
    pub name: String,
    pub platform: String,
    pub md5s: Vec<String>,
    pub size: u64,
}

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct RemoteSave {
    pub id: u64,
    pub rom_id: u64,
    pub emulator: String,
    pub file_name: String,
    pub updated_at: String,
    pub download_path: Option<String>,
}

enum Auth {
    Bearer(String),
    Basic(String, String),
}

pub struct Romm {
    pub base: String,
    http: Client,
    auth: Auth,
    roms: Option<Vec<Rom>>,
    by_md5: HashMap<String, usize>,
    by_name: HashMap<String, Vec<usize>>,
    by_stem: HashMap<String, Vec<usize>>,
}

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or_default().to_string()
}
fn u(v: &Value, k: &str) -> u64 {
    v.get(k).and_then(Value::as_u64).unwrap_or_default()
}

fn items(v: Value) -> Vec<Value> {
    match v {
        Value::Array(a) => a,
        Value::Object(mut o) => match o.remove("items") {
            Some(Value::Array(a)) => a,
            _ => vec![],
        },
        _ => vec![],
    }
}

fn stem(name: &str) -> String {
    Path::new(name).file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default()
}

impl Romm {
    pub fn connect(cfg: &Config) -> Result<Romm> {
        let auth = if let Some(t) = get_token(cfg) {
            Auth::Bearer(t)
        } else {
            let user = std::env::var("ROMM_USERNAME").ok().or(cfg.romm.username.clone());
            let pw = std::env::var("ROMM_PASSWORD").ok().or(cfg.romm.password.clone());
            match (user, pw) {
                (Some(u), Some(p)) if !u.is_empty() && !p.is_empty() => Auth::Basic(u, p),
                _ => bail!("No RomM token set. Add it in Settings."),
            }
        };
        if cfg.romm.url.is_empty() {
            bail!("No RomM address set. Add it in Settings.");
        }
        let timeout = Duration::from_secs(cfg.romm.timeout.unwrap_or(30));
        let http = Client::builder().timeout(timeout).build()?;
        let probe = Client::builder().timeout(Duration::from_secs(3)).build()?;
        let urls: Vec<String> = cfg.romm.url.iter().map(|u| u.trim().trim_end_matches('/').to_string()).collect();
        let base = if urls.len() == 1 {
            urls[0].clone()
        } else {
            urls.iter()
                .find(|u| probe.get(format!("{u}/api/heartbeat")).send().is_ok())
                .cloned()
                .ok_or_else(|| anyhow!("None of the RomM addresses answered: {}", urls.join(", ")))?
        };
        Ok(Romm {
            base,
            http,
            auth,
            roms: None,
            by_md5: HashMap::new(),
            by_name: HashMap::new(),
            by_stem: HashMap::new(),
        })
    }

    fn req(&self, method: reqwest::Method, path: &str) -> reqwest::blocking::RequestBuilder {
        let url = if path.starts_with("http") { path.to_string() } else { format!("{}{}", self.base, path) };
        let rb = self.http.request(method, url);
        match &self.auth {
            Auth::Bearer(t) => rb.bearer_auth(t),
            Auth::Basic(u, p) => rb.basic_auth(u, Some(p)),
        }
    }

    fn check(&self, what: &str, r: reqwest::Result<Response>) -> Result<Response> {
        let r = r.map_err(|e| anyhow!("Can't reach RomM at {}: {e}", self.base))?;
        match r.status().as_u16() {
            200..=299 => Ok(r),
            401 | 403 => bail!("RomM rejected the token ({}). Check it in Settings.", r.status()),
            code => {
                let body = r.text().unwrap_or_default();
                bail!("{what} -> {code}: {}", body.chars().take(300).collect::<String>())
            }
        }
    }

    // ------------------------------------------------------------ roms
    pub fn roms(&mut self) -> Result<&[Rom]> {
        if self.roms.is_none() {
            let mut out = Vec::new();
            let (mut offset, limit) = (0u64, 500u64);
            loop {
                let r = self.req(reqwest::Method::GET, "/api/roms")
                    .query(&[("limit", limit), ("offset", offset)])
                    .send();
                let page: Value = self.check("GET /api/roms", r)?.json()?;
                let total = page.get("total").and_then(Value::as_u64);
                let batch = items(page);
                let n = batch.len() as u64;
                for v in batch {
                    let mut md5s = vec![s(&v, "md5_hash").to_lowercase()];
                    if let Some(files) = v.get("files").and_then(Value::as_array) {
                        md5s.extend(files.iter().map(|f| s(f, "md5_hash").to_lowercase()));
                    }
                    md5s.retain(|m| !m.is_empty());
                    let platform = [s(&v, "platform_fs_slug"), s(&v, "platform_slug")]
                        .into_iter()
                        .find(|p| !p.is_empty())
                        .unwrap_or_default();
                    let fs_name = s(&v, "fs_name");
                    let name = Some(s(&v, "name")).filter(|n| !n.is_empty()).unwrap_or_else(|| fs_name.clone());
                    out.push(Rom { id: u(&v, "id"), fs_name, name, platform, md5s, size: u(&v, "fs_size_bytes") });
                }
                offset += n;
                if n == 0 || total.map_or(true, |t| offset >= t) {
                    break;
                }
            }
            for (i, r) in out.iter().enumerate() {
                for m in &r.md5s {
                    self.by_md5.entry(m.clone()).or_insert(i);
                }
                self.by_name.entry(r.fs_name.to_lowercase()).or_default().push(i);
                self.by_stem.entry(stem(&r.fs_name)).or_default().push(i);
            }
            self.roms = Some(out);
        }
        Ok(self.roms.as_deref().unwrap())
    }

    /// Match by ROM MD5 first, then an unambiguous file name.
    pub fn match_rom(&mut self, md5: Option<&str>, filename: &str) -> Result<Option<Rom>> {
        self.roms()?;
        let roms = self.roms.as_ref().unwrap();
        if let Some(m) = md5 {
            if let Some(&i) = self.by_md5.get(&m.to_lowercase()) {
                return Ok(Some(roms[i].clone()));
            }
        }
        for (table, key) in [(&self.by_name, filename.to_lowercase()), (&self.by_stem, stem(filename))] {
            if let Some(hits) = table.get(&key) {
                if hits.len() == 1 {
                    return Ok(Some(roms[hits[0]].clone()));
                }
            }
        }
        Ok(None)
    }

    pub fn download_rom(&self, rom: &Rom, dest_dir: &Path, mut progress: impl FnMut(u64)) -> Result<PathBuf> {
        std::fs::create_dir_all(dest_dir)?;
        let dest = dest_dir.join(&rom.fs_name);
        let tmp = dest_dir.join(format!("{}.part", rom.fs_name));
        let mut r = self
            .req(reqwest::Method::GET, &format!("/api/roms/{}/content/{}", rom.id, urlencode(&rom.fs_name)))
            .send();
        if matches!(&r, Ok(resp) if matches!(resp.status().as_u16(), 404 | 405)) {
            r = self
                .req(reqwest::Method::GET, "/api/roms/download")
                .query(&[("rom_ids", rom.id.to_string()), ("filename", rom.fs_name.clone())])
                .send();
        }
        let mut resp = self.check("ROM download", r)?;
        let mut file = std::fs::File::create(&tmp)?;
        let mut buf = vec![0u8; 1 << 20];
        let mut done = 0u64;
        loop {
            let n = std::io::Read::read(&mut resp, &mut buf)?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n])?;
            done += n as u64;
            progress(done);
        }
        drop(file);
        std::fs::rename(&tmp, &dest)?;
        Ok(dest)
    }

    // ------------------------------------------------------------ saves
    /// Newest remote save per ROM for one emulator tag.
    pub fn saves(&self, emulator: &str) -> Result<HashMap<u64, RemoteSave>> {
        let r = self.req(reqwest::Method::GET, "/api/saves").send();
        let data: Value = self.check("GET /api/saves", r)?.json()?;
        let mut best: HashMap<u64, RemoteSave> = HashMap::new();
        for v in items(data) {
            let save = parse_save(&v);
            if save.emulator != emulator {
                continue;
            }
            match best.get(&save.rom_id) {
                Some(b) if b.updated_at >= save.updated_at => {}
                _ => {
                    best.insert(save.rom_id, save);
                }
            }
        }
        Ok(best)
    }

    pub fn save_bytes(&self, save: &RemoteSave) -> Result<Vec<u8>> {
        let r = self.req(reqwest::Method::GET, &format!("/api/saves/{}/content", save.id)).send();
        let r = match (&r, &save.download_path) {
            (Ok(resp), Some(p)) if matches!(resp.status().as_u16(), 404 | 405) => {
                self.req(reqwest::Method::GET, p.strip_prefix(&self.base).unwrap_or(p)).send()
            }
            _ => r,
        };
        Ok(self.check("save download", r)?.bytes()?.to_vec())
    }

    pub fn upload_save(&self, rom_id: u64, emulator: &str, filename: &str, data: Vec<u8>) -> Result<RemoteSave> {
        let part = multipart::Part::bytes(data)
            .file_name(filename.to_string())
            .mime_str("application/octet-stream")?;
        let form = multipart::Form::new().part("saveFile", part);
        let r = self
            .req(reqwest::Method::POST, "/api/saves")
            .query(&[("rom_id", rom_id.to_string()), ("emulator", emulator.to_string()), ("overwrite", "true".into())])
            .multipart(form)
            .send();
        let body: Value = self.check("save upload", r)?.json().context("RomM upload reply")?;
        let v = match &body {
            Value::Object(o) if o.get("saves").and_then(Value::as_array).is_some_and(|a| !a.is_empty()) => {
                o["saves"].as_array().unwrap().last().unwrap().clone()
            }
            Value::Array(a) if !a.is_empty() => a.last().unwrap().clone(),
            other => other.clone(),
        };
        Ok(parse_save(&v))
    }
}

fn parse_save(v: &Value) -> RemoteSave {
    RemoteSave {
        id: u(v, "id"),
        rom_id: u(v, "rom_id"),
        emulator: s(v, "emulator"),
        file_name: s(v, "file_name"),
        updated_at: s(v, "updated_at"),
        download_path: Some(s(v, "download_path")).filter(|p| !p.is_empty()),
    }
}

fn urlencode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}
