#!/usr/bin/env python3
"""Line up the Unrealizer UT2004 ports against the same characters in the
released urPackage packs, item by item on the porting checklist.

Reads the sandbox matrix report (`verify_ut2004_sandbox_matrix.py --keep-sandbox`
writes `matrix_report.json` and leaves the compiled ports in the sandbox), runs
`portcheck check` once per port and once per matching release character (one
character per run, so every finding belongs to it), and writes `lineup.md` and
`lineup.json`: per pair, each checklist item's status and summary side by side.

    python3 scripts/release_lineup.py \\
        --matrix /tmp/unrealizer_ut2004_matrix_renders/matrix_report.json \\
        --sandbox /tmp/unrealizer_ut2004_matrix_sb --out <dir>

Read only on the packs and the live UT2004 install; writes only under --out.
"""
from __future__ import annotations

import argparse
import json
import re
import subprocess
from pathlib import Path

HOME = Path.home()
PORTCHECK_REPO = HOME / "Projects/ut2004-port-check"

# Port package -> (pack id, release character DefaultName, note).
PAIRS: dict[str, tuple[str, str, str]] = {
    "UT99SoldierSB": ("ut99", "Malcom", ""),
    "UT99PS2MaleSB": ("ut99", "Malcom", "PS2 male mesh with the Soldier skins"),
    "UT99SGirlSB": ("ut99", "Lauren_UT99", ""),
    "UT99CommandoSB": ("ut99", "Blake", ""),
    "UT99FCommandoSB": ("ut99", "Ivana", ""),
    "XanBossSB": ("ut99", "XanMkI", "port is the UT3 Xan Mk I; the pack's is the UT99 Boss"),
    "UT3KrallSB": ("ut3", "Scythe", "port is the cinematic Krall; any pack Krall shares the rig"),
    "U2MarineSB": ("u2", "MarineMedium", "the U2 pack has no MarineLight; MarineMedium is nearest"),
    "UC2LaurenSB": ("uc2", "Lauren UC2", ""),
    "UC2RaidenSB": ("uc2", "Raiden", ""),
}

UC2_INSTALL = HOME / "Projects/UC2 Characters for UT2004/work/05_package/install"

ORDER = ["scale", "ground", "weapons", "vehicles", "timing", "team_skins", "materials",
         "utcomp", "sound", "roster", "modes", "blender"]


def pack_toml(pack: str) -> str:
    if pack == "uc2":
        dirs = ["System", "Animations", "Textures", "Sounds", "StaticMeshes", "KarmaData"]
        search = ", ".join(json.dumps(str(UC2_INSTALL / d)) for d in dirs)
        return (f'name = "UC2 Characters for UT2004"\nsearch = [{search}]\n'
                f'upl = [{json.dumps(str(UC2_INSTALL / "System/UC2Chars.upl"))}]\n')
    return (PORTCHECK_REPO / "packs" / f"{pack}.toml").read_text()


def with_only(toml: str, name: str) -> str:
    """Put `only = "^name$"` before the first table (top-level key)."""
    line = f"only = {json.dumps('^' + re.escape(name) + '$')}\n"
    toml = re.sub(r"(?m)^only\s*=.*\n", "", toml)
    m = re.search(r"(?m)^\[", toml)
    return toml[: m.start()] + line + "\n" + toml[m.start():] if m else toml + line


# Groups `port-ut2004 --voice` files sounds under, and their portcheck role.
VOICE_GROUP_ROLES = [("Voice", "voice"), ("Pain", "pain"), ("Death", "death"), ("Jump", "jump"),
                     ("Land", "land"), ("Gasp", "gasp"), ("Drown", "drown"), ("Dodge", "dodge"),
                     ("Body", "body"), ("Step", "step")]


def ports_toml(sandbox: Path, pkg: str, baseline: str | None) -> str:
    dirs = ["System", "Animations", "Textures", "Sounds", "StaticMeshes"]
    search = ", ".join(json.dumps(str(sandbox / d)) for d in dirs)
    out = (f'name = "Unrealizer port {pkg}"\nsearch = [{search}]\n'
           f'upl = [{json.dumps(str(sandbox / "System" / (pkg + ".upl")))}]\n')
    if (sandbox / pkg / "Classes" / f"{pkg}Voice.uc").is_file():
        # Own voice: its sounds live in the port's .u, grouped by role.
        out += f'sounds = [{json.dumps(str(sandbox / "System" / (pkg + ".u")))}]\n'
        out += "\n[sound_roles]\n" + "".join(
            f'"\\\\.{g}\\\\." = "{r}"\n' for g, r in VOICE_GROUP_ROLES)
    if baseline:
        out += f'\n[reference]\n"{pkg}.{pkg}Mesh" = {json.dumps(baseline)}\n'
    return out


def run_portcheck(bin_: Path, toml: str, work: Path) -> dict:
    work.mkdir(parents=True, exist_ok=True)
    cfg = work / "config.toml"
    cfg.write_text(toml)
    res = subprocess.run([str(bin_), "check", str(cfg), "--out", str(work)],
                         capture_output=True, text=True, check=False)
    rep = work / "report.json"
    if not rep.is_file():
        raise SystemExit(f"portcheck failed for {cfg}:\n{res.stderr[-2000:]}")
    return json.loads(rep.read_text())


