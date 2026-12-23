#!/usr/bin/env python3
"""Write voice specs (`port-ut2004 --voice`) from a character pack's own voice classes.

  python3 scripts/port_voice_spec.py --out <dir> [--ut2004 <install>]          # every lineup port
  python3 scripts/port_voice_spec.py --out <dir> --only UT3KrallSB

Each spec takes a port's voice from the source game's own sounds, as the
release packs already mapped them: the pack's xVoicePack class (taunts,
orders, acks) and its xPawnSoundGroup class (pain, death, jump, landing...).
Sounds in the pack's sound packages are listed as `package` + `object`, so
Unrealizer copies them into the port's own package and levels them to stock
UT2004 loudness; stock UT2004 sounds the pack points at stay as references.

Read-only on the packs and the install.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
from pathlib import Path

HOME = Path.home()
LIVE = HOME / ".local/share/Steam/steamapps/common/Unreal Tournament 2004"
UT99 = HOME / "Projects/UT99 Characters for UT2004/work/04_voices"
UT3 = HOME / "Projects/UT3 Characters for UT2004/work"
UC2 = HOME / "Projects/UC2 Characters for UT2004/work/04_script/Classes"
U2 = HOME / "Projects/U2 Characters for UT2004/work/04_audio/U2CharFX/Classes"
UC1 = HOME / "Projects/UC1 Characters for UT2004/src/UC1Chars/Classes"

# Sound packages that belong to the packs (copied into the port); any other
# package is stock UT2004 and stays a reference.
PACK_SOUND_PKGS = {
    "ut99chars_voicesfx", "ut3voicesfx", "ut3effortsfx", "uc2voices", "a_character", "u2charsounds",
}

EFFORTS = ["Land", "CorpseLanded", "HitUnderWater", "Jump", "LandGrunt", "Gasp", "Drown",
           "BreatheAgain", "Dodge", "DoubleJump"]
ROLE = {"Land": "land", "CorpseLanded": "body", "HitUnderWater": "drown", "Jump": "jump",
        "LandGrunt": "land", "Gasp": "gasp", "Drown": "drown", "BreatheAgain": "gasp",
        "Dodge": "dodge", "DoubleJump": "jump", "Pain": "pain", "Death": "death"}

# port -> (voice class file or None, sound group source, voice_base, note)
PORTS = {
    "UT99SoldierSB": (UT99 / "classes/UT99Voice_MaleTwo.uc", ("ut99", "UT99SoundGroup_Male"), None, ""),
    "UT99PS2MaleSB": (UT99 / "classes/UT99Voice_MaleTwo.uc", ("ut99", "UT99SoundGroup_Male"), None, ""),
    "UT99SGirlSB": (UT99 / "classes/UT99Voice_FemaleTwo.uc", ("ut99", "UT99SoundGroup_Female"), None, ""),
    "UT99CommandoSB": (UT99 / "classes/UT99Voice_MaleOne.uc", ("ut99", "UT99SoundGroup_Male"), None, ""),
    "UT99FCommandoSB": (UT99 / "classes/UT99Voice_FemaleOne.uc", ("ut99", "UT99SoundGroup_Female"), None, ""),
    "UT99BossSB": (UT99 / "classes/UT99Voice_Boss.uc", ("ut99", "UT99SoundGroup_Boss"), None, ""),
    "XanBossSB": (UT99 / "classes/UT99Voice_Boss.uc", ("ut99", "UT99SoundGroup_Boss"), None,
                  "UT3 has no Xan voice set; Xan's own voice is the UT99 Boss"),
    "UT3KrallSB": (UT3 / "02_voices/UT3Voices/Classes/Voice_UT3_KrallScythe.uc",
                   ("uc", UT3 / "02_efforts/UT3Efforts/Classes/EffortKrallScythe.uc"), None, ""),
    "U2MarineSB": (U2 / "U2Voice_M21Marine.uc", ("uc", U2 / "U2SG_M21Marine.uc"), None,
                   "MarineMedium's voice (U2 pack has no MarineLight)"),
    "UC2LaurenSB": (UC2 / "Voice_UC2_Lauren.uc", ("uc", UC2 / "SoundGroup_UC2_Lauren.uc"), None, ""),
    "UC2RaidenSB": (UC2 / "Voice_UC2_Raiden.uc", ("uc", UC2 / "SoundGroup_UC2_Raiden.uc"), None, ""),
    "UC1FemSB": (None, ("uc", UC1 / "UC1EgyptFemaleSoundGroup.uc"), "XGame.MercFemaleVoice",
                 "UC1 kept the stock female merc voice; its pain/death set is UC1's (4 more lines than stock)"),
}

RANK = ["voice", "death", "pain", "jump", "dodge", "land", "gasp", "drown", "body"]

# Character effect code per port: the release pack's species class for that
# character (its Setup is where the pack wires footsteps, jump/landing
# particles, breath, gibs, spawn-in and body FX), the code packages it uses,
# and the pack mesh (string checks on it are pointed at the port mesh).
LIVE_UT2004 = HOME / ".local/share/Steam/steamapps/common/Unreal Tournament 2004"
UT99_BOTPACK = HOME / ".local/share/Steam/steamapps/common/Unreal Tournament/System/BotPack.u"
UC2_CLS = HOME / "Projects/UC2 Characters for UT2004/work/04_script/Classes"
UT3_EFF = UT3 / "02_efforts/UT3Efforts/Classes"
UT3_GORE = UT3 / "02_gore_fx/UT3GoreFX/Classes"
U2_GORE = HOME / "Projects/U2 Characters for UT2004/work/02_gore_fx/U2GoreFX/Classes"
FX = {
    "UC2LaurenSB": ("SPECIES_UC2_Lauren", [("UC2Chars", UC2_CLS)], "K_Female.Lauren_Female"),
    "UC2RaidenSB": ("SPECIES_UC2_Raiden", [("UC2Chars", UC2_CLS)], "K_Male.Raiden_Male"),
    "UT3KrallSB": ("SpeciesUT3Krall", [("UT3Efforts", UT3_EFF), ("UT3GoreFX", UT3_GORE)], "UT3Chars_Krall.Scythe_UT3"),
    "U2MarineSB": ("SpeciesU2_M21Marine", [("U2CharFX", U2), ("U2GoreFX", U2_GORE)], "U2Chars_Marine.MarineMedium"),
    "UC1FemSB": ("SPECIES_UC1Egypt", [("UC1Chars", UC1)], ""),
}
# UT99 pack species add only a gib group (and team-skin code, not effects).
UT99_GIBS = {"UT99SoldierSB": "Human", "UT99PS2MaleSB": "Human", "UT99SGirlSB": "Human",
             "UT99CommandoSB": "Human", "UT99FCommandoSB": "Human", "UT99BossSB": "Bot", "XanBossSB": "Bot"}

# Each port's own ragdoll: the source game's ragdoll asset (fitted to the port
# by Unrealizer) and the hair / cloth chains that should flop on death.
UC2_KA = HOME / "Projects/UC2 Characters for UT2004/unreal_championship_2_source/UC2004/KarmaData/RagDolls.ka"
# Archive of original game builds: set UNREALIZER_ARCHIVE, or link it at test-assets/archive.
ARCHIVE = Path(os.environ.get("UNREALIZER_ARCHIVE") or Path(__file__).resolve().parents[1] / "test-assets/archive")
UC1_KA_ARCHIVE = (ARCHIVE / "UNREAL/preservation-archive/12-console-and-os-ports/"
                      "ia-unreal-championship-xbox-redump/"
                      "Unreal Championship (USA, Europe) (En,Fr,De,Es,It) (Extracted Redump).7z")
UC1_KA = HOME / ".cache/unrealizer/uc1_karma/Human.ka"
STOCK_KA = HOME / ".local/share/Steam/steamapps/common/Unreal Tournament 2004/KarmaData/Human.ka"
PONYTAIL = ["Bip01 Ponytail1"]
U2_CHARS = HOME / ".local/share/Steam/steamapps/common/Unreal II The Awakening/Meshes/Characters"
UT3_CHARS = HOME / ".local/share/Steam/steamapps/common/Unreal Tournament 3/UTGame/CookedPC/Characters"
RAGDOLLS = {
    # UC2: its own RagDolls.ka; UC2 gives Raiden the male (Anubis) ragdoll,
    # which has no loincloth, so the loincloth chains are added.
    "UC2LaurenSB": (UC2_KA, "Lauren", []),
    "UC2RaidenSB": (UC2_KA, "Anubis", ["FrontLoin", "RearLoin"]),
    # UC1: its own Human.ka from the disc (UT2003-era shapes).
    "UC1FemSB": (UC1_KA, "Female2", PONYTAIL),
    # UT3: the PhysicsAsset of the skeleton the character uses (Krall's has
    # its cloth flaps; Xan uses the human male skeleton).
    "UT3KrallSB": (UT3_CHARS / "CH_AnimKrall.upk", "SK_CH_AnimKrall_Male01_Physics", []),
    "XanBossSB": (UT3_CHARS / "CH_AnimHuman.upk", "SK_CH_BaseMale_Physics", []),
    # Unreal II gave Marines no ragdoll; they share the player's skeleton
    # (same bones, ArmorAnims), so they get the player's Golem ragdoll.
    "U2MarineSB": (U2_CHARS / "Player/PlayerRagdoll.gem", "PlayerRagdoll", []),
    # UT99 had no ragdolls: UT2004's own human ragdoll, fitted, plus ponytails.
    "UT99SoldierSB": (STOCK_KA, "Male2", []),
    "UT99PS2MaleSB": (STOCK_KA, "Male2", []),
    "UT99CommandoSB": (STOCK_KA, "Male2", []),
    "UT99BossSB": (STOCK_KA, "Male2", []),
    "UT99SGirlSB": (STOCK_KA, "Female2", PONYTAIL),
    "UT99FCommandoSB": (STOCK_KA, "Female2", PONYTAIL),
}


def uc1_ka() -> Path:
    """UC1's Human.ka, extracted once from your own UC1 Xbox disc."""
    if not UC1_KA.is_file():
        UC1_KA.parent.mkdir(parents=True, exist_ok=True)
        subprocess.run(["7z", "e", "-y", f"-o{UC1_KA.parent}", str(UC1_KA_ARCHIVE), "*/Human.ka"],
                       check=True, capture_output=True)
    return UC1_KA


