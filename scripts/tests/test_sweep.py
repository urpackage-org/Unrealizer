#!/usr/bin/env python3
"""Unit tests for `scripts/sweep.py`, using a stub `unrealizer` (no game files, no GPU).

The stub treats each fake package file as JSON describing what batch should report
for it, and decides render/script results from the asset or package name.
"""

from __future__ import annotations

import contextlib
import importlib.util
import io
import json
import os
from pathlib import Path
import struct
import sys
import tempfile
import unittest
import zipfile

REPO_ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("sweep", REPO_ROOT / "scripts/sweep.py")
assert spec and spec.loader
sweep = importlib.util.module_from_spec(spec)
sys.modules["sweep"] = sweep
spec.loader.exec_module(sweep)

STUB = r'''
import json, os, sys, time
from pathlib import Path
from PIL import Image

args = sys.argv[1:]
with open(os.environ["STUB_LOG"], "a") as f:
    f.write(json.dumps(args + ["env:no-game-search=" + os.environ.get("UNREALIZER_NO_GAME_SEARCH", "")]) + "\n")
as_json = args[0] == "--json"
if as_json:
    args = args[1:]
cmd = args[0]

def opt(name, default=None):
    return args[args.index(name) + 1] if name in args else default

GLTF = {"accessors": [{"count": 3, "min": [0, 0, 0], "max": [1, 2, 1]}, {"count": 3}, {"count": 4, "max": [2.0]}],
        "meshes": [{"primitives": [{"attributes": {"POSITION": 0}, "indices": 1}]}],
        "animations": [{"name": "Walk", "samplers": [{"input": 2}], "channels": [{"target": {"path": "rotation"}}]}]}

def wav(path, frames, tone=False):
    data = (b"\0\0\x10\x20" if tone else b"\0\0\0\0") * (frames // 2)
    fmt = struct.pack("<HHIIHH", 1, 1, 22050, 44100, 2, 16)
    body = b"WAVE" + b"fmt " + struct.pack("<I", 16) + fmt + b"data" + struct.pack("<I", len(data)) + data
    Path(path).write_bytes(b"RIFF" + struct.pack("<I", len(body)) + body)

import struct
if cmd == "scan":
    if args[1].endswith(".lin"):
        print("  Console linear-load map stream (9 exports in package 0)." if "dm-" in args[1] else "  Console linear-load stream (.lin or Dreamcast .dat). Could not inspect")
    print("  Packages by game: Unreal Tournament 2004 (3)")
elif cmd == "games":
    if os.environ.get("STUB_GAME"):
        print(f"Unreal Tournament 2004 at {os.environ['STUB_GAME']}: installable")
elif cmd == "batch":
    src, out = Path(args[1]), Path(opt("-o"))
    out.mkdir(parents=True, exist_ok=True)
    files = [src] if src.is_file() else sorted(p for p in src.rglob("*") if p.is_file())
    if any(f.suffix in (".uasset", ".umap") for f in files):  # a UE4 Paks folder: one file per package, no contents
        pkgs = []
        for f in files:
            spec = json.loads(f.read_text() or "{}")
            for o, kind in spec.get("out", {}).items():
                (out / o).parent.mkdir(parents=True, exist_ok=True)
                if kind == "gltf":
                    (out / o).write_text(json.dumps(GLTF))
                elif kind == "ogg":
                    (out / o).write_bytes(b"OggS....")
                else:
                    Image.new("RGBA", (8, 8), (10, 20, 30, 255)).save(out / o)
            pkgs.append({"path": f.relative_to(src).as_posix(), "status": spec.get("status", "converted"), "engine": "UE4/UE5",
                         "outputs": list(spec.get("out", {}))} | ({"notes": spec["notes"]} if "notes" in spec else {}))
        (out / "batch-report.json").write_text(json.dumps({"tool_version": "0.0-stub", "summary": {}, "packages": pkgs}))
        sys.exit(0)
    if not any(f.suffix.lower() in (".u", ".utx", ".usx", ".ut2", ".ukx") for f in files):
        print(f"Error: no Unreal packages found under {src} (looked for: u, utx)", file=sys.stderr); sys.exit(1)
    pkgs = []
    for f in files:
        if f.suffix.lower() not in (".u", ".utx", ".usx", ".ut2", ".ukx"):
            continue
        rel = f.name if src.is_file() else f.relative_to(src).as_posix()
        spec = json.loads(f.read_text() or "{}")
        outputs = []
        for o, kind in spec.get("outputs", {}).items():
            p = out / rel / o
            p.parent.mkdir(parents=True, exist_ok=True)
            if kind == "solid":
                Image.new("RGBA", (8, 8), (10, 20, 30, 255)).save(p)
            elif kind == "texture":
                im = Image.new("RGBA", (8, 8), (10, 20, 30, 255)); im.putpixel((1, 1), (200, 0, 0, 255)); im.save(p)
            elif kind == "wav":
                wav(p, 100)
            elif kind == "emptywav":
                wav(p, 0)
            elif kind == "tone":
                wav(p, 2000, tone=True)
            elif kind == "gltf":
                p.write_text(json.dumps(GLTF))
            elif kind == "gltf-empty":
                p.write_text(json.dumps(GLTF | {"meshes": []}))
            elif kind == "mapjson":
                p.write_text(json.dumps({"textures_resolved": 3, "textures_unresolved": ["Gone.Tex"]}))
            outputs.append(f"{rel}/{o}")
        pkgs.append({"path": rel, "status": spec.get("status", "converted"), "engine": "UE2 v128/29",
                     "notes": spec.get("notes", []), "contents": spec.get("contents", {}), "outputs": outputs,
                     "problems": spec.get("problems", [])})
    report = {"tool_version": "0.0-stub", "summary": {"packages": len(pkgs)}, "packages": pkgs}
    (out / "batch-report.json").write_text(json.dumps(report))
    print(f"Converted {len(pkgs)} package(s)")
elif cmd == "script":
    pkg = Path(args[2])
    if "Broken" in pkg.name:
        print(f"Error: {pkg} export 12 has a bad class table", file=sys.stderr); sys.exit(1)
    n = 3 if pkg.suffix.lower() == ".u" else 0
    print(f"{pkg.stem}: {n} classes with source -> {opt('-o')}")
elif cmd == "render":
    png, asset = opt("-o"), opt("--asset", "")
    if asset == "Hang":
        time.sleep(30)
    if asset == "SavedEmpty":
        print("Error: empty static mesh: UE2 StaticMesh SavedEmpty has no vertices or triangles (saved empty, nothing to convert)", file=sys.stderr)
        sys.exit(1)
    if asset == "Crash":
        print("thread 'main' (1) panicked at /x/wgpu/buffer.rs:683:36:\nbuffer slice can not be empty\n"
              "note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace", file=sys.stderr)
        sys.exit(101)
    im = Image.new("RGBA", (40, 40), (0, 0, 0, 0))
    if "--map" in args:
        im = Image.new("RGBA", (40, 40), (90, 90, 120, 255))
    elif asset == "White":
        im.paste((250, 250, 250, 255), (0, 0, 40, 20))
    elif asset != "Blank":
        im.paste((120, 60, 30, 255), (0, 0, 40, 20))
    if "--anim" in args and asset != "Frozen":
        im.paste((120, 60, 30, 255), (0, 20, 20, 40))  # the pose moves an arm
    im.save(png)
    print(f"Wrote {png}")
elif cmd == "unpack":
    dest = Path(opt("-o"))
    (dest / "Textures").mkdir(parents=True, exist_ok=True)
    (dest / "Textures" / "FromUmod.utx").write_text(json.dumps({"outputs": {"textures/A.png": "texture"}}))
elif cmd == "list":
    spec = json.loads((Path(opt("--game", "")) / args[1]).read_text() or "{}")
    if "exports" not in spec:
        sys.exit("Error: stub package has no export list")
    print("WARNING: noise before the JSON")
    print(json.dumps({"package": args[1], "exports": [{"index": i, "class": c, "object": o} for i, (c, o) in enumerate(spec["exports"])]}))
elif cmd == "convert":
    dest = Path(opt("-o"))
    if "broken" in args[1]:
        print("Error: table index 4002069 out of range", file=sys.stderr); sys.exit(1)
    dest.mkdir(parents=True, exist_ok=True)
    (dest / "map.gltf").write_text(json.dumps(GLTF))
    (dest / "map.json").write_text(json.dumps({"textures_resolved": 1, "textures_unresolved": []}))
elif cmd == "export-texture":
    im = Image.new("RGBA", (8, 8), (10, 20, 30, 255)); im.putpixel((1, 1), (200, 0, 0, 255)); im.save(opt("-o"))
elif cmd == "export-sound" and "--all" not in args:
    wav(opt("-o"), 2000, tone=True)
elif cmd == "export-sound":
    pkg, dest = Path(args[1]), Path(opt("-o"))
    dest.mkdir(parents=True, exist_ok=True)
    for name in json.loads(pkg.read_text()).get("contents", {}).get("music", []):
        (dest / f"{name}.it").write_bytes(b"" if name == "Mute" else b"IMPM....")
    print(f"Exported sounds to {dest}")
elif cmd == "support":
    print(json.dumps([{"id": i, "name": i.upper()} for i in ("ut2004", "ut99dc", "ut2003", "ue5")]))
else:
    sys.exit(f"stub: unknown command {cmd}")
'''


