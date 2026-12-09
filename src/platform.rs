//! App icon, tray icon and start-with-OS support.
use anyhow::Result;

/// 32x32 RGBA icon drawn in code: a teal disc with a white circular "sync" arrow.
pub fn icon_rgba(size: u32) -> Vec<u8> {
    let mut px = vec![0u8; (size * size * 4) as usize];
    let c = size as f32 / 2.0;
    let r_out = c - 0.5;
    let (ring_out, ring_in) = (c * 0.62, c * 0.40);
    for y in 0..size {
        for x in 0..size {
            let (dx, dy) = (x as f32 + 0.5 - c, y as f32 + 0.5 - c);
            let d = (dx * dx + dy * dy).sqrt();
            let i = ((y * size + x) * 4) as usize;
            if d > r_out {
                continue;
            }
            let alpha = ((r_out - d).clamp(0.0, 1.0) * 255.0) as u8;
            let (mut r, mut g, mut b) = (20u8, 150u8, 140u8);
            // white ring with a gap at the top-right, plus an arrow head
            let ang = dy.atan2(dx).to_degrees(); // -180..180, 0 = right, -90 = up
            let on_ring = d <= ring_out && d >= ring_in && !(-80.0..-20.0).contains(&ang);
            let head = {
                // small triangle at the end of the ring (around -20 deg)
                let (hx, hy) = (c + ring_out * 0.85 * (-15f32).to_radians().cos(), c + ring_out * 0.85 * (-15f32).to_radians().sin());
                let (px_, py_) = (x as f32 + 0.5 - hx, y as f32 + 0.5 - hy);
                py_ > -c * 0.32 && py_ < c * 0.12 && px_.abs() < (c * 0.30) * (1.0 - (py_ + c * 0.32) / (c * 0.44)).max(0.0) + 0.5
            };
            if on_ring || head {
                (r, g, b) = (255, 255, 255);
            }
            px[i..i + 4].copy_from_slice(&[r, g, b, alpha]);
        }
    }
    px
}

pub fn window_icon() -> eframe::egui::IconData {
    eframe::egui::IconData { rgba: icon_rgba(64), width: 64, height: 64 }
}

pub struct Tray {
    _icon: tray_icon::TrayIcon,
    pub open_id: tray_icon::menu::MenuId,
    pub sync_id: tray_icon::menu::MenuId,
    pub quit_id: tray_icon::menu::MenuId,
}

pub fn build_tray() -> Result<Tray> {
    use tray_icon::menu::{Menu, MenuItem, PredefinedMenuItem};
    let menu = Menu::new();
    let open = MenuItem::new("Open savesync", true, None);
    let sync = MenuItem::new("Sync now", true, None);
    let quit = MenuItem::new("Quit", true, None);
    menu.append_items(&[&open, &sync, &PredefinedMenuItem::separator(), &quit])?;
    let icon = tray_icon::Icon::from_rgba(icon_rgba(32), 32, 32)?;
    let tray = tray_icon::TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("savesync")
        .with_icon(icon)
        .build()?;
    Ok(Tray { _icon: tray, open_id: open.id().clone(), sync_id: sync.id().clone(), quit_id: quit.id().clone() })
}

impl Tray {
    pub fn set_tooltip(&self, text: &str) {
        let _ = self._icon.set_tooltip(Some(text));
    }
}

// ---------------------------------------------------------------- autostart

#[cfg(windows)]
pub fn autostart_enabled() -> bool {
    use winreg::enums::HKEY_CURRENT_USER;
    winreg::RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Run")
        .and_then(|k| k.get_value::<String, _>("savesync"))
        .is_ok()
}

#[cfg(windows)]
pub fn set_autostart(on: bool) -> Result<()> {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_SET_VALUE};
    let key = winreg::RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(r"Software\Microsoft\Windows\CurrentVersion\Run", KEY_SET_VALUE)?;
    if on {
        let exe = std::env::current_exe()?;
        key.set_value("savesync", &format!("\"{}\" --minimized", exe.display()))?;
    } else {
        let _ = key.delete_value("savesync");
    }
    Ok(())
}

#[cfg(not(windows))]
fn desktop_file() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| crate::config::home().join(".config"));
    base.join("autostart/savesync.desktop")
}

#[cfg(not(windows))]
pub fn autostart_enabled() -> bool {
    desktop_file().is_file()
}

#[cfg(not(windows))]
pub fn set_autostart(on: bool) -> Result<()> {
    let f = desktop_file();
    if on {
        let exe = std::env::current_exe()?;
        std::fs::create_dir_all(f.parent().unwrap())?;
        std::fs::write(
            &f,
            format!(
                "[Desktop Entry]\nType=Application\nName=savesync\nExec=\"{}\" --minimized\nX-GNOME-Autostart-enabled=true\n",
                exe.display()
            ),
        )?;
    } else {
        let _ = std::fs::remove_file(&f);
    }
    Ok(())
}