def ragdoll_source(port: str) -> dict | None:
    if port not in RAGDOLLS:
        return None
    ka, asset, chains = RAGDOLLS[port]
    if ka == UC1_KA:
        ka = uc1_ka()
    return {"ka": str(ka), "asset": asset, "chains": chains}


# Setup statements that are body/skin/pose wiring, not effects.
NOT_FX = re.compile(r"\brec\.|\bP\.(FireRootBone|RootBone|HeadBone|SpineBone\d|PrePivot)\b|PoseState|UTComp|PrepareSkins|"
                    r"RestoreRecord|TeamRecord|ApplyExtraSkins|\bSkins\[", re.I)
GATE = re.compile(r"string\(\s*\w+(?:\.\w+)?\.Mesh\s*\)|string\(\s*Mesh\s*\)", re.I)


def strip_comments(t: str) -> str:
    t = re.sub(r"/\*.*?\*/", "", t, flags=re.S)
    return re.sub(r"//[^\n]*", "", t)


def find_class(name: str, dirs: list[Path]) -> Path | None:
    name = name.split(".")[-1].lower()
    for d in dirs:
        for p in d.glob("*.uc"):
            if p.stem.lower() == name:
                return p
    return None


def functions(text: str) -> dict[str, tuple[str, str]]:
    """name(lower) -> (header, body) of every function in a class."""
    out = {}
    for m in re.finditer(r"((?:\w+\s+)*function\s+(?:\w+\s+)?(\w+)\s*\([^)]*\))\s*\{", text):
        i, depth = m.end(), 1
        while i < len(text) and depth:
            depth += {"{": 1, "}": -1}.get(text[i], 0)
            i += 1
        out[m.group(2).lower()] = (m.group(1), text[m.end():i - 1])
    return out


