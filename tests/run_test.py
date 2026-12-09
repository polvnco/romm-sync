"""End-to-end test: two fake machines syncing through the mock RomM."""
import os, sqlite3, subprocess, sys, time, shutil, json, hashlib
from pathlib import Path

ROOT = Path(__file__).resolve().parent
TOOL = ROOT.parent / "target/debug/savesync"
WORK = Path("/tmp/savesync-test")
shutil.rmtree(WORK, ignore_errors=True)
PORT = 8799

LIB_SQL = """
CREATE TABLE rom_files(id INTEGER PRIMARY KEY,file_path TEXT NOT NULL,file_size INTEGER NOT NULL,file_md5 TEXT NOT NULL,file_crc32 TEXT NOT NULL,in_archive INTEGER NOT NULL DEFAULT 0,archive_file_path TEXT,platform_id INTEGER NOT NULL,content_hash TEXT NOT NULL,firelight_rom_id INTEGER,created_at INTEGER NOT NULL);
CREATE TABLE entriesv1(id INTEGER PRIMARY KEY,display_name TEXT NOT NULL,content_hash TEXT NOT NULL,platform_id INTEGER NOT NULL,active_save_slot INTEGER NOT NULL DEFAULT 1, hidden INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL);
"""
USER_SQL = "CREATE TABLE savefile_metadata(id INTEGER PRIMARY KEY AUTOINCREMENT,content_id TEXT NOT NULL,slot_number INTEGER NOT NULL,savefile_md5 TEXT NOT NULL,last_modified_at INTEGER NOT NULL,created_at INTEGER NOT NULL, UNIQUE(content_id, slot_number));"
DBZ = "3a74fce97f1ea2b28c2a50ec3df0acee"
SMB = "8e3630186e35d477231bf8fd50e54cdd"
UNK = "11111111111111111111111111111111"


def machine(name, with_ini_savedir=False):
    m = WORK / name
    fl = m / "Firelight"
    (fl / "firelight-emulator.com").mkdir(parents=True)
    lib = sqlite3.connect(fl / "library.db"); lib.executescript(LIB_SQL)
    rows = [
        (1, "M:/games/library/roms/gba/Dragon Ball Z - Buu's Fury (USA).gba", DBZ, 0, "", 3, DBZ),
        (2, "Super Mario Bros. (World).nes", "f94bb9bb55f325d9af8a0fff80b9376d", 1,
         "M:/games/library/roms/nes/Super Mario Bros. (World).7z", 5, SMB),
        (3, "M:/games/library/roms/gba/Homebrew.gba", UNK, 0, "", 3, UNK),
    ]
    for i, p, md, arc, ap, plat, ch in rows:
        lib.execute("INSERT INTO rom_files VALUES (?,?,?,?,?,?,?,?,?,?,?)", (i, p, 1, md, ":)", arc, ap, plat, ch, None, 0))
        lib.execute("INSERT INTO entriesv1(id,display_name,content_hash,platform_id,created_at) VALUES (?,?,?,?,0)",
                    (i, Path(p).name, ch, plat))
    lib.commit(); lib.close()
    u = sqlite3.connect(fl / "userdata.db"); u.executescript(USER_SQL)
    u.execute("INSERT INTO savefile_metadata(content_id,slot_number,savefile_md5,last_modified_at,created_at) VALUES (?,1,'old',0,1)", (DBZ,))
    u.commit(); u.close()
    saves = m / "FirelightSaves"; saves.mkdir()
    if with_ini_savedir:
        (fl / "firelight-emulator.com/Firelight.ini").write_text(f"[Saves]\nSaveDirectory={saves}\n")
    roms = m / "skyroms"; roms.mkdir()
    (roms / "Pokemon Emerald (USA).gba").write_bytes(b"emerald-rom")
    cfg = m / "config.toml"
    cfg.write_text(f'''
[romm]
url = "http://127.0.0.1:{PORT}"
username = "chris"
password = "hunter2"
[emulators.firelight]
type = "firelight"
data_dir = "{fl}"
save_dir = "{'' if with_ini_savedir else saves}"
rom_dir = "{m / 'flroms'}"
process = "no-such-proc"
[emulators.skyemu]
type = "skyemu"
rom_dir = "{roms}"
process = "no-such-proc"
''')
    return m


