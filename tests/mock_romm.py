"""Tiny stand-in for the RomM endpoints savesync uses."""
import datetime as dt
import sys
from flask import Flask, jsonify, request, Response

app = Flask(__name__)
ROMS = [
    {"id": 1, "fs_name": "Dragon Ball Z - Buu's Fury (USA).gba", "name": "DBZ Buu's Fury",
     "md5_hash": "3a74fce97f1ea2b28c2a50ec3df0acee", "platform_fs_slug": "gba", "files": []},
    {"id": 2, "fs_name": "Super Mario Bros. (World).7z", "name": "Super Mario Bros.",
     "md5_hash": "deadbeefdeadbeefdeadbeefdeadbeef", "platform_fs_slug": "nes", "files": []},
    {"id": 3, "fs_name": "Pokemon Emerald (USA).gba", "name": "Pokemon Emerald",
     "md5_hash": None, "platform_fs_slug": "gba", "files": []},
]
SAVES, BLOBS = [], {}
AUTH = "Basic Y2hyaXM6aHVudGVyMg=="  # chris:hunter2


@app.before_request
def auth():
    if request.headers.get("Authorization") != AUTH:
        return Response("nope", 401)


@app.get("/api/roms")
def roms():
    lim, off = int(request.args.get("limit", 50)), int(request.args.get("offset", 0))
    return jsonify({"items": ROMS[off:off + lim], "total": len(ROMS)})


@app.get("/api/roms/<int:rid>/content/<path:name>")
def rom_content(rid, name):
    return Response(b"ROMDATA-%d" % rid)


@app.get("/api/saves")
def list_saves():
    return jsonify(SAVES)


@app.get("/api/saves/<int:sid>/content")
def save_content(sid):
    return Response(BLOBS[sid])


@app.post("/api/saves")
def upload():
    f = request.files["saveFile"]
    rid, emu = int(request.args["rom_id"]), request.args.get("emulator")
    data = f.read()
    now = dt.datetime.now(dt.timezone.utc).isoformat()
    for s in SAVES:
        if s["rom_id"] == rid and s["emulator"] == emu and s["file_name"] == f.filename:
            s["updated_at"] = now
            s["file_size_bytes"] = len(data)
            BLOBS[s["id"]] = data
            return jsonify(s)
    s = {"id": len(SAVES) + 100, "rom_id": rid, "emulator": emu, "file_name": f.filename,
         "updated_at": now, "file_size_bytes": len(data)}
    SAVES.append(s)
    BLOBS[s["id"]] = data
    return jsonify(s)


if __name__ == "__main__":
    app.run(port=int(sys.argv[1]))