def write(p: Path, text: str = "") -> Path:
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_text(text)
    return p


def make_game(root: Path) -> Path:
    write(root / "System/UT2004.ini")
    write(root / "Animations/HumanMaleA.ukx", "{}")
    write(root / "Textures/Stock.utx", "{}")
    write(root / "Textures/Other.utx", "{}")
    write(root / "maps/DM-Stock.ut2", "{}")  # stock UT2004 uses a lowercase maps folder
    return root


def make_mod(root: Path) -> Path:
    j = json.dumps
    write(root / "Maps/DM-Mod.ut2", j({"contents": {"maps": ["myLevel"], "static_meshes": ["Rock"]},
                                       "outputs": {"map/map.json": "mapjson"}}))
    write(root / "StaticMeshes/ModMeshes.usx", j({"contents": {"static_meshes": ["Good", "White"]}}))
    write(root / "System/Mod.u", j({"contents": {"skeletal_meshes": ["Hero", "Crash", "Hang", "Blank"]},
                                    "outputs": {"sounds/Hit.wav": "wav", "sounds/Silent.wav": "emptywav"}}))
    write(root / "System/Broken.u", j({}))
    write(root / "Textures/Stock.utx", j({"outputs": {"textures/Flat.png": "solid", "textures/Ok.png": "texture"}}))
    write(root / "Help/readme.txt", "hi")
    return root


