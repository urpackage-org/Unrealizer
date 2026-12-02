#!/usr/bin/env python3
"""End-to-end audit of Audio/Music (`export-sound --all`, `--wav`, and `pack-sound` round-trip)."""

from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor, as_completed
from dataclasses import dataclass
from pathlib import Path
import shutil
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from e2e.common import (  # noqa: E402
    ALL_GAMES,
    DEFAULT_CLI,
    REPO_ROOT,
    UT4_PAK,
    apply_tier,
    game_roots,
    list_pkg_exports,
    list_ut4_pak,
    run_cli,
    safe_slug,
    validate_audio_file,
    write_suite_report,
)


@dataclass
class AudioTarget:
    id: str
    game: str
    kind: str  # sfx | music
    source: str
    pkg_name: str
    pak_game: str | None = None


def discover_audio(cli: Path, games: set[str], tier: str) -> tuple[list[AudioTarget], list[str]]:
    roots = game_roots()
    targets: list[AudioTarget] = []
    notes: list[str] = []

    def add_list(game: str, kind: str, paths: list[tuple[str, str | None]], std_n: int, full_cap: int | None = None):
        if tier == "full" and full_cap is not None:
            chosen = apply_tier(paths, "standard", standard_n=full_cap)
        else:
            chosen = apply_tier(paths, tier, smoke_n=2, standard_n=std_n)
        for src, pak in chosen:
            nm = Path(src).stem
            targets.append(
                AudioTarget(
                    id=f"{game}__{kind}__{len(targets):04d}__{safe_slug(nm)}",
                    game=game,
                    kind=kind,
                    source=src,
                    pkg_name=nm,
                    pak_game=pak,
                )
            )

    for g, sdir, kind, pat in [
        ("unreal_gold", roots["unreal_gold"] / "Sounds", "sfx", "*.uax"),
        ("unreal_gold", roots["unreal_gold"] / "Music", "music", "*.umx"),
        ("ut99", roots["ut99"] / "Sounds", "sfx", "*.uax"),
        ("ut99", roots["ut99"] / "Music", "music", "*.umx"),
        ("unreal2", roots["unreal2"] / "Sounds", "sfx", "*.uax"),
        ("ut2004", roots["ut2004"] / "Sounds", "sfx", "*.uax"),
    ]:
        if g not in games:
            continue
        if not sdir.exists():
            notes.append(f"{g}: missing {sdir}")
            continue
        found = sorted({(str(p), None) for p in list(sdir.glob(pat)) + list(sdir.glob(pat.upper()))})
        add_list(g, kind, found, std_n=6)

    if "ut3" in games:
        u3 = roots["ut3"] / "Sounds"
        if u3.exists():
            upks = sorted({(str(p), None) for p in list(u3.glob("*.upk")) + list(u3.glob("*.UPK")) if "_loc_" not in p.name.lower()})
            add_list("ut3", "sfx", upks, std_n=6, full_cap=20)
        else:
            notes.append(f"ut3: missing {u3}")

    if "ut4" in games:
        if UT4_PAK.exists():
            cands = [
                (p, str(UT4_PAK))
                for p in sorted(list_ut4_pak(cli))
                if p.lower().endswith(".uasset")
                and ("/audio/" in p.lower() or "/sound" in p.lower())
                and "_cue" not in p.lower()
                and not p.lower().endswith("_cue.uasset")
            ]
            add_list("ut4", "sfx", cands, std_n=8, full_cap=30)
        else:
            notes.append(f"ut4: missing {UT4_PAK}")

    return targets, notes