def statements(body: str) -> list[str]:
    out, cur, depth = [], "", 0
    for ch in body:
        cur += ch
        if ch == "{":
            depth += 1
        elif ch == "}":
            depth -= 1
            if depth == 0:
                out.append(cur.strip()); cur = ""
        elif ch == ";" and depth == 0:
            out.append(cur.strip()); cur = ""
    if cur.strip():
        out.append(cur.strip())
    merged: list[str] = []
    for st in out:
        if st and merged and re.match(r"else\b", st):
            merged[-1] += "\n" + st
        elif st:
            merged.append(st)
    return merged


def fx_spec(port: str) -> dict | None:
    if port in UT99_GIBS:
        # UT99 TournamentPlayer.FootStepping: one of Footstep1-3 at random on
        # any floor (BotPack.FemaleSounds stone02/04/05 for every player class).
        return {"packages": [{"name": "UT99Chars"}],
                "species_defaults": [f'GibGroup="UT99Chars.UT99GibGroup_{UT99_GIBS[port]}"'],
                "footsteps": ["UT99_stone02", "UT99_stone04", "UT99_stone05"],
                "note": "UT99 pack gib group; footsteps from UT99 TournamentPlayer (not in the pack)"}
    if port not in FX:
        return None
    leaf, pkgs, pack_mesh = FX[port]
    dirs = [d for _, d in pkgs]
    chain, name = [], leaf
    while (p := find_class(name, dirs)) is not None:
        t = strip_comments(p.read_text(errors="replace"))
        chain.insert(0, (p, t))
        m = re.search(r"class\s+\w+\s+extends\s+([\w.]+)", t, re.I)
        name = m.group(1) if m else ""
    funcs: dict[str, tuple[str, str]] = {}
    for _, t in chain:
        funcs.update(functions(t))
    setup, local_decls, defaults = [], [], {}
    for _, t in chain:
        f = functions(t).get("setup")
        if f:
            body = f[1]
            local_decls += re.findall(r"^\s*local\s+[^;]+;", body, re.M)
            body = re.sub(r"^\s*local\s+[^;]+;", "", body, flags=re.M)
            for st in statements(body):
                if re.search(r"super\.Setup|^return\b", st, re.I):
                    continue
                call = re.fullmatch(r"(?:class'\w+'\.static\.)?(\w+)\(\s*P\s*\);", st)
                if call and call.group(1).lower() in funcs and call.group(1).lower() != "setup":
                    setup += [x for x in statements(funcs[call.group(1).lower()][1])]
                else:
                    setup.append(st)
        m = re.search(r"defaultproperties\s*\{(.*)\}", t, re.S | re.I)
        for l in (m.group(1).splitlines() if m else []):
            if re.match(r"\s*GibGroup\s*=", l) and port != "UC1FemSB":  # Egypt gibs; UC1 mercs gib as stock
                defaults["GibGroup"] = l.strip()
    setup = [st for st in setup if not NOT_FX.search(st)]
    # A `local` written mid-function (UnrealScript wants them first).
    local_decls += [st for st in setup if re.match(r"\s*local\s", st)]
    setup = [st for st in setup if not re.match(r"\s*local\s", st)]
    text = "\n".join(setup)
    locals_kept = []
    for d in local_decls:
        m = re.match(r"\s*local\s+([\w.]+)\s+([^;]+);", d)
        if m:
            names = [n.strip() for n in m.group(2).split(",")]
            used = [n for n in names if re.search(rf"\b{re.escape(n)}\b", text)]
            if used:
                locals_kept.append(f"local {m.group(1)} {', '.join(used)};")
    # Classes the kept code reaches; copy the ones that check the pack mesh.
    classes = {p.stem.lower(): p for d in dirs for p in d.glob("*.uc")}
    seen, todo = set(), [w.lower() for w in re.findall(r"[A-Za-z_]\w*", text + " ".join(locals_kept))]
    while todo:
        w = todo.pop()
        if w in seen or w not in classes:
            continue
        seen.add(w)
        todo += [x.lower() for x in re.findall(r"[A-Za-z_]\w*", strip_comments(classes[w].read_text(errors="replace")))]
    copy, replace = [], []
    for w in sorted(seen):
        t = classes[w].read_text(errors="replace")
        if not GATE.search(strip_comments(t)):
            continue
        pkg = next(n for n, d in pkgs if classes[w].parent == d)
        copy.append({"file": str(classes[w]), "package": pkg})
        for m in re.finditer(r'Left\(\s*string\(\s*[\w.]*Mesh\s*\)\s*,\s*\d+\s*\)\s*~=\s*"([^"]*)"', t):
            replace.append([m.group(0), "true" if pack_mesh.lower().startswith(m.group(1).lower()) else "false"])
    if pack_mesh:
        replace.append([f'"{pack_mesh}"', '"%MESH%"'])
    return {"packages": [{"name": n} for n, _ in pkgs],
            "species_defaults": list(defaults.values()), "locals": locals_kept, "setup": setup,
            "copy": copy, "replace": replace, "ragdoll": pack_ragdoll(pack_mesh, leaf),
            "note": f"from {leaf} (release pack)"}