@unittest.skipUnless(sweep.HAS_PIL, "Pillow not installed")
class RunTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.stub = write(self.root / "bin/unrealizer", f"#!{sys.executable}\n{STUB}")
        self.stub.chmod(0o755)
        self.log = self.root / "stub.log"
        os.environ["STUB_LOG"] = str(self.log)
        self.game = make_game(self.root / "UT2004")
        self.mod = make_mod(self.root / "MyMod")
        self.out = self.root / "out"

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def sweep(self, *args: str) -> int:
        with contextlib.redirect_stdout(io.StringIO()):
            return sweep.main(list(args))

    def run_mod(self, *extra: str) -> dict:
        self.sweep("run", str(self.mod), "--out", str(self.out), "--cli", str(self.stub),
                   "--game-root", str(self.game), "--timeout", "2", "--jobs", "4", *extra)
        return json.loads((self.out / "results/MyMod.json").read_text())

    def calls(self, cmd: str) -> list[list[str]]:
        return [a for a in map(json.loads, self.log.read_text().splitlines()) if a[0] == cmd]

    def test_run_records_every_check(self) -> None:
        r = self.run_mod()
        self.assertTrue(r["finished"])
        self.assertEqual((r["profile"], r["kind"]), ("ut2004", "mod"))
        by = {(x["kind"], x["asset"]): x for x in r["renders"]}
        self.assertIn("panic: buffer slice can not be empty", sweep.error_line(by["mesh", "Crash"]["error"]))
        self.assertEqual(by["mesh", "Hang"]["rc"], "timeout")
        self.assertEqual(by["mesh", "Blank"]["coverage"], 0.0)
        self.assertGreater(by["static", "White"]["white"], 0.9)
        self.assertGreater(by["mesh", "Hero"]["coverage"], 0.4)
        self.assertIn(("map-inside", None), by)  # UT2004 has a stand-in character
        scripts = {Path(s["path"]).name: s["rc"] for s in r["scripts"]}
        self.assertEqual(scripts, {"Mod.u": 0, "Broken.u": 1})
        self.assertEqual((r["textures"]["total"], r["textures"]["solid_color"]), (2, 1))
        self.assertEqual((r["sounds"]["total"], r["sounds"]["empty"]), (2, 1))
        self.assertEqual(r["maps"][0]["unresolved_pkgs"], ["Gone"])
        # batch searched the mod's folders and the stock folders (lowercase maps too)
        batch = self.calls("batch")[0]
        search = {batch[i + 1] for i, a in enumerate(batch) if a == "--search"}
        self.assertIn(str(self.mod / "System"), search)
        self.assertIn(str(self.game / "maps"), search)
        # renders read the mod through the overlay; the stand-in comes from the game
        renders = self.calls("render")
        hero = next(a for a in renders if "Hero" in a)
        self.assertIn("/overlay/MyMod/System/Mod.u", hero[1])
        inside = next(a for a in renders if "--map" in a)
        self.assertEqual(inside[1], str(self.game / "Animations/HumanMaleA.ukx"))
        self.assertFalse((self.out / "overlay/MyMod").exists())  # removed after the source

    def test_resume_skips_finished_units(self) -> None:
        self.run_mod()
        n = {c: len(self.calls(c)) for c in ("batch", "render", "script")}
        self.run_mod("--resume")  # finished source: nothing runs
        self.assertEqual({c: len(self.calls(c)) for c in n}, n)
        (self.out / "results/MyMod.json").unlink()  # interrupted source: finished units are kept
        r = self.run_mod("--resume")
        self.assertTrue(r["finished"])
        self.assertEqual({c: len(self.calls(c)) for c in n}, n)
        self.assertEqual(len(r["renders"]), 9)
        self.assertTrue((self.out / "ledger/MyMod.jsonl").exists())
        self.run_mod()  # without --resume everything runs again
        self.assertEqual(len(self.calls("batch")), 2)

    def test_report_verdicts_and_grouping(self) -> None:
        self.run_mod()
        clean = make_game(self.root / "Clean")  # an install source passes cleanly
        (clean / "Textures/Stock.utx").write_text(json.dumps({"outputs": {"textures/Ok.png": "texture"}}))
        self.sweep("run", str(clean), "--out", str(self.out), "--cli", str(self.stub), "--timeout", "2")
        self.assertEqual(self.sweep("report", str(self.out), "--strict"), 1)
        summary = json.loads((self.out / "summary.json").read_text())
        verdicts = {s["id"]: s["verdict"] for s in summary["sources"]}
        self.assertEqual(verdicts, {"MyMod": "FAIL", "Clean": "PASS"})
        groups = {(g["category"], g["signature"]): g["count"] for g in summary["failure_groups"]}
        self.assertEqual(groups[("render-error", "panic: buffer slice can not be empty")], 1)
        self.assertIn(("render-timeout", "timed out after <n>s"), groups)
        self.assertIn(("render-blank", "blank image"), groups)
        self.assertIn(("sound-bad", "bad wav"), groups)
        self.assertTrue(any(c == "script-error" and "<path>" in s for c, s in groups))
        md = (self.out / "REPORT.md").read_text()
        self.assertIn("| MyMod | ut2004 | mod | FAIL |", md)
        self.assertIn("## Failures by category", md)
        self.assertTrue((self.out / "report-sheets/MyMod-flagged.png").exists())
        self.assertEqual(self.sweep("sheets", str(self.out)), 0)
        self.assertTrue((self.out / "sheets/mesh-01.png").exists())

    def make_asset_mod(self) -> Path:
        j = json.dumps
        root = self.root / "Assets"
        write(root / "Animations/Chars.ukx", j({
            "exports": [["MeshAnimation", "Anims"], ["SkeletalMesh", "Hero"], ["SkeletalMesh", "Frozen"],
                        ["SkeletalMesh", "Empty"], ["StaticMesh", "SavedEmpty"], ["Texture", "Skin"],
                        ["Texture", "Gone"], ["Texture", "Hollow"], ["FireTexture", "Flame"], ["Shader", "Shiny"], ["Sound", "Hit"],
                        ["Sound", "Quiet"], ["Music", "Song"], ["Music", "Mute"], ["Class", "Foo"],
                        ["Font", "F"], ["Font", "G"], ["Texture", "Default__Texture"]],
            "contents": {"skeletal_meshes": ["Hero", "Frozen", "Empty"], "static_meshes": ["SavedEmpty"],
                         "textures": ["Skin", "Gone", "Hollow"], "sounds": ["Hit", "Quiet"], "music": ["Song", "Mute"],
                         "classes": 1},
            "outputs": {"meshes/Hero/Hero.gltf": "gltf", "meshes/Frozen/Frozen.gltf": "gltf",
                        "meshes/Empty/Empty.gltf": "gltf-empty", "textures/Skin.png": "texture",
                        "sounds/Hit.wav": "tone", "sounds/Quiet.wav": "wav"},
            "problems": [{"summary": "Couldn't convert texture Gone.", "technical": "bad mip count 99"},
                         {"summary": "Couldn't convert texture Hollow.", "technical": "texture saved empty: its mips hold no pixel data (nothing to convert)"}],
        }))
        write(root / "System/Effects.u", j({  # the editor's leftover MyLevel in a code package
            "exports": [["Level", "MyLevel"]], "contents": {"maps": ["MyLevel"]}, "status": "failed",
            "notes": ["BSP vert pool index 0 out of range"]}))
        write(root / "Music/Loose.ogg", "OggS....")
        return root

    def test_ledger_has_one_row_per_export(self) -> None:
        mod = self.make_asset_mod()
        self.sweep("run", str(mod), "--out", str(self.out), "--cli", str(self.stub), "--game-root", str(self.game),
                   "--timeout", "5", "--no-inside", "--game", "My Game")
        rows = [json.loads(l) for l in (self.out / "ledger/Assets.jsonl").read_text().splitlines()]
        got = {(r["class"], r["object"]): (r["status"], r["reason"]) for r in rows}
        status = {k: v[0] for k, v in got.items()}
        self.assertEqual(status, {
            ("animation", "Anims"): "pass", ("skeletal_mesh", "Hero"): "pass", ("skeletal_mesh", "Frozen"): "warn",
            ("skeletal_mesh", "Empty"): "fail", ("static_mesh", "SavedEmpty"): "skipped", ("texture", "Skin"): "pass",
            ("texture", "Gone"): "fail", ("texture", "Hollow"): "skipped", ("texture", "Flame"): "skipped", ("material", "Shiny"): "skipped",
            ("sound", "Hit"): "pass", ("sound", "Quiet"): "warn", ("music", "Song"): "pass", ("music", "Mute"): "fail",
            ("script", "Foo"): "skipped", ("other", "Font"): "skipped", ("music", "Loose"): "pass",
            ("texture", "Default__Texture"): "skipped", ("map", "MyLevel"): "skipped",
        })
        self.assertIn("not a playable map", got["map", "MyLevel"][1])
        self.assertEqual(sum(r.get("n", 1) for r in rows), 20)  # 19 exports (2 fonts on one row) + the loose .ogg
        self.assertEqual(got["skeletal_mesh", "Empty"][1], "no triangles")
        self.assertIn("same as the rest pose", got["skeletal_mesh", "Frozen"][1])
        self.assertIn("bad mip count", got["texture", "Gone"][1])
        self.assertIn("silent", got["sound", "Quiet"][1])
        self.assertTrue(all(r["game"] == "My Game" for r in rows))
        pose = next(a for a in self.calls("render") if "--anim" in a and "Hero" in a)
        self.assertEqual(pose[pose.index("--anim") + 1:pose.index("--anim") + 4], ["Walk", "--time", "1.0"])
        r = json.loads((self.out / "results/Assets.json").read_text())
        self.assertEqual(r["ledger"]["skeletal_mesh"], {"pass": 1, "warn": 1, "fail": 1})
        ev = sweep.evaluate(r)
        cats = {c for c, _, _ in ev["fails"]}
        # the saved-empty mesh is a note, not a failure; Effects.u failed as a package (its level is skipped)
        self.assertEqual(cats, {"mesh-bad", "music-bad", "package-failed"})
        self.assertTrue(any("saved empty" in w for w in ev["warns"]))
        self.sweep("report", str(self.out))
        self.assertEqual(len((self.out / "assets.jsonl").read_text().splitlines()), len(rows))
        md = (self.out / "MATRIX.md").read_text()
        self.assertIn("| My Game | 1/1/1/0 | - | - | 0/0/0/1 | 1/0/0/0 | 1/0/1/3 | 0/0/0/1 | 1/1/0/0 | 2/0/1/0 |", md)
        self.assertIn("## Failures by cause", md)

    def test_ledger_falls_back_to_batch_contents_without_a_list(self) -> None:
        self.run_mod("--no-inside")  # the stub has no export list for these packages
        rows = [json.loads(l) for l in (self.out / "ledger/MyMod.jsonl").read_text().splitlines()]
        got = {(Path(r["package"]).name, r["class"], r["object"]): r["status"] for r in rows}
        self.assertEqual(got["Mod.u", "skeletal_mesh", "Crash"], "fail")
        self.assertEqual(got["ModMeshes.usx", "static_mesh", "White"], "warn")
        self.assertEqual(got["DM-Mod.ut2", "map", "myLevel"], "warn")  # unresolved texture
        self.assertEqual(got["Broken.u", "package", "Broken.u"], "skipped")

    def test_paks_ledger_comes_from_list_and_the_written_file(self) -> None:
        j = json.dumps
        paks = self.root / "Paks"
        for rel, spec in {
            "Game/Hero.uasset": {"exports": [["SkeletalMesh", "Hero"]], "out": {"Game/Hero.gltf": "gltf"}},
            "Game/Weapons/Gun.uasset": {"exports": [["StaticMesh", "Gun"]], "out": {"Game/Weapons/Gun.gltf": "gltf"}},
            "Game/Skin.uasset": {"exports": [["Texture2D", "Skin"]], "out": {"Game/Skin.png": "solid"}},
            "Game/Font.uasset": {"exports": [["Font", "Font"], ["Texture2D", "Font_PageA"], ["Texture2D", "Font_PageB"]],
                                 "out": {"Game/Font.png": "solid", "Game/Font_Font_PageB.png": "solid"}},
            "Game/Hit.uasset": {"exports": [["SoundWave", "Hit"]], "out": {"Game/Hit.ogg": "ogg"}},
            "Game/EmptyWave.uasset": {"exports": [["SoundWave", "EmptyWave"]], "status": "nothing-to-convert",
                                      "notes": ["Game/EmptyWave.uasset is saved empty in the package (nothing to convert)."]},
            "Game/MixedSounds.uasset": {"exports": [["SoundWave", "EmptyOne"], ["SoundWave", "BrokenTwo"]],
                                        "status": "failed",
                                        "notes": ["sound EmptyOne is saved empty in the package (nothing to convert).",
                                                  "missing .ubulk"]},
            "Game/Bad.uasset": {"exports": [["SoundWave", "Bad"]], "status": "failed", "notes": ["no readable payload"]},
            "Game/Walk.uasset": {"exports": [["AnimSequence", "Walk"]], "status": "nothing-to-convert"},
            "Game/BP.uasset": {"exports": [["Blueprint", "BP"], ["Material", "M"]], "status": "nothing-to-convert"},
            "Game/Maps/DM-A.umap": {"exports": [["World", "DM-A"], ["Level", "PersistentLevel"], ["StaticMeshActor", "A"]],
                                    "status": "nothing-to-convert"},
            "Game/Maps/broken.umap": {"exports": [["World", "broken"]], "status": "nothing-to-convert"},
        }.items():
            write(paks / rel, j(spec))
        self.sweep("run", str(paks), "--out", str(self.out), "--cli", str(self.stub), "--profile", "ue4", "--timeout", "5",
                   "--game", "UT4")
        rows = [json.loads(l) for l in (self.out / "ledger/Paks.jsonl").read_text().splitlines()]
        got = {(Path(r["package"]).name, r["class"], r["object"]): r for r in rows}
        self.assertEqual({k: v["status"] for k, v in got.items()}, {
            ("Hero.uasset", "skeletal_mesh", "Hero"): "pass", ("Gun.uasset", "static_mesh", "Gun"): "pass",
            ("Skin.uasset", "texture", "Skin"): "warn", ("Hit.uasset", "sound", "Hit"): "pass",
            ("Font.uasset", "texture", "Font_PageA"): "warn", ("Font.uasset", "texture", "Font_PageB"): "warn",
            ("Font.uasset", "other", "Font"): "skipped",
            ("Bad.uasset", "sound", "Bad"): "fail", ("Walk.uasset", "animation", "Walk"): "skipped",
            ("EmptyWave.uasset", "sound", "EmptyWave"): "skipped",
            ("MixedSounds.uasset", "sound", "EmptyOne"): "skipped",
            ("MixedSounds.uasset", "sound", "BrokenTwo"): "fail",
            ("BP.uasset", "material", "M"): "skipped", ("BP.uasset", "other", "Blueprint"): "skipped",
            ("DM-A.umap", "map", "DM-A"): "pass", ("DM-A.umap", "other", "World"): "skipped",
            ("DM-A.umap", "other", "Level"): "skipped", ("DM-A.umap", "other", "StaticMeshActor"): "skipped",
            ("broken.umap", "map", "broken"): "fail", ("broken.umap", "other", "World"): "skipped",
        })
        self.assertIn("saved empty", got["EmptyWave.uasset", "sound", "EmptyWave"]["reason"])
        self.assertIn("no readable payload", got["Bad.uasset", "sound", "Bad"]["reason"])
        self.assertTrue(got["Gun.uasset", "static_mesh", "Gun"]["weapon"])
        self.assertTrue(Path(got["Hero.uasset", "skeletal_mesh", "Hero"]["render"]).is_file())
        self.assertTrue(Path(got["DM-A.umap", "map", "DM-A"]["render"]).is_file())
        hero = next(a for a in self.calls("render") if "Game/Hero.uasset" in a)
        self.assertEqual(hero[hero.index("--game") + 1], str(paks))  # meshes are drawn from the archive, with textures
        r = json.loads((self.out / "results/Paks.json").read_text())
        ev = sweep.evaluate(r)
        self.assertEqual({c for c, _, _ in ev["fails"]}, {"package-failed", "pak-sound", "pak-map"})
        self.sweep("run", str(paks), "--out", str(self.out), "--cli", str(self.stub), "--profile", "ue4", "--timeout", "5",
                   "--game", "UT4", "--resume")
        again = [json.loads(l) for l in (self.out / "ledger/Paks.jsonl").read_text().splitlines()]
        self.assertEqual(again, rows)

    def test_all_runs_found_games_and_lists_the_rest(self) -> None:
        dc = write(self.root / "DC/BOTPACK.U", json.dumps({"contents": {"vertex_meshes": ["Hero"]}})).parent
        cfg = write(self.root / "sources.json", json.dumps({
            "ut99dc": {"path": str(dc), "standalone": True, "profile": "ut99"},
            "ue5": {"skip": "owner: not in this test"},
        }))
        os.environ["STUB_GAME"] = str(self.game)
        self.addCleanup(os.environ.pop, "STUB_GAME")
        steam, sweep.STEAM_COMMON = sweep.STEAM_COMMON, self.root / "no-steam"
        self.addCleanup(setattr, sweep, "STEAM_COMMON", steam)
        common = ["--out", str(self.out), "--cli", str(self.stub), "--sources", str(cfg), "--timeout", "5"]
        self.sweep("all", "--list", *common)
        self.assertFalse(self.out.exists())
        self.sweep("all", *common)
        meta = json.loads((self.out / "sweep.json").read_text())
        self.assertEqual([(s["id"], s["game"]) for s in meta["sources"]], [("ut2004", "ut2004"), ("ut99dc", "ut99dc")])
        self.assertEqual({u["id"]: u["why"] for u in meta["untested"]},
                         {"ut2003": "no files found", "ue5": "owner: not in this test"})
        dc_result = json.loads((self.out / "results/ut99dc.json").read_text())
        self.assertTrue(dc_result["standalone"])
        self.assertIsNone(dc_result["game_root"])
        dc_batch = next(a for a in self.calls("batch") if a[1] == str(dc))
        self.assertEqual(dc_batch[-1], "env:no-game-search=1")
        self.assertEqual([a for a in dc_batch if a == "--search"], ["--search"])  # only its own folder
        pc_batch = next(a for a in self.calls("batch") if a[1] == str(self.game))
        self.assertEqual(pc_batch[-1], "env:no-game-search=")
        # a partial re-run keeps the other games' sources and "not tested" lines
        self.sweep("all", "--only", "ut99dc", "--resume", *common)
        again = json.loads((self.out / "sweep.json").read_text())
        self.assertEqual({s["id"] for s in again["sources"]}, {"ut2004", "ut99dc"})
        self.assertEqual(again["untested"], meta["untested"])
        self.sweep("report", str(self.out))
        md = (self.out / "MATRIX.md").read_text()
        self.assertIn("| UT99DC | - | 1/0/0/0 |", md)
        self.assertIn("| UE5 | owner: not in this test |", md)

    def test_loose_console_files_and_a_root_without_packages(self) -> None:
        disc = self.root / "Disc"
        for name in ("dm-one.lin", "dm-broken.lin", "entry.lin", "LOGO.PVR", "VOICE/HI.ADX", "notes.dat"):
            write(disc / name, "x")
        self.sweep("run", str(disc), "--out", str(self.out), "--cli", str(self.stub), "--standalone", "--profile", "ut99",
                   "--timeout", "5", "--game", "ut99ps2")
        rows = [json.loads(l) for l in (self.out / "ledger/Disc.jsonl").read_text().splitlines()]
        got = {(r["class"], r["package"]): r["status"] for r in rows}
        self.assertEqual(got, {("map", "dm-one.lin"): "pass", ("map", "dm-broken.lin"): "fail", ("map", "entry.lin"): "skipped",
                               ("texture", "LOGO.PVR"): "pass", ("sound", "VOICE/HI.ADX"): "pass"})
        r = json.loads((self.out / "results/Disc.json").read_text())
        ev = sweep.evaluate(r)  # "no Unreal packages found" is not a failure; the broken stream is
        self.assertEqual([c for c, _, _ in ev["fails"]], ["loose-map"])
        self.assertTrue(Path(next(x["render"] for x in rows if x["package"] == "dm-one.lin")).exists())

    def test_archive_source_with_backslashes_and_nested_umod(self) -> None:
        arc = self.root / "dl/Cool Mod.zip"
        arc.parent.mkdir()
        with zipfile.ZipFile(arc, "w") as z:
            z.writestr("Maps\\DM-Zip.ut2", json.dumps({"contents": {"maps": ["myLevel"]}}))
            z.writestr("Extra/Pack.umod", "umod bytes")
        self.sweep("run", str(arc), "--out", str(self.out), "--cli", str(self.stub),
                   "--game-root", str(self.game), "--no-render")
        r = json.loads((self.out / "results/Cool-Mod.json").read_text())
        self.assertEqual(r["kind"], "archive")
        ext = self.out / "extracted/Cool-Mod"
        self.assertTrue((ext / "Maps/DM-Zip.ut2").is_file())
        self.assertTrue((ext / "Extra/Pack.umod.x/Textures/FromUmod.utx").is_file())
        paths = {p["path"] for p in r["packages"]}
        self.assertEqual(paths, {"Maps/DM-Zip.ut2", "Extra/Pack.umod.x/Textures/FromUmod.utx"})


