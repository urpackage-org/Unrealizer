#!/usr/bin/env python3
"""Port a whole game's character roster to UT2004 in one command.

  python3 scripts/port_roster.py unreal2 --out <dir> [--only U2MarineHawkSB,...] [--ut2004 <sandbox> --compile]

For each character the roster names its source file and variant, animation
set and the game's own ragdoll; the voice, sounds and effect code come from
the release pack's classes (`port_voice_spec.py`), keyed by the pack's
`xplayers*.upl` record. Writes `<out>/specs/<Name>.json`, one
`port-ut2004` output per character (or, with `--ut2004 DIR --compile`,
straight into a UT2004 sandbox) and `<out>/roster_report.json` with each
port's result and Unrealizer's notes. Never writes into the source games.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import port_voice_spec as pvs  # noqa: E402

HOME = Path.home()
U2_GAME = HOME / ".local/share/Steam/steamapps/common/Unreal II The Awakening"
U2_CHARS = U2_GAME / "Meshes/Characters"
U2_XMP = pvs.ARCHIVE / "projects/UNREAL/UNREAL2SE/U2XMP"
U2_PACK = HOME / "Projects/U2 Characters for UT2004"
U2_UPL = U2_PACK / "work/05_package/dist/System/xplayersU2Chars.upl"

ARMOR, HEAVY, FEM, SKAARJ = (f"Biped/{a}.gem" for a in ("ArmorAnims", "HeavyArmorAnims", "MercFemAnims", "SkaarjAnims"))
PLAYER_RAG = ("Player/PlayerRagdoll.gem", "PlayerRagdoll")
FEM_RAG = ("MercFemLight/MercFemLightRagdoll.gem", "MercFemLightRagdoll")


def u2(pack: str, src: str, asset: str | None, anims: str | None, rag: tuple[str, str] | None,
       donor: str | None = None) -> dict:
    """`donor`: the biped agent --golem-bake borrows movement and combat from."""
    return {"pack": pack, "source": src, "asset": asset, "anims": anims, "ragdoll": rag, "donor": donor}


# Port name -> what makes it. `pack` is the U2 pack character whose voice,
# sounds and effects the port takes. Ragdolls: U2's own where it shipped one
# (Izanagi, Merc Fem, Skaarj), else the player's (women: the light Merc Fem's).
UNREAL2: dict[str, dict] = {
    **{f"U2Marine{n}SB": u2(f"Marine{n}", "MarineLight/MarineLightBody.gem", f"MarineLight_{n}Default", ARMOR, PLAYER_RAG)
       for n in ("Butch", "Hawk", "Hurst", "Kovacs", "ORiley", "Razzrezz", "Rhinehart", "Ricardo")},
    "U2MarineMediumSB": u2("MarineMedium", "MarineMedium/MarineMediumBody.gem", "MarineMedium_Default", ARMOR, PLAYER_RAG),
    "U2MarineHeavySB": u2("MarineHeavy", "MarineHeavy/MarineHeavyBody.gem", "MarineHeavy_Default", HEAVY, PLAYER_RAG),
    "U2MercJapLightSB": u2("MercJapLight", "MercJapLight/MercJapLightBody.gem", None, ARMOR,
                           ("MercJapLight/MercJapLightRagdoll.gem", "MercJapLightRagdoll")),
    "U2MercJapMediumSB": u2("MercJapMediumBeard", "MercJapMedium/MercJapMediumBody.gem", "MercJapMedium_HeadDefault#CaucasianBeard", ARMOR,
                            ("MercJapMedium/MercJapMediumRagdoll.gem", "MercJapMediumRagdoll")),
    "U2MercJapHeavySB": u2("MercJapHeavy", "MercJapHeavy/MercJapHeavyBody.gem", "MercJapHeavy_Default", HEAVY,
                           ("MercJapHeavy/MercJapHeavyRagdoll.gem", "MercJapHeavyRagdoll")),
    "U2MercFemLightSB": u2("MercFemLight", "MercFemLight/MercFemLightBody.gem", "MercFemLight_HeadDefault_New#Hair", FEM, FEM_RAG),
    "U2MercFemMediumSB": u2("MercFemMedium", "MercFemMedium/MercFemMediumBody.gem", "MercFemMedium_Default", FEM,
                            ("MercFemMedium/MercFemMediumRagdoll.gem", "MercFemMediumRagdoll")),
    "U2MercFemHeavySB": u2("MercFemHeavy", "MercFemHeavy/MercFemHeavyBody.gem", "MercFemHeavy_Default", HEAVY,
                           ("MercJapHeavy/MercJapHeavyRagdoll.gem", "MercJapHeavyRagdoll")),
    **{f"U2Skaarj{n}SB": u2(f"Skaarj{n}", f"Skaarj{n}/Skaarj{n}.gem", None, SKAARJ,
                            (f"Skaarj{n}/Skaarj{n}.gem", f"Skaarj{n}Ragdoll"))
       for n in ("Light", "Medium", "Heavy")},
    "U2ColonistFemaleSB": u2("ColonistFemale", "Colonists/ColonistFemale.gem", "ColonistFemale", ARMOR, FEM_RAG),
    "U2ColonistMaleSB": u2("ColonistMale", "Colonists/ColonistMale.gem", "ColonistMale", ARMOR, PLAYER_RAG),
    # Story characters whose skeleton bind poses/scales differ from the shared
    # Armor/MercFem biped templates keep their own native .gem clips (anims=None)
    # and retarget missing UT2004 slots in world space from stock UT2004.
    "U2AidaSB": u2("Aida", "Aida/Aida.gem", "Aida", None, FEM_RAG, donor="MercFem"),
    "U2IsaakSB": u2("Isaak", "Isaak/Isaak.gem", "Isaak", None, PLAYER_RAG, donor="Armor"),
    # Not the human biped: Tosc is a boss with his own walks, attacks, hits and
    # death, Kai and Neban have walks of their own, and Neban's bones match no
    # shared agent. --golem-bake skips them (see AGENTLESS) until their own
    # clips are mapped; another family's moves are not what Unreal II shows.
    "U2KaiSB": u2("Kai", "Kai/KaiClothed.gem", "KaiClothed", None, PLAYER_RAG),
    "U2NebanSB": u2("Neban", "Neban/Neban.gem", "Neban", None, PLAYER_RAG),
    "U2ToscSB": u2("Tosc", "Tosc/Tosc.gem", "Tosc", None, PLAYER_RAG),
    "U2DaltonSB": u2("Dalton", "Player/PlayerGame.gem", "PlayerGame", ARMOR, PLAYER_RAG),
    "U2DaltonAtlantisSB": u2("DaltonAtlantis", "Player/PlayerAtlantis.gem", "PlayerAtlantis", ARMOR, PLAYER_RAG, donor="Armor"),
    "U2DrMeyerSB": u2("DrMeyer", "Colonists/ColonistMale.gem", "ScientistMaleMeyer", ARMOR, PLAYER_RAG),
    "U2HawkinsSB": u2("Hawkins", "SectorCommander/SectorCommander.gem", "SectorCommander", None, PLAYER_RAG, donor="Armor"),
    # U2XMP (Special Edition) classes: UT2004-style meshes with their own
    # animations; A is the blue team's model, B the red's.
    **{f"U2{c}{t}SB": {"pack": f"{c}{t}", "xmp": f"Animations/{c}.ukx", "asset": f"{c}{t}",
                       "ragdoll": (pvs.STOCK_KA, "Male2")}
       for c in ("Ranger", "Tech", "Gunner") for t in "AB"},
}

ROSTERS = {"unreal2": UNREAL2}
# Golem characters no shared movement agent fits.
AGENTLESS = {"U2KaiSB", "U2NebanSB", "U2ToscSB"}


def pack_records(upl: Path) -> dict[str, dict[str, str]]:
    """The pack's player records by mesh name (`U2Chars_X.<Mesh>`)."""
    out = {}
    for line in upl.read_bytes().decode("latin-1").splitlines():
        m = re.search(r"Mesh=\w+\.(\w+)", line)
        if m:
            out[m.group(1)] = dict(re.findall(r"(\w+)=([^,)]*)", line), _line=line)
    return out