def pack_ragdoll(mesh: str, species: str) -> str | None:
    """`Ragdoll=` of the installed pack record using this mesh (or species)."""
    key = mesh or species
    for upl in sorted((LIVE_UT2004 / "System").glob("*.upl")):
        for line in upl.read_text(errors="replace").splitlines():
            if key and key.lower() in line.lower():
                m = re.search(r"Ragdoll=([\w.]+)", line, re.I)
                return m.group(1) if m else None
    return None


REF = re.compile(r"Sound'([^']+)'")


class Spec:
    def __init__(self, install: Path, keep_external: set[str] | None = None):
        self.install = install
        self.keep_external = {p.lower() for p in (keep_external or ())}
        self.sounds: dict[str, dict] = {}
        self.missing: list[str] = []

    def ref(self, full: str, role: str) -> str:
        """`@Name` for a pack sound (added to the spec), or the literal stock reference."""
        parts = full.split(".")
        pkg = parts[0]
        if pkg.lower() not in PACK_SOUND_PKGS:
            return f"Sound'{full}'"
        uax = next((p for p in (self.install / "Sounds").glob("*.uax") if p.stem.lower() == pkg.lower()), None)
        if uax is None:
            self.missing.append(full)
            return f"Sound'{full}'"
        if pkg.lower() in self.keep_external:
            return f"Sound'{full}'"
        key = re.sub(r"[^A-Za-z0-9_]", "_", parts[-1])
        prev = self.sounds.get(key)
        if prev and prev["object"] != ".".join(parts[1:]):
            key = re.sub(r"[^A-Za-z0-9_]", "_", "_".join(parts[1:]))
        # One sound used in two roles is filed (and levelled) under the stronger
        # one: a voice line beats a death, a death beats a pain, a pain beats a gasp.
        if not prev or RANK.index(role) < RANK.index(prev["role"]):
            self.sounds[key] = {"package": str(uax), "object": ".".join(parts[1:]), "role": role}
        return "@" + key