class HelperTests(unittest.TestCase):
    def test_overlay_mod_wins_and_clash_keeps_original(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            t = Path(tmp)
            game = make_game(t / "game")
            mod = t / "mod"
            a = write(mod / "Textures/stock.utx")  # case-insensitive override of Stock.utx
            b = write(mod / "sub/Textures/Stock.utx")  # second mod file, same name
            m = write(mod / "Maps/DM-New.ut2")
            ov = sweep.build_overlay(t / "ov", game, [mod], sweep.UE2_FOLDERS)
            self.assertEqual(os.readlink(t / "ov/Textures/stock.utx"), str(a))
            self.assertFalse(os.path.lexists(t / "ov/Textures/Stock.utx"))
            self.assertEqual(ov["clashes"], [str(b)])
            self.assertEqual(ov["overrides"], ["Textures/Stock.utx"])
            self.assertEqual(os.readlink(t / "ov/Textures/Other.utx"), str(game / "Textures/Other.utx"))
            self.assertTrue((t / "ov/Maps/DM-Stock.ut2").exists())  # stock lowercase maps merged in
            self.assertEqual(ov["where"][str(m)], str(t / "ov/Maps/DM-New.ut2"))
            self.assertTrue((t / "ov/Animations").is_symlink())  # untouched stock folder linked whole

    def test_fix_backslashes(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            t = Path(tmp)
            write(t / "System\\Mod.u", "x")
            write(t / "..\\evil.u", "x")
            sweep.fix_backslashes(t)
            self.assertTrue((t / "System/Mod.u").is_file())
            self.assertTrue((t / "evil.u").is_file())

    def test_wav_problem(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            t = Path(tmp)

            def wav(name: str, frames: int, fmt_tag: int = 1) -> Path:
                data = b"\0" * frames
                fmt = struct.pack("<HHIIHH", fmt_tag, 1, 22050, 22050, 1, 8)
                body = b"WAVE" + b"fmt " + struct.pack("<I", 16) + fmt + b"data" + struct.pack("<I", len(data)) + data
                return _bytes(t / name, b"RIFF" + struct.pack("<I", len(body)) + body)

            self.assertIsNone(sweep.wav_problem(wav("ok.wav", 10)))
            self.assertIsNone(sweep.wav_problem(wav("adpcm.wav", 10, fmt_tag=2)))
            self.assertEqual(sweep.wav_problem(wav("empty.wav", 0)), "empty")
            self.assertTrue(sweep.wav_problem(_bytes(t / "x.wav", b"OggS....")).startswith("unreadable"))

    def test_wav_note_and_texture_note(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            t = Path(tmp)

            def wav(name: str, data: bytes) -> Path:
                fmt = struct.pack("<HHIIHH", 1, 1, 22050, 44100, 2, 16)
                body = b"WAVE" + b"fmt " + struct.pack("<I", 16) + fmt + b"data" + struct.pack("<I", len(data)) + data
                return _bytes(t / name, b"RIFF" + struct.pack("<I", len(body)) + body)

            self.assertEqual(sweep.wav_note(wav("silent.wav", b"\x05\0" * 4000)), "silent")
            self.assertEqual(sweep.wav_note(wav("short.wav", b"\x01\0\x09\0" * 10)), "short")
            self.assertIsNone(sweep.wav_note(wav("ok.wav", b"\x01\0\x09\0" * 2000)))
            self.assertEqual(sweep.sound_problem(_bytes(t / "a.ogg", b"nope")), "unreadable: not an Ogg file")
            self.assertEqual(sweep.sound_problem(_bytes(t / "b.it", b"")), "empty")
            if sweep.HAS_PIL:
                sweep.Image.new("RGBA", (4, 4), (9, 9, 9, 0)).save(t / "clear.png")
                sweep.Image.new("RGBA", (4, 4), (9, 9, 9, 255)).save(t / "flat.png")
                self.assertEqual(sweep.texture_note(t / "clear.png"), "transparent")
                self.assertEqual(sweep.texture_note(t / "flat.png"), "solid")

    def test_gltf_check(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            t = Path(tmp)
            g = {"accessors": [{"count": 3, "min": [0, 0, 0], "max": [1, 1, 1]}, {"count": 6}, {"count": 5, "max": [4.0]},
                               {"count": 0, "max": [0.0]}],
                 "meshes": [{"primitives": [{"attributes": {"POSITION": 0}, "indices": 1}]}],
                 "animations": [{"name": "Morph", "samplers": [{"input": 2}], "channels": [{"target": {"path": "weights"}}]},
                                {"name": "Run", "samplers": [{"input": 2}], "channels": [{"target": {"path": "rotation"}}]},
                                {"name": "Dead", "samplers": [{"input": 3}], "channels": [{"target": {"path": "rotation"}}]}]}
            write(t / "a/a.gltf", json.dumps(g))
            write(t / "a/closure.json", json.dumps({"manifest": {"entries": [
                {"source_class": "Texture", "source_name": "A", "status": "unresolved"},
                {"source_class": "Texture", "source_name": "A", "status": "resolved"},
                {"source_class": "Texture", "source_name": "B", "status": "unresolved"}]}}))
            self.assertEqual(sweep.gltf_check(t / "a/a.gltf"), {
                "triangles": 2, "anims": 3, "bad_anims": 1, "bad_anim_names": ["Dead"], "pose": ["Run", 2.0],
                "unresolved_textures": 1})
            g["accessors"][0]["max"] = [1, None, 1]
            write(t / "b.gltf", json.dumps(g))
            self.assertEqual(sweep.gltf_check(t / "b.gltf")["problem"], "bounds are not numbers")
            g["accessors"][0]["max"] = [1, 5e6, 1]
            write(t / "c.gltf", json.dumps(g))
            self.assertIn("huge", sweep.gltf_check(t / "c.gltf")["problem"])
            self.assertIn("unreadable", sweep.gltf_check(t / "missing.gltf")["problem"])

    def test_extract_gdrom(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            t = Path(tmp)

            def record(name: bytes, lba: int, size: int, is_dir: bool = False) -> bytes:
                rec = bytearray(33 + len(name) + (1 - len(name) % 2))
                rec[0], rec[32] = len(rec), len(name)
                struct.pack_into("<I", rec, 2, lba)
                struct.pack_into("<I", rec, 10, size)
                rec[25] = 2 if is_dir else 0
                rec[33:33 + len(name)] = name
                return bytes(rec)

            base = 45000  # the image is one data track that starts the high-density area
            sectors = {16: bytearray(2048)}
            sectors[16][1:6] = b"CD001"
            sectors[16][156:190] = record(b"\x00", base + 20, 2048, True)
            sectors[20] = record(b"\x00", base + 20, 2048, True) + record(b"\x01", base + 20, 2048, True) \
                + record(b"BOTPACK.U;1", base + 21, 5) + record(b"MAPS", base + 22, 2048, True)
            sectors[21] = b"hello"
            sectors[22] = record(b"\x00", base + 22, 2048, True) + record(b"\x01", base + 20, 2048, True) \
                + record(b"DM_DC.UNR;1", base + 23, 2500)
            sectors[23], sectors[24] = b"A" * 2048, b"B" * 452
            raw = b"".join(b"\0" * 16 + bytes(sectors.get(i, b"")).ljust(2048, b"\0") + b"\0" * 288 for i in range(25))
            _bytes(t / "disc (Track 03).bin", raw)
            cue = write(t / "disc.cue", 'REM SINGLE-DENSITY AREA\nFILE "disc (Track 01).bin" BINARY\n  TRACK 01 MODE1/2352\n'
                        '    INDEX 01 00:00:00\nREM HIGH-DENSITY AREA\nFILE "disc (Track 03).bin" BINARY\n'
                        '  TRACK 03 MODE1/2352\n    INDEX 01 00:00:00\n')
            self.assertIsNone(sweep.extract_gdrom(cue, t / "out"))
            self.assertEqual((t / "out/BOTPACK.U").read_bytes(), b"hello")
            self.assertEqual((t / "out/MAPS/DM_DC.UNR").read_bytes(), b"A" * 2048 + b"B" * 452)
            self.assertIn("not a GD-ROM", sweep.extract_gdrom(write(t / "cd.cue", 'FILE "x.bin" BINARY\n'), t / "o2"))

    def test_signature_groups_paths_names_and_numbers(self) -> None:
        a = sweep.signature("Error: /a/b/Foo.utx: export 12 'Rock' implausible count 99")
        b = sweep.signature("Error: /c/Bar.usx: export 7 'Wall' implausible count 3")
        self.assertEqual(a, b)
        self.assertEqual(a, "<path>: export <n> <name> implausible count <n>")

    def test_cause_masks_the_assets_own_name(self) -> None:
        a = sweep.cause({"object": "interior42", "package": "Sounds/IndoorAmbience.uax",
                         "reason": "convert: invalid data at offset 70: Sound interior42: no audio payload found"})
        b = sweep.cause({"object": "door8", "package": "Sounds/Other.uax",
                         "reason": "convert: invalid data at offset 9: Sound door8: no audio payload found"})
        self.assertEqual(a, b)
        c = sweep.cause({"object": "Rock.uasset", "package": "Game/Meshes/Rock.uasset",
                         "reason": "failed: failed to read StaticMesh Rock from /p/Rock.uasset: unsupported: no LOD"})
        self.assertEqual(c, "failed: failed to read StaticMesh <name> from <path>: unsupported: no LOD")
        long = "no audio payload found (" + "x" * 150 + "); streamed data is not supported"
        d = [sweep.cause({"object": n, "package": "S.uax", "reason": ("convert: invalid data: Sound " + n + ": " + long)[-200:]})
             for n in ("hit", "a_much_longer_sound_name")]
        self.assertEqual(d[0], d[1])
        self.assertTrue(d[0].endswith("streamed data is not supported"))

    def test_assign_ids_are_unique_and_stable(self) -> None:
        pairs = sweep.assign_ids([Path("/x/Mod"), Path("/y/Mod"), Path("/z/Pack.zip")], {"/y/Mod": "Mod-old"})
        self.assertEqual([sid for _, sid in pairs], ["Mod", "Mod-old", "Pack"])

    def test_saved_empty_texture_notes_are_skipped_and_empty_u_maps_are_warns(self) -> None:
        info = {"id": "u2", "game": "unreal2", "kind": "install"}
        pkgs = [{
            "path": "System/U2.u",
            "status": "converted",
            "notes": ["texture sp1_A00 is saved empty in the package (nothing to convert)."],
            "contents": {"textures": ["sp1_A00"]},
        }]
        lists = {"System/U2.u": {"assets": {"Texture": ["sp1_A00"]}, "other": {}}}
        rows = sweep.build_ledger(info, pkgs, lists, [], {}, [], {}, {}, [])
        self.assertEqual(len(rows), 1)
        self.assertEqual(rows[0]["status"], "skipped")
        self.assertIn("saved empty", rows[0]["reason"])

        judged = sweep.evaluate({
            "finished": "2026-12-08",
            "packages": [{"path": "System/ParticleRes/ArakBossFX.u", "status": "ok", "notes": []}],
            "renders": [
                {
                    "package": "System/ParticleRes/ArakBossFX.u",
                    "kind": "map",
                    "asset": None,
                    "error": "Error: ArakBossFX has no geometry (0 triangles), so there is nothing to render",
                },
                {
                    "package": "System/ParticleRes/ArakBossFX.u",
                    "kind": "map-inside",
                    "asset": None,
                    "error": "Error: ArakBossFX has no geometry (0 triangles), so there is nothing to render",
                },
            ],
        })
        self.assertEqual(judged["verdict"], "PASS (warnings)")
        self.assertEqual(judged["fails"], [])
        self.assertTrue(any("0 triangles" in w for w in judged["warns"]))

        # Non-ParticleRes .u maps with 0 triangles must still fail so broken BSP isn't hidden.
        non_particle = sweep.evaluate({
            "finished": "2026-12-08",
            "packages": [{"path": "System/SomeOther.u", "status": "ok", "notes": []}],
            "renders": [{
                "package": "System/SomeOther.u",
                "kind": "map",
                "asset": None,
                "error": "Error: SomeOther has no geometry (0 triangles), so there is nothing to render",
            }],
        })
        self.assertEqual(non_particle["verdict"], "FAIL")
        self.assertEqual(len(non_particle["fails"]), 1)


def _bytes(p: Path, data: bytes) -> Path:
    p.write_bytes(data)
    return p


if __name__ == "__main__":
    unittest.main()
