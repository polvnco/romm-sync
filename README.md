# savesync

A small tray app that keeps emulator save files in sync through a [RomM](https://github.com/rommapp/romm) server.
It works with **Firelight** (Windows) and **SkyEmu** (Windows and Linux), and each emulator only syncs its own saves.

## What it does

- **Syncs automatically**: at start-up, a few seconds after an emulator closes, and on a timer (15 minutes by default).
  It never touches an emulator's saves while that emulator is running.
- **Asks before overwriting**: if a save changed on both this PC and RomM since the last sync, it lists it under
  *Needs your decision*. You pick which copy to keep, and the other one is backed up first.
- **Backs up**: every local save it replaces is copied to `backups/` in the config folder.
- **Downloads games** from your RomM library (Games tab) into the emulator's ROM folder, then pulls any save for them.
- **Launches** emulators, or a specific SkyEmu game, from the app.

Closing the window hides it to the tray. Use **Quit** in the tray menu to exit.

## Install

Download the build for your system from the repo's **Releases** page, or from the latest run under **Actions**:

- Windows: `savesync-windows-x64.exe`. Put it anywhere (e.g. `C:\Users\<you>\savesync\`) and run it.
- Linux: `savesync-linux-x64`. Make it executable (`chmod +x`) and run it.

Then open **Settings**: add the RomM address(es), paste your API token and click **Save token**, check the emulator
paths, and click **Save settings**. Tick **Start with Windows** to keep it running in the background.

## Where things live

| | Windows | Linux |
|---|---|---|
| Config | `%APPDATA%\savesync\config.toml` | `~/.config/savesync/config.toml` |
| Token | Windows Credential Manager | Secret Service (KWallet / GNOME Keyring) |
| Backups, sync state, log | `%APPDATA%\savesync\` | `~/.config/savesync/` |

The token can also come from a `ROMM_TOKEN` environment variable.

## Emulator setup

**Firelight**: point *Save folder* at Firelight's save directory (usually `Documents\Firelight\saves`). savesync
reads Firelight's `library.db` to work out which save belongs to which game. Firelight has to have scanned a game
before its save can be pulled.

**SkyEmu**: in SkyEmu's settings, set **Save File/State Path** to a folder (e.g. `Documents\SkyEmu\saves`), tick
**Create new files in paths**, and use the same folder as *Save folder* in savesync. Only in-game saves (`.sav`) are
synced; save states stay local.

## Building

```
cargo build --release
```

GitHub Actions builds both platforms on every push, and attaches them to a release when you push a `v*` tag.
`tests/run_test.py` runs the sync engine against a mock RomM server (needs `flask`).