def defaults_block(text: str) -> list[str]:
    m = re.search(r"defaultproperties\s*\{(.*)\}", text, re.S | re.I)
    return [l.strip() for l in (m.group(1).splitlines() if m else []) if l.strip() and not l.strip().startswith("//")]


def voice_lines(spec: Spec, path: Path) -> list[str]:
    out = []
    for l in defaults_block(path.read_text(errors="replace")):
        if re.match(r"(VoicePackName|VoiceGender)\s*=", l, re.I):
            continue
        out.append(REF.sub(lambda m: spec.ref(m.group(1), "voice"), l))
    return out


def efforts_from_uc(path: Path) -> dict[str, list[str]]:
    """Effort sounds of an xPawnSoundGroup class: defaults, then GetSound's own picks."""
    text = path.read_text(errors="replace")
    arrays: dict[str, list[str]] = {}
    eff: dict[str, list[str]] = {}
    for l in defaults_block(text):
        m = re.match(r"(\w+)\((\d+)\)\s*=\s*Sound'([^']+)'", l)
        if not m:
            continue
        arr, idx, ref = m.group(1), int(m.group(2)), m.group(3)
        arrays.setdefault(arr.lower(), []).append(ref)
        if arr.lower() == "sounds" and idx < len(EFFORTS):
            eff[EFFORTS[idx]] = [ref]
    eff["Pain"] = arrays.get("painsounds", [])
    eff["Death"] = arrays.get("deathsounds", [])
    m = re.search(r"static\s+function\s+Sound\s+GetSound\s*\([^)]*\)\s*\{(.*?)\n\}", text, re.S | re.I)
    if m:
        picks: dict[str, list[str]] = {}
        labels: list[str] = []
        stmt = False
        for l in m.group(1).splitlines():
            one = re.search(r"==\s*EST_(\w+)\)\s*return\s+Sound'([^']+)'", l)
            if one:
                picks.setdefault(one.group(1), []).append(one.group(2))
                continue
            c = re.search(r"case\s+EST_(\w+)\s*:", l)
            if c:
                if stmt:
                    labels, stmt = [], False
                labels.append(c.group(1))
                continue
            refs = REF.findall(l)
            for a in re.findall(r"default\.(\w+)\[", l):
                refs += arrays.get(a.lower(), [])
            for lab in labels:
                for r in refs:
                    if r not in picks.setdefault(lab, []):
                        picks[lab].append(r)
            if re.search(r"\b(return|break)\b", l):
                stmt = True
        eff.update({k: v for k, v in picks.items() if v})
    return {k: v for k, v in eff.items() if v}