def register_u2(port: str, c: dict, rec: dict[str, str]) -> None:
    """Teach port_voice_spec this port: voice, sound group, effects, ragdoll."""
    voice = rec["Voice"].strip('"').split(".")[-1]  # U2Voice_M21Marine
    vpath = pvs.U2 / f"{voice}.uc"
    source = pvs.strip_comments(vpath.read_text(errors="replace"))
    parent = re.search(r"\bclass\s+\w+\s+extends\s+([\w.]+)", source, re.I)
    base = parent.group(1) if parent else "xVoicePack"
    if "." not in base:
        base = f"XGame.{base}"
    species = rec["species"].split(".")[-1]  # SpeciesU2_M21Marine
    sg = pvs.U2 / f"U2SG_{voice.removeprefix('U2Voice_')}.uc"
    if not sg.exists():
        sg = pvs.U2 / f"U2SG_{species.removeprefix('SpeciesU2_')}.uc"
    pvs.PORTS[port] = (vpath, ("uc", sg), base, f"U2 pack {c['pack']}'s voice")
    pvs.FX[port] = (species, [("U2CharFX", pvs.U2), ("U2GoreFX", pvs.U2_GORE)], rec["Mesh"])
    if c["ragdoll"]:
        source, asset = c["ragdoll"]
        path = Path(source)
        if not path.is_absolute():
            path = U2_CHARS / path
        pvs.RAGDOLLS[port] = (path, asset, [])
    else:
        pvs.RAGDOLLS.pop(port, None)


