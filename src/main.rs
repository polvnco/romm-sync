// No console window on Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod config;
mod emu;
mod platform;
mod romm;
mod sync;
mod worker;

use config::Config;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();

    // Headless mode for scripts/tests: savesync --headless <sync|push|pull|status> [emulator] [--prefer local|remote]
    if args.first().map(String::as_str) == Some("--headless") {
        std::process::exit(headless(&args[1..]));
    }

    let cfg = match Config::load() {
        Ok(c) => c,
        Err(e) => {
            rfd::MessageDialog::new()
                .set_title("savesync")
                .set_description(format!("Couldn't read the config file:\n\n{e:#}"))
                .show();
            Config::default()
        }
    };
    let start_hidden = args.iter().any(|a| a == "--minimized") || cfg.app.start_minimized;
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("savesync")
            .with_inner_size([760.0, 560.0])
            .with_min_inner_size([520.0, 360.0])
            .with_icon(platform::window_icon())
            .with_visible(!start_hidden),
        ..Default::default()
    };
    if let Err(e) = eframe::run_native("savesync", options, Box::new(|cc| Ok(Box::new(app::App::new(cc, cfg))))) {
        rfd::MessageDialog::new().set_title("savesync").set_description(format!("savesync failed to start:\n\n{e}")).show();
    }
}

fn headless(args: &[String]) -> i32 {
    use sync::{Mode, Prefer};
    let mode = match args.first().map(String::as_str) {
        Some("sync") => Mode::Sync,
        Some("push") => Mode::Push,
        Some("pull") => Mode::Pull,
        Some("status") | None => Mode::Status,
        Some(other) => {
            eprintln!("unknown mode {other}");
            return 2;
        }
    };
    let prefer = args.windows(2).find(|w| w[0] == "--prefer").map(|w| match w[1].as_str() {
        "local" => Prefer::Local,
        _ => Prefer::Remote,
    });
    let only_emu = args.get(1).filter(|a| !a.starts_with("--")).cloned();
    let path = std::env::var_os("SAVESYNC_CONFIG").map(std::path::PathBuf::from).unwrap_or_else(config::config_path);
    let cfg = match Config::load_from(&path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e:#}");
            return 2;
        }
    };
    let mut romm = match romm::Romm::connect(&cfg) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: {e:#}");
            return 3;
        }
    };
    let mut rc = 0;
    for (name, ecfg) in &cfg.emulators {
        if !ecfg.enabled || only_emu.as_ref().is_some_and(|o| o != name) {
            continue;
        }
        let emu = emu::Emulator::new(name, ecfg);
        let mut log = |m: String| println!("{m}");
        match sync::run(&emu, &mut romm, mode, prefer, None, &mut log) {
            Ok(rep) => {
                println!(
                    "[{name}] {} | pushed {} pulled {} in-sync {} conflicts {} unmatched {} would-push {} would-pull {}",
                    rep.summary(),
                    rep.pushed.len(),
                    rep.pulled.len(),
                    rep.in_sync,
                    rep.conflicts.len(),
                    rep.unmatched.len(),
                    rep.would_push.len(),
                    rep.would_pull.len()
                );
                if !rep.conflicts.is_empty() {
                    rc = rc.max(1);
                }
            }
            Err(e) => {
                println!("[{name}] error: {e:#}");
                rc = rc.max(3);
            }
        }
    }
    rc
}
