#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Jared Fisher and Unrealizer contributors
"""Run every user-facing feature once against the official games installed here.

The sweep (scripts/sweep.py) converts every asset of every package. This script
checks the features around it: each CLI command and each MCP tool, on real
assets picked from each installed game, and checks what they write (a PNG is a
PNG with pixels in it, a glTF has meshes, a WAV has samples...). The glTF
files it writes are checked by the Khronos validator in test-all's
`gltf-validate` step.

    python3 scripts/feature_check.py --cli target/release/unrealizer --out out/
    python3 scripts/feature_check.py --games ut2004=/games/UT2004 --only render,print

Writes out/features.json and out/FEATURES.md: one row per feature and game,
pass / fail / skip, with the command that ran. Game files never leave this
machine; only names relative to the install are recorded.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import struct
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "scripts"))

MESH_CLASSES = ("SkeletalMesh", "LodMesh", "Mesh", "VertMesh")
STATIC_CLASSES = ("StaticMesh",)
TEXTURE_CLASSES = ("Texture", "Texture2D")
SOUND_CLASSES = ("Sound", "SoundNodeWave", "Music")
SCRIPT_CLASSES = ("Class",)
MAP_EXT = {".unr", ".ut2", ".un2", ".ut3", ".udk", ".umap"}

# Where each kind of asset usually lives, looked at first (keeps discovery fast).
PREFER = {
    "mesh": ["Animations/HumanMaleA.ukx", "System/BotPack.u", "System/UnrealI.u", "CookedPC/CH_"],
    "static": ["StaticMeshes/", "CookedPC/"],
    "texture": ["Textures/", "CookedPC/"],
    "sound": ["Sounds/", "CookedPC/"],
    "script": ["System/Engine.u", "System/BotPack.u", "System/XGame.u", "System/UnrealI.u", "CookedPC/Script/"],
}


class Checker:
    def __init__(self, cli: str, out: Path, timeout: int):
        self.cli, self.out, self.timeout = cli, out, timeout
        self.rows: list[dict] = []
        self.list_cache: dict[Path, list[dict]] = {}

    # -- running ---------------------------------------------------------
    def run(self, args: list[str], timeout: int | None = None, stdin: str | None = None) -> tuple[int, str]:
        try:
            p = subprocess.run([self.cli, *args], capture_output=True, text=True, errors="replace",
                               timeout=timeout or self.timeout, input=stdin)
            return p.returncode, (p.stdout + p.stderr)
        except subprocess.TimeoutExpired:
            return 124, f"timed out after {timeout or self.timeout}s"

    def record(self, feature: str, game: str, status: str, detail: str, cmd: list[str] | None = None,
               secs: float = 0.0) -> None:
        row = {"feature": feature, "game": game, "status": status, "detail": detail[:300],
               "cmd": " ".join(cmd or []), "secs": round(secs, 1)}
        self.rows.append(row)
        print(f"[{status:4}] {feature:<22} {game:<8} {detail[:110]}", flush=True)

    def check(self, feature: str, game: str, args: list[str], verify=None, timeout: int | None = None,
              rel: dict[str, str] | None = None) -> bool:
        """Run a CLI command, then `verify()` -> (ok, detail). `rel` hides absolute paths in the report."""
        t = time.time()
        code, text = self.run(args, timeout)
        secs = time.time() - t
        shown = [self.hide(a, rel) for a in ["unrealizer", *args]]
        if code != 0:
            last = [ln for ln in text.strip().splitlines() if ln.strip()][-1:] or ["no output"]
            self.record(feature, game, "fail", f"exit {code}: {last[0]}", shown, secs)
            return False
        ok, detail = verify() if verify else (True, "ran")
        self.record(feature, game, "pass" if ok else "fail", detail, shown, secs)
        return ok

    def hide(self, arg: str, rel: dict[str, str] | None) -> str:
        for base, name in (rel or {}).items():
            arg = arg.replace(base, name)
        return arg.replace(str(self.out), "<out>")

    # -- discovery -------------------------------------------------------
    def exports(self, pkg: Path) -> list[dict]:
        if pkg not in self.list_cache:
            code, text = self.run(["list", str(pkg), "--json"], 120)
            try:
                self.list_cache[pkg] = json.loads(text[text.index("{"):]).get("exports", []) if code == 0 else []
            except ValueError:
                self.list_cache[pkg] = []
        return self.list_cache[pkg]

    def find(self, root: Path, pkgs: list[Path], kind: str, classes: tuple[str, ...], budget: int = 40):
        """First (package, object) whose class is in `classes`, preferred locations first."""
        rels = [(p, p.relative_to(root).as_posix()) for p in pkgs]
        pref = PREFER.get(kind, [])
        rels.sort(key=lambda pr: next((i for i, s in enumerate(pref) if s.lower() in pr[1].lower()), len(pref)))
        for pkg, _ in rels[:budget]:
            for e in self.exports(pkg):
                if e.get("class") in classes:
                    return pkg, e["object"]
        return None, None


# -- output checks -------------------------------------------------------
def png_ok(path: Path) -> tuple[bool, str]:
    if not path.is_file() or path.read_bytes()[:8] != b"\x89PNG\r\n\x1a\n":
        return False, f"no PNG at {path.name}"
    w, h = struct.unpack(">II", path.read_bytes()[16:24])
    try:
        from PIL import Image

        img = Image.open(path).convert("RGB").resize((64, 64))
        lo, hi = min(min(px) for px in img.getdata()), max(max(px) for px in img.getdata())
        if hi - lo < 8:
            return False, f"{w}x{h} PNG is blank (one colour)"
        return True, f"{w}x{h} PNG with image content"
    except ImportError:
        return path.stat().st_size > 2000, f"{w}x{h} PNG, {path.stat().st_size} bytes"


def gltf_ok(folder: Path) -> tuple[bool, str]:
    files = sorted(folder.rglob("*.gltf")) + sorted(folder.rglob("*.glb"))
    if not files:
        return False, "no glTF written"
    f = files[0]
    detail = f"{len(files)} glTF"
    if f.suffix == ".gltf":
        doc = json.loads(f.read_text(errors="replace"))
        detail += f", {len(doc.get('meshes', []))} meshes, {len(doc.get('animations', []))} animations"
        if not doc.get("meshes"):
            return False, detail + " (no meshes)"
    return True, detail


def wav_ok(folder: Path) -> tuple[bool, str]:
    wavs = sorted(folder.rglob("*.wav"))
    if not wavs:
        return False, "no WAV written"
    good = [w for w in wavs if w.read_bytes()[:4] == b"RIFF" and w.stat().st_size > 100]
    return len(good) == len(wavs), f"{len(good)}/{len(wavs)} WAV files with samples"


def files_ok(folder: Path, pattern: str, what: str, min_size: int = 1) -> tuple[bool, str]:
    found = [f for f in folder.rglob(pattern) if f.stat().st_size >= min_size]
    return bool(found), f"{len(found)} {what}"


# -- the checks ----------------------------------------------------------
def game_checks(c: Checker, gid: str, root: Path, only: set[str] | None) -> None:
    import sweep

    def want(name: str) -> bool:
        return not only or name in only

    rel = {str(root): f"<{gid}>"}
    out = c.out / gid
    shutil.rmtree(out, ignore_errors=True)
    out.mkdir(parents=True)
    pkgs = sorted((p for p in root.rglob("*") if p.suffix.lower() in sweep.PACKAGE_EXT and p.is_file()),
                  key=lambda p: str(p).lower())
    maps = [p for p in pkgs if p.suffix.lower() in MAP_EXT]

    if want("scan"):
        c.check("scan", gid, ["scan", str(root)], rel=rel)

    mesh_pkg, mesh = c.find(root, [p for p in pkgs if p.suffix.lower() not in MAP_EXT], "mesh", MESH_CLASSES)
    tex_pkg, tex = c.find(root, [p for p in pkgs if p.suffix.lower() not in MAP_EXT], "texture", TEXTURE_CLASSES)
    snd_pkg, snd = c.find(root, [p for p in pkgs if p.suffix.lower() not in MAP_EXT], "sound", SOUND_CLASSES)
    sm_pkg, sm = c.find(root, [p for p in pkgs if p.suffix.lower() not in MAP_EXT], "static", STATIC_CLASSES)
    scr_pkg, _ = c.find(root, [p for p in pkgs if p.suffix.lower() == ".u" or "script" in str(p).lower()],
                        "script", SCRIPT_CLASSES)

    def missing(feature: str, what: str) -> None:
        c.record(feature, gid, "skip", f"no {what} found in this install")

    if want("info"):
        target = mesh_pkg or (pkgs[0] if pkgs else None)
        if target:
            c.check("info", gid, ["info", str(target)], rel=rel)
    if want("character-gltf"):
        if mesh:
            d = out / "char-gltf"
            c.check("character-gltf", gid, ["convert", str(mesh_pkg), "--asset", mesh, "-o", str(d)],
                    lambda: gltf_ok(d), rel=rel)
        else:
            missing("character-gltf", "character mesh")
    if want("character-fbx"):
        if mesh:
            d = out / "char-fbx"

            def fbx_ok() -> tuple[bool, str]:
                fbx = sorted(d.glob("*.fbx"))
                good = [f for f in fbx if f.read_bytes()[:18] == b"Kaydara FBX Binary"]
                return bool(good), f"{len(good)} binary FBX, {sum(f.stat().st_size for f in good)} bytes"

            c.check("character-fbx", gid, ["convert", str(mesh_pkg), "--to", "fbx", "--asset", mesh, "-o", str(d)],
                    fbx_ok, rel=rel)
        else:
            missing("character-fbx", "character mesh")
    if want("static-mesh-gltf"):
        if sm:
            d = out / "sm-gltf"
            c.check("static-mesh-gltf", gid, ["convert", str(sm_pkg), "--asset", sm, "-o", str(d)],
                    lambda: gltf_ok(d), rel=rel)
        else:
            missing("static-mesh-gltf", "static mesh")
    if want("texture-png"):
        if tex:
            f = out / "tex.png"
            c.check("texture-png", gid, ["export-texture", str(tex_pkg), tex, "-o", str(f)], lambda: png_ok(f), rel=rel)
        else:
            missing("texture-png", "texture")
    if want("sound-wav"):
        if snd:
            d = out / "snd"
            c.check("sound-wav", gid, ["export-sound", str(snd_pkg), snd, "--wav", "-o", str(d / f"{snd}.wav")],
                    lambda: wav_ok(d), rel=rel)
        else:
            missing("sound-wav", "sound")
    if want("map-gltf"):
        if maps:
            m = maps[len(maps) // 2]
            d = out / "map-gltf"
            c.check("map-gltf", gid, ["convert", str(m), "-o", str(d), *sum((["--search", str(s)] for s in
                    sorted({p.parent for p in pkgs if p.suffix.lower() not in MAP_EXT})), [])],
                    lambda: gltf_ok(d), timeout=600, rel=rel)
        else:
            missing("map-gltf", "map")
    if want("render"):
        if mesh:
            f = out / "render.png"
            c.check("render", gid, ["render", str(mesh_pkg), "--asset", mesh, "--width", "640", "--height", "480",
                                    "-o", str(f)], lambda: png_ok(f), timeout=600, rel=rel)
        else:
            missing("render", "character mesh")
    if want("print"):
        if mesh:
            f = out / "print.3mf"
            c.check("print", gid, ["print", str(mesh_pkg), "--asset", mesh, "-o", str(f)],
                    lambda: (f.is_file() and f.stat().st_size > 1000, f"3MF, {f.stat().st_size if f.exists() else 0} bytes"),
                    timeout=600, rel=rel)
        else:
            missing("print", "character mesh")
    if want("script-extract"):
        if scr_pkg:
            d = out / "scripts"
            c.check("script-extract", gid, ["script", "extract", str(scr_pkg), "-o", str(d)],
                    lambda: files_ok(d, "*.uc", "classes as .uc"), rel=rel)
        else:
            missing("script-extract", "script package")
    if want("movie") and mesh and shutil.which("ffmpeg"):
        shot = out / "orbit.movie.json"
        mp4 = out / "orbit.mp4"
        c.check("movie", gid, ["movie", "preset", "orbit", str(mesh_pkg), "--asset", mesh, "--duration", "2",
                               "-o", str(shot), "--render", str(mp4), "--draft", "--size", "720p"],
                lambda: (mp4.is_file() and mp4.stat().st_size > 10_000, f"2 s MP4, {mp4.stat().st_size if mp4.exists() else 0} bytes"),
                timeout=900, rel=rel)
    if want("matinee") and gid in ("ut2004", "ut99", "unreal2", "uc2") and maps:
        found = 0
        for m in maps:
            code, text = c.run(["movie", "matinee", str(m)], 120)
            if code == 0 and "no matinee" not in text.lower() and text.strip():
                found += 1
        c.record("matinee", gid, "pass" if found else "skip", f"{found}/{len(maps)} maps list Matinee scenes")
    if want("verify-ut2004") and gid == "ut2004":
        ha = root / "Animations" / "HumanMaleA.ukx"
        if ha.exists():
            c.check("verify-ut2004", gid, ["verify-ut2004", str(ha), "--mesh", "MercMaleA", "--ut2004", str(root), "--strict"],
                    rel=rel)
    if want("mcp"):
        mcp_checks(c, gid, root, mesh_pkg, mesh, tex_pkg, tex, sm_pkg, sm, rel)


def mcp_checks(c: Checker, gid, root, mesh_pkg, mesh, tex_pkg, tex, sm_pkg, sm, rel) -> None:
    """Start the MCP server and call every tool that needs no running viewer."""
    outdir = c.out / gid / "mcp"
    outdir.mkdir(parents=True, exist_ok=True)
    calls = {
        "unrealizer_games": {},
        "unrealizer_support": {"game": gid},
        "unrealizer_scan": {"path": str(root)},
        "unrealizer_script_explain": {"message": "Error, Unexpected 'end of file'"},
        "unrealizer_recipe_check": {"files": [str(f) for f in sorted((ROOT / "docs/recipes/examples").glob("*.recipe.json"))[:3]]},
        "unrealizer_build_map": {"starter": "DM-FeatureCheck"},
    }
    if mesh:
        calls |= {
            "unrealizer_info": {"package": str(mesh_pkg)},
            "unrealizer_list": {"package": str(mesh_pkg)},
            "unrealizer_browse": {"package": str(mesh_pkg)},
            "unrealizer_convert": {"source": str(mesh_pkg), "asset": mesh},
            "unrealizer_render": {"input": str(mesh_pkg), "asset": mesh, "width": 320, "height": 240},
            "unrealizer_print": {"input": str(mesh_pkg), "asset": mesh},
        }
    if sm:
        calls["unrealizer_export_mesh"] = {"package": str(sm_pkg), "asset": sm, "output": "static.gltf"}
    if tex:
        calls["unrealizer_export_texture"] = {"package": str(tex_pkg), "object": tex}
    reqs = [{"jsonrpc": "2.0", "id": 0, "method": "initialize",
             "params": {"protocolVersion": "2024-11-05", "clientInfo": {"name": "feature-check", "version": "1"},
                        "capabilities": {}}},
            {"jsonrpc": "2.0", "method": "notifications/initialized"},
            {"jsonrpc": "2.0", "id": 1, "method": "tools/list"}]
    names = list(calls)
    for i, name in enumerate(names):
        reqs.append({"jsonrpc": "2.0", "id": 100 + i, "method": "tools/call",
                     "params": {"name": name, "arguments": calls[name]}})
    t = time.time()
    try:
        p = subprocess.run([c.cli, "mcp", "--output-dir", str(outdir), "--timeout", "300"],
                           input="\n".join(json.dumps(r) for r in reqs) + "\n",
                           capture_output=True, text=True, errors="replace", timeout=1800)
        text = p.stdout
    except subprocess.TimeoutExpired as e:
        text = e.stdout or ""
    replies = {}
    for line in str(text).splitlines():
        try:
            m = json.loads(line)
            replies[m.get("id")] = m
        except ValueError:
            # Ignore non-JSON diagnostic lines on stdout.
            pass
    tools = replies.get(1, {}).get("result", {}).get("tools", [])
    c.record("mcp-tools-list", gid, "pass" if tools else "fail", f"{len(tools)} tools listed", secs=time.time() - t)
    ok = 0
    for i, name in enumerate(names):
        r = replies.get(100 + i)
        good = bool(r) and "error" not in r and not r.get("result", {}).get("isError")
        ok += good
        if not good:
            msg = (r or {}).get("error") or (r or {}).get("result", {}).get("content", [{}])[0].get("text", "no reply")
            c.record(f"mcp:{name}", gid, "fail", c.hide(str(msg)[:200], rel))
    viewer = [t["name"] for t in tools if t["name"].startswith("unrealizer_viewer")]
    c.record("mcp-tools-call", gid, "pass" if ok == len(names) else "fail",
             f"{ok}/{len(names)} tool calls on {gid} files succeeded; {len(viewer)} live-viewer tools need a running viewer (not run here)")


def common_checks(c: Checker, only: set[str] | None) -> None:
    def want(name: str) -> bool:
        return not only or name in only

    out = c.out / "common"
    shutil.rmtree(out, ignore_errors=True)
    out.mkdir(parents=True)
    if want("support"):
        c.check("support", "all", ["support"])
    if want("games"):
        c.check("games", "all", ["games"])
    if want("build-map"):
        d = out / "map"
        c.check("build-map", "all", ["build-map", "--starter", "DM-FeatureCheck", "-o", str(d)],
                lambda: files_ok(d, "*.t3d", ".t3d map", 1000))
    if want("recipe-check"):
        recipes = sorted((ROOT / "docs/recipes/examples").glob("*.recipe.json"))
        if recipes:
            c.check("recipe-check", "all", ["recipe", "check", *map(str, recipes)],
                    lambda: (True, f"{len(recipes)} example recipes checked"))
    if want("script-explain"):
        c.check("script-explain", "all", ["script", "explain", "Error, Unexpected 'end of file'"])


def write_report(c: Checker, path: Path, meta: dict) -> None:
    (path / "features.json").write_text(json.dumps({"meta": meta, "rows": c.rows}, indent=1))
    counts = {s: sum(r["status"] == s for r in c.rows) for s in ("pass", "fail", "skip")}
    lines = [f"# Feature check ({meta['commit']}, {meta['date']})", "",
             f"{counts['pass']} pass, {counts['fail']} fail, {counts['skip']} skipped.", "",
             "| Feature | Game | Result | Detail | Seconds |", "|---|---|---|---|---|"]
    for r in c.rows:
        lines.append(f"| {r['feature']} | {r['game']} | {r['status']} | {r['detail'].replace('|', '/')} | {r['secs']} |")
    lines += ["", "## Commands", ""] + [f"- `{r['cmd']}`" for r in c.rows if r["cmd"]]
    (path / "FEATURES.md").write_text("\n".join(lines) + "\n")


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--cli", default=os.environ.get("UNREALIZER_CLI", "unrealizer"))
    ap.add_argument("--out", type=Path, required=True)
    ap.add_argument("--games", default="", help="id=path pairs separated by commas (default: auto-detect)")
    ap.add_argument("--only", default="", help="comma list of features")
    ap.add_argument("--timeout", type=int, default=300)
    a = ap.parse_args(argv)
    import sweep

    games: dict[str, Path] = {}
    for item in filter(None, a.games.split(",")):
        gid, _, path = item.partition("=")
        if path:
            games[gid] = Path(path)
    if not a.games:
        cache: dict = {}
        for gid in sweep.PROFILES:
            root = sweep.default_game_root([a.cli], gid, cache)
            if root:
                games[gid] = Path(root)
    a.out.mkdir(parents=True, exist_ok=True)
    c = Checker(a.cli, a.out.resolve(), a.timeout)
    only = set(filter(None, a.only.split(","))) or None
    common_checks(c, only)
    for gid, root in sorted(games.items()):
        print(f"== {gid}", flush=True)
        game_checks(c, gid, root, only)
    commit = subprocess.run(["git", "rev-parse", "--short", "HEAD"], cwd=ROOT, capture_output=True, text=True).stdout.strip()
    write_report(c, a.out, {"commit": commit, "date": time.strftime("%Y-%m-%d"), "games": sorted(games)})
    fails = [r for r in c.rows if r["status"] == "fail"]
    print(f"\n{len(c.rows)} checks, {len(fails)} failed. Report: {a.out / 'FEATURES.md'}")
    return 1 if fails else 0


if __name__ == "__main__":
    sys.exit(main())