def release_record(upl: Path, rec: dict[str, str]) -> None:
    """Restore the release pack's menu fields, race and bot availability."""
    line = upl.read_text(encoding="latin-1")
    name = re.search(r'DefaultName=("[^"]*")', rec["_line"]).group(1)
    text = re.search(r'Text="([^"]*)"', rec["_line"])
    line = re.sub(r'DefaultName="[^"]*"', f"DefaultName={name}", line)
    if rec.get("Portrait"):
        line = re.sub(r"Portrait=[^,)]*", f'Portrait={rec["Portrait"]}', line)
    # Read complete quoted values so commas in the bio don't start new fields.
    fields = {k.lower(): v for k, v in re.findall(r'[(,]\s*(\w+)\s*=\s*("[^"]*"|[^,)]*)', rec["_line"])}
    for key, value in (("Race", fields.get("race")), ("BotUse", fields.get("botuse", "3"))):
        if value is None:
            continue  # Keep the writer's species-based race.
        field = f"{key}={value}"
        line, count = re.subn(rf'(?<=[(,]){key}=("[^"]*"|[^,)]*)', lambda _: field, line, flags=re.I)
        if not count:
            line = line.replace("Player=(", f"Player=({field},", 1)
    if text and "Text=" not in line:
        line = line.replace(",Menu=", f',Text="{text.group(1)}",Menu=', 1)
    upl.write_text(line, encoding="latin-1")


PORTCHECK_HEADER = 'name = "Unrealizer ports in '