def run(m, *args, expect=0):
    env = dict(os.environ, XDG_CONFIG_HOME=str(m / "xdg"), SAVESYNC_CONFIG=str(m / "config.toml"))
    env.pop("ROMM_TOKEN", None)
    p = subprocess.run([str(TOOL), "--headless", *args], capture_output=True, text=True, env=env)
    print(f"$ [{m.name}] savesync {' '.join(args)}  (rc={p.returncode})")
    print(p.stdout + p.stderr)
    assert p.returncode == expect, f"expected rc {expect}, got {p.returncode}"
    return p.stdout


srv = subprocess.Popen([sys.executable, str(ROOT / "mock_romm.py"), str(PORT)],
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
time.sleep(1.5)
try:
    A, B = machine("A"), machine("B", with_ini_savedir=True)
    a_dbz = A / "FirelightSaves" / DBZ / "slot1" / "savefile.srm"
    b_dbz = B / "FirelightSaves" / DBZ / "slot1" / "savefile.srm"
    a_dbz.parent.mkdir(parents=True); a_dbz.write_bytes(b"dbz-save-v1")
    a_smb = A / "FirelightSaves" / SMB / "slot1" / "savefile.srm"
    a_smb.parent.mkdir(parents=True); a_smb.write_bytes(b"smb-save-v1")
    a_unk = A / "FirelightSaves" / UNK / "slot1" / "savefile.srm"
    a_unk.parent.mkdir(parents=True); a_unk.write_bytes(b"homebrew")
    (A / "skyroms" / "Pokemon Emerald (USA).sav").write_bytes(b"emerald-v1")

    print("== 1. machine A: status then sync (push everything)")
    out = run(A, "status")
    assert "[firelight] would push 2" in out and "unmatched 1" in out and "[skyemu] would push 1" in out, out
    run(A, "sync")
    out = run(A, "status")
    assert out.count("up to date") == 2, out

    print("== 2. machine B (save dir from Firelight.ini): pull")
    run(B, "pull")
    assert b_dbz.read_bytes() == b"dbz-save-v1"
    assert (B / "skyroms" / "Pokemon Emerald (USA).sav").read_bytes() == b"emerald-v1"
    md = sqlite3.connect(B / "Firelight/userdata.db").execute("SELECT savefile_md5 FROM savefile_metadata").fetchone()[0]
    assert md == hashlib.md5(b"dbz-save-v1").hexdigest(), md

    print("== 3. B plays, pushes; A pulls (with backup)")
    b_dbz.write_bytes(b"dbz-save-v2")
    run(B, "push", "firelight")
    run(A, "pull", "firelight")
    assert a_dbz.read_bytes() == b"dbz-save-v2"
    backups = list((A / "xdg/savesync/backups/firelight").rglob("*.srm"))
    assert backups and backups[0].read_bytes() == b"dbz-save-v1", backups
    n_backups = len(backups)

    print("== 4. both change -> conflict, then --prefer remote")
    a_dbz.write_bytes(b"dbz-A-v3")
    b_dbz.write_bytes(b"dbz-B-v3")
    run(B, "push", "firelight")
    out = run(A, "sync", "firelight", expect=1)
    assert "CONFLICT" in out and a_dbz.read_bytes() == b"dbz-A-v3", out
    run(A, "sync", "firelight", "--prefer", "remote")
    assert a_dbz.read_bytes() == b"dbz-B-v3"
    allb = sorted(p.read_bytes() for p in (A / "xdg/savesync/backups/firelight").rglob("*.srm"))
    assert allb == [b"dbz-A-v3", b"dbz-save-v1"], allb  # both backups kept, none overwritten
    run(A, "status", "firelight")


    print("== 6. same file on both sides, never synced -> recorded as in sync, no conflict")
    C = machine("C")
    c_dbz = C / "FirelightSaves" / DBZ / "slot1" / "savefile.srm"
    c_dbz.parent.mkdir(parents=True); c_dbz.write_bytes(b"dbz-B-v3")
    out = run(C, "sync", "firelight")
    assert "in-sync 1" in out, out

    print("ALL TESTS PASSED")
finally:
    srv.terminate()