def export_one_audio_pkg(cli: Path, target: AudioTarget, work_root: Path) -> dict:
    out_dir = work_root / target.id
    out_dir.mkdir(parents=True, exist_ok=True)
    args = (["--game", target.pak_game] if target.pak_game else []) + [
        "export-sound",
        "--all",
        target.source,
        "-o",
        str(out_dir),
    ]
    rec = {
        "id": target.id,
        "game": target.game,
        "kind": target.kind,
        "pkg": target.pkg_name,
        "ok": False,
        "no_audio": False,
        "files": 0,
        "valid_files": 0,
        "first_wav": None,
        "error": None,
    }
    try:
        r = run_cli(cli, args, timeout=60)
        if r.returncode != 0:
            err = (r.stderr or r.stdout).strip()[-300:]
            if "no sound" in err.lower() or "no music" in err.lower() or "unsupported" in err.lower() and target.game == "ut4" and "_cue" in target.pkg_name.lower():
                rec["no_audio"] = True
                rec["ok"] = True
            else:
                rec["error"] = err
            return rec
        files = sorted(p for p in out_dir.iterdir() if p.is_file())
        rec["files"] = len(files)
        if not files:
            rec["no_audio"] = True
            rec["ok"] = True
            return rec
        bad = []
        for fp in files:
            ok, det = validate_audio_file(fp)
            if ok:
                rec["valid_files"] += 1
                if rec["first_wav"] is None and fp.suffix.lower() == ".wav":
                    rec["first_wav"] = str(fp)
            else:
                bad.append(f"{fp.name}: {det}")
        rec["ok"] = len(bad) == 0
        if bad:
            rec["error"] = "; ".join(bad[:3])
    except Exception as exc:  # noqa: BLE001
        rec["error"] = str(exc)
    return rec


def run_downstream(cli: Path, targets: list[AudioTarget], results: list[dict], edir: Path) -> dict:
    e2e: dict[str, list[dict]] = {"wav_decode": [], "pack_sound_roundtrip": []}
    edir.mkdir(parents=True, exist_ok=True)
    by_id = {t.id: t for t in targets}

    # Test `--wav` decode on one music (.umx), one UT3, and one UT4 audio source
    for label, pred in [
        ("unreal_gold_umx_wav", lambda r: r["game"] == "unreal_gold" and r["kind"] == "music" and r["valid_files"] > 0),
        ("ut99_umx_wav", lambda r: r["game"] == "ut99" and r["kind"] == "music" and r["valid_files"] > 0),
        ("ut4_soundwave_wav", lambda r: r["game"] == "ut4" and r["valid_files"] > 0),
    ]:
        hit = next((r for r in results if pred(r)), None)
        if not hit:
            continue
        t = by_id[hit["id"]]
        out_w = edir / f"{label}.wav"
        args = (["--game", t.pak_game] if t.pak_game else []) + [
            "export-sound",
            "--wav",
            t.source,
            "-o",
            str(out_w),
        ]
        rw = run_cli(cli, args, timeout=45)
        ok, det = validate_audio_file(out_w) if rw.returncode == 0 else (False, (rw.stderr or rw.stdout).strip()[-250:])
        e2e["wav_decode"].append({"case": label, "ok": ok, "detail": det})

    # Test `pack-sound` round-trip for UT99 and UT2004 using a real exported WAV
    wav_src = next((r["first_wav"] for r in results if r["first_wav"]), None)
    if wav_src:
        wav_copy = edir / "TestClip.wav"
        shutil.copy2(wav_src, wav_copy)
        for tgt in ("ut99", "ut2004"):
            uax_out = edir / f"AuditPack_{tgt}.uax"
            rp = run_cli(
                cli,
                ["pack-sound", "--to", tgt, "--group", "AuditGrp", "-o", str(uax_out), str(wav_copy)],
                timeout=30,
            )
            ok = False
            detail = ""
            if rp.returncode == 0 and uax_out.exists():
                rc, rows, err = list_pkg_exports(cli, str(uax_out))
                if rc == 0 and any(cls == "Sound" for cls, _ in rows):
                    re_out = edir / f"re_exported_{tgt}.wav"
                    rr = run_cli(cli, ["export-sound", str(uax_out), "-o", str(re_out)], timeout=30)
                    vok, vdet = validate_audio_file(re_out) if rr.returncode == 0 else (False, rr.stderr[-200:])
                    ok = vok
                    detail = f"packed+listed+reexported ({vdet})"
                else:
                    detail = f"list failed rc={rc}: {err}"
            else:
                detail = (rp.stderr or rp.stdout).strip()[-250:]
            e2e["pack_sound_roundtrip"].append({"target": tgt, "ok": ok, "detail": detail})
    return e2e