def items(report: dict) -> dict[str, tuple[str, str]]:
    """item -> (worst status, summaries) over every finding in a one-character run."""
    rank = {"fail": 4, "warn": 3, "review": 2, "pass": 1, "skip": 0}
    out: dict[str, tuple[str, str]] = {}
    for f in report.get("findings", []):
        st, summ = f["status"], f["summary"]
        if f["item"] in out:
            old_st, old_summ = out[f["item"]]
            st = st if rank.get(st, 0) >= rank.get(old_st, 0) else old_st
            summ = old_summ + " / " + summ
        out[f["item"]] = (st, summ)
    return out


def gap(item: str, summary: str) -> float | None:
    """Distance to stock (lower is closer) read from a portcheck summary, used
    to rank a port against its pack when both get the same status. None when
    the item has no measured gap (scale: any height in the stock range is
    right; team skins: a colour count)."""
    nums = lambda pat: [float(x) for x in re.findall(pat, summary)]
    if item == "ground":
        v = nums(r"([\d.]+) UU")
        return max(v) if v else None
    if item == "weapons":
        v = nums(r"up to ([\d.]+)%")
        return sum(v) if v else None
    if item == "vehicles":
        v = nums(r"is ([\d.]+)% of height")
        return v[0] if v else None
    if item == "timing":
        v = nums(r"slide in (\d+) of") + nums(r"(\d+) gameplay one-shots differ")
        return sum(v) if v else None
    return None


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--matrix", type=Path, required=True)
    ap.add_argument("--sandbox", type=Path, required=True)
    ap.add_argument("--out", type=Path, required=True)
    ap.add_argument("--portcheck", type=Path, default=PORTCHECK_REPO / "target/release/portcheck")
    a = ap.parse_args()

    matrix = json.loads(a.matrix.read_text())
    cases = {c.get("package_name") or c["display_name"]: c for c in matrix["cases"]}
    rows = []
    for pkg, (pack, char, note) in PAIRS.items():
        case = cases.get(pkg)
        if case is None:
            print(f"skip {pkg}: not in the matrix report")
            continue
        port = items(run_portcheck(a.portcheck, ports_toml(a.sandbox, pkg, case.get("stock_baseline")),
                                   a.out / "runs" / pkg))
        # The sandbox Sounds folder is the whole install, so portcheck's sound
        # item would measure stock and other packs. A port with no sound
        # package of its own plays its species' stock sounds.
        if not (a.sandbox / pkg / "Classes" / f"{pkg}Voice.uc").is_file():
            port["sound"] = ("pass", "No sound package of its own: plays stock UT2004 species sounds, "
                                     "so loudness is stock (0 dB). No character voice yet.")
        rel = items(run_portcheck(a.portcheck, with_only(pack_toml(pack), char),
                                  a.out / "runs" / f"{pack}-{re.sub(r'\W+', '_', char)}"))
        if not rel:
            print(f"warn {pack}:{char}: no findings (name not in the pack?)")
        rows.append({"port": pkg, "pack": pack, "character": char, "note": note,
                     "stock_baseline": case.get("stock_baseline"),
                     "team_method": case.get("team_skins"),
                     "items": {k: {"port": port.get(k), "release": rel.get(k)}
                               for k in ORDER if k in port or k in rel}})
        print(f"{pkg:18s} vs {pack}:{char}")

    a.out.mkdir(parents=True, exist_ok=True)
    (a.out / "lineup.json").write_text(json.dumps(rows, indent=1))
    md = ["# Unrealizer ports vs release packs", "",
          ("> **Still in testing.** These numbers come from automated checks on a small set of characters. "
           "Ports can still have problems the checks don't catch."), "",
          "Each row is one porting-checklist item; status from `portcheck check`, one character per run.", ""]
    tally = {"port better": 0, "release better": 0, "same": 0}
    rank = {"fail": 0, "warn": 1, "review": 2, "pass": 3, "skip": 2, None: -1}
    for r in rows:
        md += [f"## {r['port']} vs {r['pack']}: {r['character']}", ""]
        if r["note"]:
            md += [f"_{r['note']}._", ""]
        md += ["| item | port | release pack |", "|---|---|---|"]
        for k, v in r["items"].items():
            p, q = v["port"], v["release"]
            cell = lambda x: "-" if x is None else f"**{x[0]}** {x[1][:220]}".replace("|", "/")
            md.append(f"| {k} | {cell(p)} | {cell(q)} |")
            if k in ("blender", "modes", "materials", "sound", "roster", "utcomp"):
                continue
            pr, qr = rank[p[0] if p else None], rank[q[0] if q else None]
            if pr == qr and p and q:
                pg, qg = gap(k, p[1]), gap(k, q[1])
                if pg is not None and qg is not None and abs(pg - qg) >= 0.05:
                    pr, qr = (1, 0) if pg < qg else (0, 1)
            tally["port better" if pr > qr else "release better" if qr > pr else "same"] += 1
        md.append("")
    md[3:3] = [f"Measured items (scale, ground, weapons, vehicles, timing, team skins; same status is "
               f"ranked by the measured gap to stock): "
               f"port better {tally['port better']}, release better {tally['release better']}, "
               f"same {tally['same']}.", ""]
    (a.out / "lineup.md").write_text("\n".join(md))
    print(a.out / "lineup.md")
    print(json.dumps(tally))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
