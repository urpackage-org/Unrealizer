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
import re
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
    "UC1FemSB": (None, ("uc", UC1 / "UC1EgyptFemaleSoundGroup.uc"), "XGame.MercFemaleVoice",
                 "UC1 kept the stock female merc voice; its pain/death set is UC1's (4 more lines than stock)"),
}

RANK = ["voice", "death", "pain", "jump", "dodge", "land", "gasp", "drown", "body"]

REF = re.compile(r"Sound'([^']+)'")


class Spec:
    def __init__(self, install: Path):
        self.install = install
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


def build(name: str, install: Path) -> dict:
    vpath, (kind, src), base, note = PORTS[name]
    spec = Spec(install)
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
        gender = "female" if "VG_Female" in t else "male"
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