def efforts_ut99(group: str) -> dict[str, list[str]]:
    g = json.loads((UT99 / "voice_map.json").read_text())["sound_groups"][group]
    eff = {EFFORTS[int(k)]: [v] for k, v in g["sounds"].items() if int(k) < len(EFFORTS)}
    eff["Pain"] = g["pains"]
    eff["Death"] = g["deaths"]
    return eff


def build(name: str, install: Path, keep_external: set[str] | None = None) -> dict:
    vpath, (kind, src), base, note = PORTS[name]
    spec = Spec(install, keep_external=keep_external)
    voice = voice_lines(spec, vpath) if vpath else []
    raw = efforts_ut99(src) if kind == "ut99" else efforts_from_uc(src)
    def eref(r: str, role: str) -> str:
        x = spec.ref(r, role)
        return x[1:] if x.startswith("@") else x

    efforts = {k: [eref(r, ROLE[k]) for r in v] for k, v in raw.items()}
    vname, gender = None, None
    if vpath:
        t = vpath.read_text(errors="replace")
        vname = (re.search(r'VoicePackName="([^"]*)"', t) or [None, None])[1]
        # An explicit VoiceGender wins; only without one, infer from the base class.
        explicit = re.search(r"\bVoiceGender\s*=\s*VG_(Male|Female)\b", strip_comments(re.sub(r"/\*.*?\*/", "", t, flags=re.S)), re.I)
        if explicit:
            gender = explicit.group(1).lower()
        else:
            gender = "female" if "FemaleVoice" in (base or "") else "male"
    out = {
        "voice_name": vname or f"{name} (UC1)",
        "gender": gender or "female",
        "sounds": spec.sounds,
        "voice": voice,
        "efforts": efforts,
        "source": {"voice": str(vpath) if vpath else None, "efforts": str(src), "note": note},
    }
    if base:
        out["voice_base"] = base
    fx = fx_spec(name)
    if fx and fx.get("footsteps"):
        for n in fx["footsteps"]:
            spec.sounds[n] = {"package": str(UT99_BOTPACK), "object": n.split("_", 1)[1], "role": "step"}
    rag = ragdoll_source(name)
    if rag:
        fx = fx or {"packages": [], "note": ""}
        fx["ragdoll_source"] = rag
    if fx:
        out["fx"] = {k: v for k, v in fx.items() if k != "note"}
        out["source"]["fx"] = fx["note"]
    if spec.missing:
        out["source"]["missing"] = sorted(set(spec.missing))
    return out


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--out", type=Path, required=True)
    ap.add_argument("--ut2004", type=Path, default=LIVE)
    ap.add_argument("--only", action="append")
    a = ap.parse_args()
    a.out.mkdir(parents=True, exist_ok=True)
    bad = 0
    for name in a.only or PORTS:
        s = build(name, a.ut2004)
        (a.out / f"{name}.json").write_text(json.dumps(s, indent=1))
        miss = s["source"].get("missing", [])
        bad += bool(miss)
        print(f"{name}: {len(s['sounds'])} sounds, {len(s['voice'])} voice lines, "
              f"efforts {','.join(s['efforts'])}" + (f"  MISSING {len(miss)}" if miss else ""))
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