def run_suite(
    cli: Path = DEFAULT_CLI,
    tier: str = "standard",
    games: set[str] | None = None,
    workers: int = 8,
    keep_tmp: bool = False,
) -> dict:
    t0 = time.monotonic()
    games = games or set(ALL_GAMES)
    work_root = REPO_ROOT / "work/_audit_tmp/audio"
    shutil.rmtree(work_root, ignore_errors=True)
    work_root.mkdir(parents=True, exist_ok=True)

    print(f"[audio:{tier}] Discovering sound/music packages across {sorted(games)}...", flush=True)
    targets, notes = discover_audio(cli, games, tier)
    print(f"[audio:{tier}] Discovered {len(targets)} audio packages/assets.", flush=True)

    results: list[dict] = []
    with ThreadPoolExecutor(max_workers=workers) as ex:
        futs = [ex.submit(export_one_audio_pkg, cli, t, work_root) for t in targets]
        for i, fut in enumerate(as_completed(futs), 1):
            results.append(fut.result())
            if i % 40 == 0 or i == len(targets):
                print(f"[audio:{tier}] processed {i}/{len(targets)} ({time.monotonic()-t0:.1f}s)", flush=True)

    results.sort(key=lambda r: r["id"])
    e2e = run_downstream(cli, targets, results, work_root / "_downstream")
    if not keep_tmp:
        shutil.rmtree(work_root, ignore_errors=True)

    by_bucket: dict[tuple[str, str], list[dict]] = {}
    for r in results:
        by_bucket.setdefault((r["game"], r["kind"]), []).append(r)

    table = []
    for (g, k), grp in sorted(by_bucket.items()):
        table.append({
            "game": g,
            "kind": k,
            "packages": len(grp),
            "ok": sum(1 for r in grp if r["ok"]),
            "files": sum(r["valid_files"] for r in grp),
        })

    failures = [r for r in results if not r["ok"]]
    e2e_fails = [x for k in e2e.values() for x in k if not x["ok"]]
    summary = {
        "suite": "audio",
        "tier": tier,
        "elapsed_s": round(time.monotonic() - t0, 1),
        "total": len(results),
        "total_clips": sum(r["valid_files"] for r in results),
        "passed": len(results) - len(failures),
        "unexpected_failures": len(failures) + len(e2e_fails),
        "table": table,
    }

    lines = [
        f"# Audio & Music End-to-End Audit Report (`{tier}`)",
        "",
        f"Elapsed: `{summary['elapsed_s']}s`  |  Total validated audio clips: `{summary['total_clips']}`  |  Unexpected failures: `{summary['unexpected_failures']}`",
        "",
        "| Game | Kind | Packages | Passed | Valid Clips |",
        "| --- | --- | ---: | ---: | ---: |",
    ]
    for row in table:
        lines.append(f"| {row['game']} | {row['kind']} | {row['packages']} | {row['ok']} | {row['files']} |")
    lines.extend(["", "## Downstream E2E"])
    for k, items in e2e.items():
        lines.append(f"### `{k}` ({sum(1 for x in items if x['ok'])}/{len(items)} passed)")
        for x in items:
            lbl = x.get("case") or x.get("target")
            lines.append(f"- **{lbl}**: {'PASS' if x['ok'] else 'FAIL'} ({x['detail']})")
    lines.extend(["", f"## Failures ({len(failures)})"])
    for f in failures[:80]:
        lines.append(f"- `{f['game']}` `{f['pkg']}`: {f['error']}")
    if notes:
        lines.extend(["", "## Notes", *[f"- {n}" for n in notes]])

    write_suite_report("audio", summary, "\n".join(lines) + "\n", {"e2e": e2e, "results": results, "notes": notes})
    return summary


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--cli", type=Path, default=DEFAULT_CLI)
    ap.add_argument("--tier", choices=("smoke", "standard", "full"), default="standard")
    ap.add_argument("--games", default=",".join(ALL_GAMES))
    ap.add_argument("--workers", type=int, default=8)
    ap.add_argument("--keep-tmp", action="store_true")
    args = ap.parse_args()

    games = {g.strip().lower() for g in args.games.split(",") if g.strip()}
    s = run_suite(cli=args.cli, tier=args.tier, games=games, workers=args.workers, keep_tmp=args.keep_tmp)
    print(f"[audio:{args.tier}] done in {s['elapsed_s']}s: {s['passed']}/{s['total']} pkgs ({s['total_clips']} clips), {s['unexpected_failures']} unexpected failures", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