def write_portcheck_config(path: Path, sandbox: Path, report: dict[str, dict]) -> None:
    """A portcheck pack config for the sandbox, each port pinned to the stock
    mesh Unrealizer fitted it to (without a pin portcheck guesses one by rig,
    e.g. Bot.BotA for a non-Biped skeleton, and grades against the wrong body)."""
    # An earlier staged-only run can leave "ok" ports that were never built.
    ok = sorted(e.get("package", n) for n, e in report.items()
                if e.get("ok") and (sandbox / "System" / f"{e.get('package', n)}.u").is_file())
    base = {e.get("package", n): e.get("stock_baseline") for n, e in report.items()}
    lines = [
        f'{PORTCHECK_HEADER}{sandbox.name}"',
        f'search = [{json.dumps(str(sandbox / "System"))}, {json.dumps(str(sandbox / "KarmaData"))}]',
        "upl = [" + ",".join(json.dumps(str(sandbox / "System" / f"{n}.upl")) for n in ok) + "]",
        # Voices and effort sounds are embedded in each port's .u.
        "sounds = [" + ",".join(json.dumps(str(sandbox / "System" / f"{n}.u")) for n in ok) + "]",
        "",
        "[reference]",
    ]
    lines += [f'"{n}.{n}Mesh" = "{base[n]}"' for n in ok if base.get(n)]
    path.write_text("\n".join(lines) + "\n")


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("roster", choices=sorted(ROSTERS))
    ap.add_argument("--out", type=Path, required=True)
    ap.add_argument("--only", default="", help="comma-separated port names")
    ap.add_argument("--bin", type=Path, default=HERE.parent / "target/release/unrealizer")
    ap.add_argument("--ut2004", type=Path, help="UT2004 reference folder and destination when using --compile")
    ap.add_argument("--compile", action="store_true", help="with --ut2004: build the .u packages there")
    ap.add_argument("--release", action="store_true",
                    help="release names: no SB suffix; the pack's display name, portrait and description")
    ap.add_argument("--golem-bake", action="store_true",
                    help="bake Unreal II's own agent actions and the U2AnimRuntime rules (Golem characters only)")
    ap.add_argument("--no-voice", action="store_true", help="skip voice, sounds and effects (quick animation tests)")
    ap.add_argument("--install", type=Path, default=pvs.LIVE, help="UT2004 install to read stock sounds from")
    a = ap.parse_args()
    # The CLI writes to the UT2004 folder only when compiling.
    install = a.ut2004 if a.compile else None
    roster = ROSTERS[a.roster]
    only = {n for n in a.only.split(",") if n}
    recs = pack_records(U2_UPL)
    specs = a.out / "specs"
    specs.mkdir(parents=True, exist_ok=True)
    rpath = a.out / "roster_report.json"
    report: dict[str, dict] = json.loads(rpath.read_text()) if only and rpath.exists() else {}
    ran = []
    for port, c in roster.items():
        if only and port not in only:
            continue
        if a.golem_bake and "xmp" in c:
            print(f"{port:22s} skip XMP mesh has no Golem agent")
            continue
        if a.golem_bake and port in AGENTLESS:
            print(f"{port:22s} skip no Golem agent fits this body")
            continue
        rec = recs.get(c["pack"]) or recs.get(c["pack"].removesuffix("Beard"))
        # Release builds drop the sandbox `SB` suffix from package names.
        name = port.removesuffix("SB") if a.release else port
        entry: dict = {"package": name, "source": c.get("source") or c["xmp"], "asset": c["asset"], "pack": c["pack"]}
        if "xmp" in c:
            cmd = [str(a.bin), "--json", "port-ut2004", str(U2_XMP / c["xmp"]),
                   "--skins", str(U2_XMP / "Textures/CharactersT.utx"), "--name", name,
                   # Owner 2026-12-12: Unreal II's own clips for this whole pack.
                   "--keep-source-clips"]
        else:
            cmd = [str(a.bin), "--json", "port-ut2004", str(U2_CHARS / c["source"]), "--from", "unreal2",
                   "--skins", str(U2_GAME / "textures/GlmCharactersT.utx"), "--name", name]
            if c["anims"]:
                cmd += ["--anim-pkg", str(U2_CHARS / c["anims"])]
        if c["asset"]:
            cmd += ["--asset", c["asset"]]
        # U2 never gave its story characters team colours. The pack's derived
        # ones wash the whole body in the team hue; the owner wants Unreal
        # II's own look (2026-12-12), so those characters keep their stock
        # skin on every team. UNREALIZER_U2_DERIVED_TEAMS=1 brings them back.
        story = U2_PACK / "work/01b_derived/Story" / c["pack"]
        if story.is_dir() and os.environ.get("UNREALIZER_U2_DERIVED_TEAMS") == "1":
            cmd += ["--team-skins", str(story)]
        if a.golem_bake:
            cmd += ["--golem-bake", "--golem-rules-uc"]
            if c["donor"]:
                cmd += ["--golem-donor-agent", c["donor"]]
        if a.no_voice:
            entry["note"] = "stock voice (--no-voice)"
        elif rec:
            register_u2(name, c, rec)
            keep_ext = {"u2charsounds"} if a.release else None
            if keep_ext and a.ut2004:
                sounds_dir = a.ut2004 / "Sounds"
                if not any(p.stem.lower() == "u2charsounds" for p in sounds_dir.glob("*.uax")):
                    raise SystemExit(
                        f"error: --release requires Sounds/U2CharSounds.uax in {a.ut2004}"
                    )
            spec = pvs.build(name, a.install, keep_external=keep_ext)
            if c["ragdoll"] and "source" in c and spec.get("fx", {}).get("ragdoll_source"):
                spec["fx"]["ragdoll_source"]["skeleton"] = str(U2_CHARS / c["source"])
            (specs / f"{name}.json").write_text(json.dumps(spec, indent=1))
            cmd += ["--voice", str(specs / f"{name}.json")]
            entry["missing_sounds"] = len(spec["source"].get("missing", []))
        else:
            entry["note"] = f"no {c['pack']} record in the pack's .upl: stock voice"
        stage = install or a.out / name
        if a.ut2004:
            cmd += ["--ut2004", str(a.ut2004)] + (["--compile"] if a.compile else [])
        previous_rules = None
        if a.golem_bake:
            # The port refuses to replace a rules class from an earlier run.
            # It checks the folder it stages into: the install when
            # compiling, else this port's own output folder.
            rules = stage / f"U2AnimRuntime/Classes/U2AnimRules_{name}Mesh.uc"
            # Never follow a linked folder out of the staging folder.
            if rules.parent.resolve().is_relative_to(stage.resolve()):
                if rules.is_symlink():
                    previous_rules = rules.readlink()
                elif rules.is_file():
                    previous_rules = rules.read_bytes()
                rules.unlink(missing_ok=True)
        if not install or a.golem_bake:  # Bake reports always need a folder of their own.
            cmd += ["-o", str(a.out / name)]
        ok = False
        try:
            r = subprocess.run(cmd, capture_output=True, text=True)
            ok = r.returncode == 0 and (not install or (install / "System" / f"{name}.u").exists())
        finally:
            if not ok and previous_rules is not None and not os.path.lexists(rules):
                if isinstance(previous_rules, Path):
                    rules.symlink_to(previous_rules)
                else:
                    rules.write_bytes(previous_rules)
        if os.environ.get("UNREALIZER_DEBUG_TURN"):
            sys.stderr.write(r.stderr)
        try:
            res = json.loads(r.stdout)
        except json.JSONDecodeError:
            # A Golem bake prints more than the report; the file has it.
            saved = stage / "port_report.json"
            res = json.loads(saved.read_text()) if r.returncode == 0 and saved.is_file() else {}
            if res.get("package_name") != name:
                res = {}
        entry["ok"] = ok
        if r.returncode == 0 and not ok:
            r = subprocess.CompletedProcess([], 1, "", "compile failed: see System/UCC.log")
        notes = res.get("notes", [])
        entry["stock_baseline"] = res.get("stock_baseline")
        if res:
            # Keep each port's own report; the sandbox's port_report.json
            # only holds the last one.
            (rpath.parent / "port_reports").mkdir(parents=True, exist_ok=True)
            (rpath.parent / "port_reports" / f"{name}.json").write_text(json.dumps(res, indent=1) + "\n")
        if a.release and entry["ok"] and rec:
            release_record(stage / "System" / f"{name}.upl", rec)
        entry["warnings"] = [n for n in notes if n.lower().startswith("warning")]
        entry["ragdoll"] = next((n for n in notes if n.startswith("ragdoll ")), None)
        if not entry["ok"]:
            entry["error"] = (r.stderr or r.stdout).strip()[-400:]
        report[port] = entry
        ran.append(entry)
        flag = "ok  " if entry["ok"] and not entry["warnings"] else ("WARN" if entry["ok"] else "FAIL")
        print(f"{port:22s} {flag} {entry.get('error', '; '.join(entry['warnings']))[:150]}")
    rpath.write_text(json.dumps(report, indent=1) + "\n")
    if install:
        write_portcheck_config(rpath.parent / "portcheck.toml", install, report)
    else:
        # Drop a config left by an earlier --compile run; it would be stale.
        # Only remove one this script wrote; a hand-made config stays.
        old = rpath.parent / "portcheck.toml"
        if old.is_file() and old.read_text(errors="replace").startswith(PORTCHECK_HEADER):
            old.unlink()
        # portcheck reads the compiled System/<name>.u and .upl from the
        # folder it searches; a staged-only run has no .u, and a.ut2004 is
        # just the reference install.
        print("portcheck.toml not written: needs a compiled install (rerun with --compile)")
    good = sum(e["ok"] for e in ran)
    print(f"DONE: {good} of {len(ran)} ported -> {install or a.out}")
    return 0 if good == len(ran) else 1


if __name__ == "__main__":
    sys.exit(main())
