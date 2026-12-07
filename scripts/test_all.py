#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Jared Fisher and Unrealizer contributors
"""One entry point for Unrealizer's automated checks, in tiers:

  quick  fmt, clippy, Rust tests (only crates whose inputs changed), the fuzz
         smoke test, script syntax, viewer startup smoke (Linux). CI runs this.
  local  quick + golden renders on lavapipe, a sample sweep of every installed
         game, every example recipe mixed and validated, glTF validator,
         Blender round-trip, UT2004 `ucc make` in a throwaway overlay, deep
         cargo-fuzz. Steps whose tools or games are missing are skipped.
  nas    local + the mod sweep over a folder of mods (--mods or $UNREALIZER_MODS).

Every step fingerprints its inputs (source files, binaries, game folders). A
step whose fingerprint matches the last run is not run again; its last result
is reused. The run writes target/test-all/runs/<stamp>/report.md and
results.json, and compares them with the previous run: new failures, fixed
ones, and per-asset regressions from the sweeps.

  scripts/test-all [quick|local|nas] [--only a,b] [--skip a,b] [--force] [--list]
                   [--full-sweep] [--sample N] [--mods DIR] [--jobs N] [--strict]

Exit code: 1 when a step has new failures (or any failures with --strict).
Python 3.10+ standard library. See docs/testing.md.
"""

from __future__ import annotations

import argparse
import datetime as dt
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys
import time
import xml.etree.ElementTree as ET

ROOT = Path(__file__).resolve().parent.parent
WINDOWS = platform.system() == "Windows"
LINUX = platform.system() == "Linux"
EXE = ".exe" if WINDOWS else ""
TIERS = ("quick", "local", "nas")
CRATES_DIR = ROOT / "crates"
ANSI = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")


def log(msg: str) -> None:
    print(f"[test-all] {msg}", flush=True)


def which(name: str) -> str | None:
    return shutil.which(name)


def run(cmd: list[str], log_path: Path, env: dict | None = None, cwd: Path = ROOT, timeout: int | None = None) -> int:
    """Run a command, tee its output to log_path, return the exit code."""
    log("$ " + " ".join(str(c) for c in cmd))
    log_path.parent.mkdir(parents=True, exist_ok=True)
    full_env = os.environ | (env or {})
    with open(log_path, "w", encoding="utf-8", errors="replace") as f:
        try:
            p = subprocess.Popen([str(c) for c in cmd], cwd=cwd, env=full_env, stdout=subprocess.PIPE,
                                 stderr=subprocess.STDOUT, text=True, encoding="utf-8", errors="replace")
        except OSError as e:
            f.write(f"could not start: {e}\n")
            return 127
        start = time.monotonic()
        assert p.stdout
        for line in p.stdout:
            line = ANSI.sub("", line)  # CARGO_TERM_COLOR=always (CI) colours the output
            f.write(line)
            if VERBOSE:
                sys.stdout.write(line)
            if timeout and time.monotonic() - start > timeout:
                p.kill()
                f.write(f"\n[test-all] killed after {timeout}s\n")
                return 124
        return p.wait()


def tail(path: Path, n: int = 30) -> str:
    try:
        return "\n".join(path.read_text(errors="replace").splitlines()[-n:])
    except OSError:
        return ""


# ---------------------------------------------------------------------------
# fingerprints
# ---------------------------------------------------------------------------


def git_files(paths: list[str]) -> list[Path]:
    """Tracked and untracked (not ignored) files under paths."""
    try:
        out = subprocess.run(["git", "ls-files", "-co", "--exclude-standard", "-z", "--", *paths],
                             cwd=ROOT, capture_output=True, check=True).stdout
        return sorted(ROOT / p for p in out.decode().split("\0") if p)
    except (OSError, subprocess.CalledProcessError):
        files = []
        for p in paths:
            base = ROOT / p
            files += [base] if base.is_file() else [f for f in base.rglob("*") if f.is_file() and "target" not in f.parts]
        return sorted(files)


_HASH_CACHE: dict[str, str] = {}


def hash_sources(paths: list[str]) -> str:
    key = "\0".join(paths)
    if key not in _HASH_CACHE:
        h = hashlib.sha256()
        for f in git_files(paths):
            h.update(str(f.relative_to(ROOT)).encode())
            try:
                h.update(hashlib.sha256(f.read_bytes()).digest())
            except OSError:
                h.update(b"missing")
        _HASH_CACHE[key] = h.hexdigest()
    return _HASH_CACHE[key]


def hash_tree_meta(path: Path | None, limit: int = 200_000) -> str:
    """Names, sizes and mtimes of a large folder (game installs, test assets)."""
    if not path or not path.exists():
        return "absent"
    h = hashlib.sha256()
    n = 0
    for dirpath, dirs, files in os.walk(path, followlinks=False):
        dirs.sort()
        for name in sorted(files):
            if name.lower().endswith(".log"):  # games and ucc rewrite their logs on every start
                continue
            p = Path(dirpath) / name
            with_stat = p.stat() if p.exists() else None
            h.update(f"{p.relative_to(path)}|{with_stat.st_size if with_stat else -1}|"
                     f"{int(with_stat.st_mtime) if with_stat else 0}\n".encode())
            n += 1
            if n >= limit:
                return h.hexdigest() + "+"
    return h.hexdigest()


def hash_file(path: Path) -> str:
    try:
        return hashlib.sha256(path.read_bytes()).hexdigest()
    except OSError:
        return "absent"


def fingerprint(*parts: object) -> str:
    return hashlib.sha256(json.dumps(parts, sort_keys=True, default=str).encode()).hexdigest()[:20]


# ---------------------------------------------------------------------------
# workspace layout
# ---------------------------------------------------------------------------


def workspace() -> dict[str, dict]:
    """name -> {dir, deps (workspace crates it depends on, transitively), tests}"""
    meta = json.loads(subprocess.run(["cargo", "metadata", "--format-version", "1", "--no-deps"], cwd=ROOT,
                                     capture_output=True, check=True, text=True).stdout)
    names = {p["name"] for p in meta["packages"]}
    direct = {p["name"]: {d["name"] for d in p["dependencies"] if d["name"] in names} for p in meta["packages"]}
    out = {}
    for p in meta["packages"]:
        seen, todo = set(), list(direct[p["name"]])
        while todo:
            d = todo.pop()
            if d not in seen:
                seen.add(d)
                todo += direct[d]
        crate_dir = Path(p["manifest_path"]).parent
        targets = {t["name"]: t["kind"] for t in p["targets"]}
        out[p["name"]] = {"dir": crate_dir, "deps": sorted(seen), "targets": targets}
    return out


def crate_of_binary(ws: dict, binary: str) -> str | None:
    """Map a test binary name (target name) to its crate."""
    norm = binary.replace("-", "_")
    for name, info in ws.items():
        if norm == name.replace("-", "_"):
            return name
        for t in info["targets"]:
            if t.replace("-", "_") == norm:
                return name
    return None


# ---------------------------------------------------------------------------
# results
# ---------------------------------------------------------------------------


class Result:
    def __init__(self, status: str, summary: str = "", failures: list[str] | None = None,
                 metrics: dict | None = None, notes: list[str] | None = None):
        self.status = status  # pass | fail | skip
        self.summary = summary
        self.failures = sorted(set(failures or []))
        self.metrics = metrics or {}
        self.notes = notes or []

    def to_json(self) -> dict:
        return {"status": self.status, "summary": self.summary, "failures": self.failures,
                "metrics": self.metrics, "notes": self.notes}


def skip(why: str) -> Result:
    return Result("skip", why)


class Ctx:
    def __init__(self, args, run_dir: Path, prev: dict):
        self.args = args
        self.run_dir = run_dir
        self.work = Path(args.work).resolve()
        self.prev = prev
        self.jobs = args.jobs or os.cpu_count() or 4
        self._ws = None
        self._cli = None
        self._games = None
        self.artifacts: dict[str, list[Path]] = {}  # outputs later steps check (gltf files)

    @property
    def ws(self) -> dict:
        if self._ws is None:
            self._ws = workspace()
        return self._ws

    def logf(self, name: str) -> Path:
        return self.run_dir / "logs" / f"{name.replace(':', '-')}.log"

    def cli(self) -> Path | None:
        """Optimised CLI build for the sweeps (profile `sweep`: release without LTO, incremental)."""
        if self._cli is None:
            code = run(["cargo", "build", "--profile", "sweep", "-p", "unrealizer-cli", "--locked"],
                       self.logf("build-cli"))
            exe = ROOT / "target" / "sweep" / f"unrealizer{EXE}"
            self._cli = exe if code == 0 and exe.exists() else False
        return self._cli or None

    def games(self) -> dict[str, Path]:
        """Installed games, as sweep.py finds them: profile id -> install root."""
        if self._games is None:
            self._games = {}
            env_roots = os.environ.get("UNREALIZER_GAMES", "")
            # Only build the CLI to ask it when there is a Steam library to look in.
            cli = self.cli() if any(p.is_dir() for p in steam_roots()) else None
            if cli:
                sys.path.insert(0, str(ROOT / "scripts"))
                import sweep  # noqa: E402

                cache: dict = {}
                for gid in sweep.PROFILES:
                    root = sweep.default_game_root([str(cli)], gid, cache)
                    if root:
                        self._games[gid] = Path(root)
            for item in filter(None, env_roots.split(os.pathsep)):  # id=path pairs
                gid, _, path = item.partition("=")
                if path and Path(path).is_dir():
                    self._games[gid] = Path(path)
        return self._games


def steam_roots() -> list[Path]:
    home = Path.home()
    return [home / ".local/share/Steam", home / ".steam/steam", home / ".var/app/com.valvesoftware.Steam/.local/share/Steam",
            Path("C:/Program Files (x86)/Steam"), Path("C:/Program Files/Steam")]


# ---------------------------------------------------------------------------
# steps
# ---------------------------------------------------------------------------

STEPS: list[dict] = []


def step(name: str, tier: str, inputs=None):
    """Register a step. inputs(ctx) -> list of values that, unchanged, let the step be skipped."""
    def deco(fn):
        STEPS.append({"name": name, "tier": tier, "fn": fn, "inputs": inputs})
        return fn
    return deco


RUST_INPUTS = ["Cargo.toml", "Cargo.lock", "crates", "fuzz", ".config"]


@step("fmt", "quick", lambda c: [hash_sources(RUST_INPUTS)])
def step_fmt(c: Ctx) -> Result:
    log_path = c.logf("fmt")
    code = run(["cargo", "fmt", "--all", "--check"], log_path)
    if code == 0:
        return Result("pass", "formatted")
    files = sorted(set(re.findall(r"^Diff in (.+?)(?: at line \d+|:\d+:)", log_path.read_text(errors="replace"), re.M)))
    files = [str(Path(f).resolve().relative_to(ROOT)) if Path(f).is_absolute() else f for f in files]
    return Result("fail", f"{len(files)} file(s) need `cargo fmt`", [f"needs fmt: {f}" for f in files] or ["cargo fmt failed"])


@step("clippy", "quick", lambda c: [hash_sources(RUST_INPUTS)])
def step_clippy(c: Ctx) -> Result:
    log_path = c.logf("clippy")
    code = run(["cargo", "clippy", "--workspace", "--all-targets", "--locked", "--message-format=short"], log_path)
    text = log_path.read_text(errors="replace")
    warnings = sorted(set(re.findall(r"^(\S+?):\d+:\d+: warning: (.+)$", text, re.M)))
    errors = re.findall(r"^(\S+?:\d+:\d+): error(?:\[\w+\])?: (.+)$", text, re.M)
    by_lint: dict[str, int] = {}
    for _, msg in warnings:
        by_lint[msg] = by_lint.get(msg, 0) + 1
    if code != 0 or errors:
        return Result("fail", f"{len(errors)} error(s)", [f"{loc}: {m}" for loc, m in errors] or ["clippy failed"])
    # Report-only, like CI: a rising warning count is the regression.
    prev_n = prev_metric(c, "clippy", "warnings")
    res = Result("pass", f"{len(warnings)} warning(s)", metrics={"warnings": len(warnings)})
    if prev_n is not None and len(warnings) > prev_n:
        res.status = "fail"
        res.failures = [f"clippy warnings rose from {prev_n} to {len(warnings)}"]
    return res


def prev_metric(c: Ctx, name: str, key: str):
    return (c.prev.get("steps", {}).get(name, {}).get("metrics") or {}).get(key)


def lavapipe_icd() -> str | None:
    for d in ("/usr/share/vulkan/icd.d", "/etc/vulkan/icd.d", "/usr/local/share/vulkan/icd.d"):
        for f in sorted(Path(d).glob("lvp_icd*.json")) if Path(d).is_dir() else []:
            return str(f)
    return None


def test_env(c: Ctx) -> dict:
    env = {"UNREALIZER_FUZZ_SECS": str(c.args.fuzz_secs)}
    icd = lavapipe_icd()
    if icd and c.args.tier_index >= 1:
        # The golden images come from lavapipe; compare on the same driver.
        # WGPU_BACKEND=vulkan stops wgpu picking a real GPU through GL instead.
        env |= {"UNREALIZER_GOLDEN": "1", "VK_ICD_FILENAMES": icd, "WGPU_BACKEND": "vulkan"}
    return env


def test_assets_root() -> Path | None:
    raw = os.environ.get("UNREALIZER_TEST_ASSETS")
    if raw is not None:
        return Path(raw) if raw and Path(raw).exists() else None
    p = ROOT / "test-assets"
    return p if p.exists() else None


def crate_inputs(c: Ctx, name: str) -> list:
    info = c.ws[name]
    dirs = [str(c.ws[d]["dir"].relative_to(ROOT)) for d in info["deps"]] + [str(info["dir"].relative_to(ROOT))]
    return [hash_sources(["Cargo.toml", "Cargo.lock", ".config", *dirs]), hash_tree_meta(test_assets_root()),
            sorted(test_env(c).items()), bool(which("cargo-nextest"))]


@step("test", "quick")
def step_test(c: Ctx) -> Result:
    """Rust tests, one sub-result per crate; crates whose inputs did not change are reused."""
    raise NotImplementedError  # handled specially in main(), see run_tests()


def run_tests(c: Ctx, crates: list[str]) -> dict[str, Result]:
    env = test_env(c)
    out: dict[str, Result] = {}
    log_path = c.logf("test")
    nextest = which("cargo-nextest") and not c.args.no_nextest
    start = time.monotonic()
    if nextest:
        expr = " | ".join(f"package({n})" for n in crates)
        code = run(["cargo", "nextest", "run", "--workspace", "--locked", "--no-fail-fast", "--profile", "test-all",
                    "-E", expr], log_path, env)
        cases = parse_junit(ROOT / "target" / "nextest" / "test-all" / "junit.xml")
        # nextest skips doc tests; run them only for crates that have a library.
        doc_crates = [n for n in crates if "lib" in sum(c.ws[n]["targets"].values(), [])]
        if doc_crates:
            dlog = c.logf("test-doc")
            # --workspace keeps the feature set of the nextest build, so nothing recompiles.
            dcode = run(["cargo", "test", "--locked", "--doc", "--no-fail-fast", "--workspace"], dlog, env)
            cases += parse_cargo_test(c, dlog)
            code = code or dcode
    else:
        sel = ["--workspace"] if set(crates) == set(c.ws) else sum((["-p", n] for n in crates), [])
        code = run(["cargo", "test", "--locked", "--no-fail-fast", *sel], log_path, env)
        cases = parse_cargo_test(c, log_path)
    secs = time.monotonic() - start
    build_failed = code != 0 and not any(k["status"] == "fail" for k in cases)
    for name in crates:
        mine = [k for k in cases if k["crate"] == name]
        failed = [f"{k['binary']}::{k['name']}" for k in mine if k["status"] == "fail"]
        passed = sum(1 for k in mine if k["status"] == "pass")
        skipped = sum(1 for k in mine if k["status"] == "skip")
        slow = sorted((k for k in mine if k.get("secs")), key=lambda k: -k["secs"])[:3]
        notes = [f"slowest: " + ", ".join(f"{k['name']} {k['secs']:.1f}s" for k in slow)] if slow else []
        if build_failed:
            out[name] = Result("fail", "build or test runner failed", [f"build: see {log_path.name}"],
                               notes=[tail(log_path, 25)])
        else:
            out[name] = Result("fail" if failed else "pass", f"{passed} passed, {len(failed)} failed, {skipped} ignored",
                               failed, {"passed": passed, "failed": len(failed)}, notes)
    log(f"tests: {', '.join(crates)} in {secs:.0f}s")
    if test_assets_root() is None and "unrealizer-core" in out:
        for r in [out["unrealizer-core"]]:
            r.notes.append("real-game sample tests skipped: no test-assets/ (set UNREALIZER_TEST_ASSETS)")
    return out


def parse_junit(path: Path) -> list[dict]:
    cases = []
    try:
        tree = ET.parse(path)
    except (OSError, ET.ParseError):
        return cases
    for suite in tree.getroot().iter("testsuite"):
        crate, _, binary = suite.get("name", "").partition("::")
        for case in suite.iter("testcase"):
            status = "pass"
            if case.find("failure") is not None or case.find("error") is not None:
                status = "fail"
            elif case.find("skipped") is not None:
                status = "skip"
            cases.append({"crate": crate, "binary": binary or crate, "name": case.get("name", ""),
                          "status": status, "secs": float(case.get("time") or 0)})
    return cases


def parse_cargo_test(c: Ctx, log_path: Path) -> list[dict]:
    cases, crate, binary = [], None, None
    for line in log_path.read_text(errors="replace").splitlines():
        m = re.match(r"\s*Running (?:unittests )?(\S+) \(.*?deps[/\\]([\w-]+?)-[0-9a-f]+(?:\.exe)?\)", line)
        if m:
            src, binary = m.group(1), m.group(2)
            crate = crate_of_binary(c.ws, binary)
            if crate is None or src.startswith("tests"):
                stem = Path(src).stem
                for name, info in c.ws.items():
                    if (info["dir"] / src).exists():
                        crate, binary = name, stem
            continue
        m = re.match(r"\s*Doc-tests ([\w-]+)", line)
        if m:
            crate, binary = crate_of_binary(c.ws, m.group(1)), "doctest"
            continue
        m = re.match(r"test (.+?) \.\.\. (ok|FAILED|ignored)", line)
        if m and crate:
            status = {"ok": "pass", "FAILED": "fail", "ignored": "skip"}[m.group(2)]
            cases.append({"crate": crate, "binary": binary, "name": m.group(1), "status": status})
    return cases


@step("scripts", "quick", lambda c: [hash_sources(["scripts", "blender"])])
def step_scripts(c: Ctx) -> Result:
    bad = []
    for f in git_files(["scripts", "blender"]):
        if f.suffix == ".py":
            try:
                compile(f.read_text(encoding="utf-8"), str(f), "exec")
            except SyntaxError as e:
                bad.append(f"{f.relative_to(ROOT)}:{e.lineno}: {e.msg}")
        elif f.suffix == ".sh" and which("bash") and not WINDOWS:  # Windows bash is often WSL, which cannot see the path
            p = subprocess.run(["bash", "-n", str(f)], capture_output=True, text=True)
            if p.returncode:
                bad.append(f"{f.relative_to(ROOT)}: {p.stderr.strip()[:200]}")
    ran = []
    for suite in ("blender/tests", "scripts/tests"):  # Python unit tests, where the folder exists
        if (ROOT / suite).is_dir():
            lp = c.logf("unittest-" + suite.split("/")[0])
            if run([sys.executable, "-m", "unittest", "discover", suite], lp, timeout=900):
                failed = re.findall(r"^(?:FAIL|ERROR): (\S+ \(.+?\))", lp.read_text(errors="replace"), re.M)
                bad += [f"{suite}: {f}" for f in failed] or [f"{suite}: unittest failed"]
            ran.append(suite)
    summary = f"{len(bad)} problem(s)" if bad else "all scripts parse" + (f", {' and '.join(ran)} pass" if ran else "")
    return Result("fail" if bad else "pass", summary, bad)


def viewer_inputs(c: Ctx) -> list:
    return [hash_sources(RUST_INPUTS + ["scripts/viewer-smoke.sh"])]


@step("journeys", "quick", lambda c: [hash_sources(RUST_INPUTS)])
def step_journeys(c: Ctx) -> Result:
    """Scripted click-through journeys (crates/unrealizer-viewer/tests/journeys.rs).

    The whole viewer runs headless, with no window and no GPU, so this is safe on a
    desktop. A release needs these to pass."""
    lp = c.logf("journeys")
    code = run(["cargo", "test", "-p", "unrealizer-viewer", "--test", "journeys", "--locked"], lp, timeout=1800)
    text = lp.read_text(errors="replace")
    ok = re.findall(r"^test (\S+) \.\.\. ok", text, re.M)
    bad = re.findall(r"^test (\S+) \.\.\. FAILED", text, re.M)
    if code and not bad:
        bad = ["journeys (build or harness error)"]
    return Result("fail" if bad else "pass", f"{len(ok)} journey(s) passed", bad,
                  notes=[tail(lp, 40)] if bad else [])


@step("viewer-smoke", "quick", viewer_inputs)
def step_viewer_smoke(c: Ctx) -> Result:
    if not LINUX:
        return skip("Linux only here; Windows CI runs its own WARP smoke test")
    missing = [t for t in ("weston", "Xvfb") if not which(t)]
    if missing:
        return skip(f"needs {' and '.join(missing)}")
    lp = c.logf("viewer-smoke")
    if run(["cargo", "build", "-p", "unrealizer-viewer", "--locked"], c.logf("build-viewer")) != 0:
        return Result("fail", "viewer did not build", ["build"], notes=[tail(c.logf("build-viewer"))])
    code = run(["bash", "scripts/viewer-smoke.sh", "target/debug/unrealizer-viewer"], lp, timeout=900)
    text = lp.read_text(errors="replace")
    ok = re.findall(r"^ok\s+(\S+):", text, re.M)
    bad = re.findall(r"^FAIL (\S+)", text, re.M)
    if code and not bad:
        bad = ["viewer-smoke.sh"]
    return Result("fail" if bad else "pass", f"{len(ok)} display/backend pairs passed", bad,
                  notes=[tail(lp, 40)] if bad else [])


# ---- local tier -------------------------------------------------------------


def cli_inputs(c: Ctx) -> list:
    return [hash_sources(["Cargo.toml", "Cargo.lock", "crates/unrealizer-core", "crates/unrealizer-cli",
                          "crates/unrealizer-print", "crates/unrealizer-viewer"])]


def games_inputs(c: Ctx) -> list:
    return [cli_inputs(c), hash_sources(["scripts/sweep.py"]), c.args.sample, c.args.full_sweep,
            {g: hash_tree_meta(p) for g, p in sorted(c.games().items())}]


def sample_packages(root: Path, per_ext: int) -> list[Path]:
    """A few packages of each kind, spread evenly over the sorted list (deterministic)."""
    sys.path.insert(0, str(ROOT / "scripts"))
    import sweep  # noqa: E402

    by_ext: dict[str, list[Path]] = {}
    for dirpath, dirs, files in os.walk(root):
        dirs[:] = sorted(d for d in dirs if not d.startswith("."))
        for name in files:
            ext = Path(name).suffix.lower()
            if ext in sweep.PACKAGE_EXT:
                p = Path(dirpath) / name
                if p.stat().st_size <= 256 << 20:
                    by_ext.setdefault(ext, []).append(p)
    picked = []
    for ext, files in sorted(by_ext.items()):
        files.sort(key=lambda p: str(p).lower())
        if len(files) <= per_ext:
            picked += files
        else:
            stride = len(files) / per_ext
            picked += [files[int(i * stride)] for i in range(per_ext)]
    return picked


def sweep_cmd(c: Ctx) -> list[str]:
    return [sys.executable, str(ROOT / "scripts" / "sweep.py")]


def sweep_result(c: Ctx, name: str, out: Path, code: int) -> Result:
    """Turn a sweep's report into failures, keeping the per-asset statuses for the diff."""
    lp = c.logf(f"{name}-report")
    run(sweep_cmd(c) + ["report", str(out)], lp)
    summary_path = out / "summary.json"
    if not summary_path.exists():
        return Result("fail", "sweep wrote no summary", [f"{name}: no summary.json"], notes=[tail(c.logf(name))])
    statuses: dict[str, str] = {}
    reasons: dict[str, str] = {}
    assets = out / "assets.jsonl"
    if assets.exists():
        for line in assets.open(errors="replace"):
            with_row = json.loads(line) if line.strip() else None
            if not with_row:
                continue
            key = f"{with_row.get('game')}:{Path(str(with_row.get('package') or '')).name}:{with_row.get('object')}[{with_row.get('class')}]"
            statuses[key] = with_row.get("status", "")
            if with_row.get("status") in ("fail", "warn"):
                reasons[key] = str(with_row.get("reason") or "")[:160]
    counts: dict[str, int] = {}
    for s in statuses.values():
        counts[s] = counts.get(s, 0) + 1
    (c.run_dir / f"{name}-assets.json").write_text(json.dumps({"statuses": statuses, "reasons": reasons}))
    for gltf in (out / "converted").rglob("*.gltf") if (out / "converted").exists() else []:
        c.artifacts.setdefault("gltf", []).append(gltf)
    failures = [f"{k}: {reasons.get(k, '')}" for k, s in statuses.items() if s == "fail"]
    summary = ", ".join(f"{counts.get(s, 0)} {s}" for s in ("pass", "warn", "fail", "skipped"))
    res = Result("fail" if failures or code else "pass", f"{len(statuses)} assets: {summary}", failures, counts,
                 notes=[f"report: {out / 'REPORT.md'}", f"matrix: {out / 'MATRIX.md'}"])
    res.asset_file = str(c.run_dir / f"{name}-assets.json")  # type: ignore[attr-defined]
    return res


@step("sweep", "local", games_inputs)
def step_sweep(c: Ctx) -> Result:
    cli = c.cli()
    if not cli:
        return Result("fail", "CLI did not build", ["build"], notes=[tail(c.logf("build-cli"))])
    games = c.games()
    if not games:
        return skip("no game installs found (Steam, `unrealizer games`, or UNREALIZER_GAMES=id=path)")
    out = c.work / "sweep"
    if out.exists():
        shutil.rmtree(out)
    base = sweep_cmd(c)
    common = ["--out", str(out), "--cli", str(cli), "--jobs", str(c.jobs), "--timeout", "180"]
    code = 0
    if c.args.full_sweep:
        code = run(base + ["all", *common], c.logf("sweep"))
    else:
        for gid, root in sorted(games.items()):
            pkgs = sample_packages(root, c.args.sample)
            if not pkgs:
                continue
            log(f"sweep {gid}: {len(pkgs)} sample packages from {root}")
            code |= run(base + ["run", *map(str, pkgs), "--game-root", str(root), "--profile", gid,
                                "--game", gid, *common, "--resume"], c.logf(f"sweep-{gid}"))
    res = sweep_result(c, "sweep", out, code)
    res.notes.insert(0, ("full sweep" if c.args.full_sweep else f"sample sweep, {c.args.sample} per file type")
                     + f" of {', '.join(sorted(games))}")
    return res


@step("recipes", "local", lambda c: [cli_inputs(c), hash_sources(["docs/recipes"]),
                                     {g: hash_tree_meta(p) for g, p in sorted(c.games().items())}])
def step_recipes(c: Ctx) -> Result:
    cli = c.cli()
    if not cli:
        return Result("fail", "CLI did not build", ["build"])
    if not c.games():
        return skip("no game installs found")
    out = c.work / "recipes"
    shutil.rmtree(out, ignore_errors=True)
    failures, ok, missing = [], 0, []
    game_dirs = sum((["--game-dir", str(p)] for p in c.games().values()), [])
    for recipe in sorted((ROOT / "docs" / "recipes" / "examples").glob("*.recipe.json")):
        name = recipe.name.removesuffix(".recipe.json")
        dest = out / name
        code = run([str(cli), "mix", str(recipe), "-o", str(dest), *game_dirs], c.logf(f"recipe-{name}"), timeout=600)
        gltfs = list(dest.rglob("*.gltf")) + list(dest.rglob("*.glb"))
        if code and NEEDS_EXTRA.search(log_text := c.logf(f"recipe-{name}").read_text(errors="replace")):
            # The install lacks an optional package (UPak.u for rocket-car):
            # not a bug, so note it instead of failing every run.
            missing.append(f"{name}: skipped, " + NEEDS_EXTRA.search(log_text).group(1).strip())
            continue
        if code or not gltfs:
            msg = tail(c.logf(f"recipe-{name}"), 3).replace("\n", " | ")
            failures.append(f"{name}: " + (f"exit {code}: {msg}" if code else "no glTF written"))
        else:
            ok += 1
            c.artifacts.setdefault("gltf", []).extend(gltfs)
            c.artifacts.setdefault("recipe-gltf", []).extend(gltfs)
    summary = f"{ok} recipe(s) mixed, {len(failures)} failed" + (f", {len(missing)} skipped" if missing else "")
    return Result("fail" if failures else "pass", summary, failures, notes=missing)


NEEDS_EXTRA = re.compile(r"this recipe needs (\S+, which is not in your .*)")


def gltf_validator() -> list[str] | None:
    if os.environ.get("GLTF_VALIDATOR"):
        return os.environ["GLTF_VALIDATOR"].split()
    node = which("node")
    if node:
        probe = subprocess.run([node, "-e", "require.resolve('gltf-validator')"], cwd=ROOT, capture_output=True)
        if probe.returncode == 0:
            return [node, str(ROOT / "scripts" / "gltf-validate.js")]
    return None


@step("gltf-validate", "local")
def step_gltf(c: Ctx) -> Result:
    files = sorted(set(c.artifacts.get("gltf", [])))
    if not files:
        return skip("no glTF written this run (sweep and recipes reused or skipped)")
    validator = gltf_validator()
    if not validator:
        return skip("no validator: `npm i gltf-validator` in the repo, or set GLTF_VALIDATOR")
    if len(files) > c.args.max_validate:
        stride = len(files) / c.args.max_validate
        files = [files[int(i * stride)] for i in range(c.args.max_validate)]
    lst = c.run_dir / "gltf-files.txt"
    lst.write_text("\n".join(map(str, files)))
    lp = c.logf("gltf-validate")
    run(validator + ["--list", str(lst), "--json", str(c.run_dir / "gltf-validate.json")], lp, timeout=3600)
    try:
        report = json.loads((c.run_dir / "gltf-validate.json").read_text())
    except (OSError, ValueError):
        return Result("fail", "validator wrote no report", ["validator"], notes=[tail(lp)])
    failures = [f"{Path(r['file']).relative_to(c.work) if Path(r['file']).is_relative_to(c.work) else r['file']}: "
                f"{'; '.join(r.get('messages', [])[:2])}" for r in report if r.get("errors")]
    warn = sum(1 for r in report if r.get("warnings"))
    # Files this run did not validate keep their last result, so they never count as fixed.
    checked = {failure_file(f) for f in failures} | {
        str(Path(r["file"]).relative_to(c.work)) if Path(r["file"]).is_relative_to(c.work) else r["file"] for r in report}
    prev = c.prev.get("steps", {}).get("gltf-validate", {}).get("failures", [])
    failures += [f for f in prev if failure_file(f) not in checked and (c.work / failure_file(f)).exists()]
    return Result("fail" if failures else "pass", f"{len(report)} file(s), {len(failures)} with errors, {warn} with warnings",
                  failures, {"files": len(report), "errors": len(failures)})


def failure_file(failure: str) -> str:
    return failure.split(": ", 1)[0]


def blender_bin() -> str | None:
    return os.environ.get("BLENDER") or which("blender")


@step("blender", "local")
def step_blender(c: Ctx) -> Result:
    files = sorted(set(c.artifacts.get("recipe-gltf", [])))[:6]
    if not files:
        return skip("no fresh recipe glTF this run")
    blender = blender_bin()
    if not blender:
        return skip("Blender not found (PATH or BLENDER)")
    failures = []
    for f in files:
        name = f.parent.name
        dest = c.work / "blender" / name
        code = run([blender, "-b", "--factory-startup", "--python", str(ROOT / "scripts" / "blender-roundtrip.py"),
                    "--", str(f), str(dest)], c.logf(f"blender-{name}"), timeout=600)
        if code:
            try:
                why = json.loads((dest / "roundtrip.json").read_text()).get("problems", [])
            except (OSError, ValueError):
                why = [tail(c.logf(f"blender-{name}"), 2).replace("\n", " | ")]
            failures.append(f"{name}: {'; '.join(why) or f'exit {code}'}")
    return Result("fail" if failures else "pass", f"{len(files)} glTF(s) through Blender import/export/import", failures)


def ut2004_overlay(root: Path, dest: Path) -> None:
    """A throwaway UT2004 install: real folders and symlinked files, except the small
    files ucc writes in place (ini, log, int, ucl, ...), which are copied so the real
    install is never written to."""
    shutil.rmtree(dest, ignore_errors=True)
    for dirpath, dirs, files in os.walk(root):
        rel = Path(dirpath).relative_to(root)
        (dest / rel).mkdir(parents=True, exist_ok=True)
        for name in files:
            src, dst = Path(dirpath) / name, dest / rel / name
            small_text = rel.parts[:1] == ("System",) and not name.lower().endswith((".u", ".dll", ".exe", ".so"))
            if name.lower().endswith((".ini", ".log")) or (small_text and src.stat().st_size < 4 << 20):
                shutil.copy2(src, dst)
            else:
                os.symlink(src, dst)


# UTComp (github.com/Deaod/UTComp, GPL-3.0) is a large, actively built UT2004 mod:
# 249 classes that subclass stock and each other. A real-world fixture for the
# UnrealScript workspace, pinned so a result never changes under us.
UTCOMP_REPO = "https://github.com/Deaod/UTComp"
UTCOMP_COMMIT = "8c4a5dea8cd0273d26838ddecf6a2ca7013636ed"


def fetch_fixture(c: Ctx, name: str, repo: str, commit: str) -> Path | None:
    """Shallow clone of `repo` at `commit` under the work folder, kept between runs."""
    dest = c.work / "fixtures" / name
    if (dest / ".git").is_dir():
        head = subprocess.run(["git", "-C", str(dest), "rev-parse", "HEAD"], capture_output=True, text=True)
        if head.stdout.strip() == commit:
            return dest
        shutil.rmtree(dest, ignore_errors=True)
    if not which("git"):
        return None
    dest.mkdir(parents=True, exist_ok=True)
    lp = c.logf(f"fetch-{name}")
    for cmd in (["git", "init", "-q"], ["git", "remote", "add", "origin", repo],
                ["git", "fetch", "-q", "--depth", "1", "origin", commit], ["git", "checkout", "-q", "FETCH_HEAD"]):
        if run(cmd, lp, cwd=dest, timeout=600) != 0:
            shutil.rmtree(dest, ignore_errors=True)
            return None
    return dest


@step("utcomp", "local", lambda c: [cli_inputs(c), UTCOMP_COMMIT])
def step_utcomp(c: Ctx) -> Result:
    cli = c.cli()
    if not cli:
        return Result("fail", "CLI did not build", ["build"], notes=[tail(c.logf("build-cli"))])
    src = fetch_fixture(c, "UTComp", UTCOMP_REPO, UTCOMP_COMMIT)
    if not src:
        return skip("could not fetch UTComp (needs git and network)")
    files = sorted((src / "USrc").glob("*.uc"))
    if not files:
        return Result("fail", "UTComp has no USrc/*.uc", ["layout"])
    classes: dict[str, str] = {}
    bad = []
    for f in files:
        p = subprocess.run([str(cli), "script", "outline", str(f)], capture_output=True, text=True,
                           encoding="utf-8", errors="replace", timeout=60)
        first = p.stdout.splitlines()[0] if p.stdout else ""
        m = re.match(r"\S+\.(\w+)(?: extends (\w+))?", first)
        if p.returncode or not m:
            bad.append(f"{f.name}: {(p.stderr or first).strip()[:160]}")
            continue
        if m.group(1).lower() != f.stem.lower():
            bad.append(f"{f.name}: outline names class {m.group(1)}")
        classes[m.group(1).lower()] = (m.group(2) or "").lower()
    # Every UTComp class whose parent is also UTComp's must chain back to a stock class.
    loops = []
    for cls in classes:
        seen, cur = set(), cls
        while cur in classes and cur not in seen:
            seen.add(cur)
            cur = classes[cur]
        if cur in seen:
            loops.append(cls)
    bad += [f"{c_}: class chain loops" for c_ in loops]
    if len(classes) * 10 < len(files) * 9:
        bad.append(f"only {len(classes)} of {len(files)} classes outlined")
    return Result("fail" if bad else "pass", f"outlined {len(classes)} of {len(files)} UTComp classes", bad,
                  metrics={"classes": len(classes)})


@step("ucc-compile", "local", lambda c: [cli_inputs(c), hash_sources(["docs/recipes"]),
                                         hash_tree_meta(c.games().get("ut2004"))])
def step_ucc(c: Ctx) -> Result:
    root = c.games().get("ut2004")
    if not root:
        return skip("UT2004 not installed")
    if not WINDOWS and not which("wine"):
        return skip("needs wine to run ucc")
    cli = c.cli()
    recipe = ROOT / "docs" / "recipes" / "examples" / "gold-corrupt-merc.recipe.json"
    overlay = c.work / "ut2004-overlay"
    if WINDOWS:
        return skip("overlay uses symlinks; run on Linux")  # Windows symlinks need admin rights
    ut2004_overlay(root, overlay)
    lp = c.logf("ucc-compile")
    code = run([str(cli), "mix", str(recipe), "-o", str(c.work / "ucc-mix"), "--install", str(overlay),
                "--game-dir", str(root), "--overwrite", "--compile"], lp, timeout=1200)
    built = [p for p in (overlay / "System").glob("*.u") if not p.is_symlink()]
    if code or not built:
        return Result("fail", "ucc make did not produce a package", [f"gold-corrupt-merc: exit {code}"], notes=[tail(lp, 30)])
    shutil.rmtree(overlay, ignore_errors=True)
    return Result("pass", f"compiled {', '.join(p.name for p in built)} with ucc make in a throwaway overlay")


@step("fuzz", "local", lambda c: [hash_sources(RUST_INPUTS), c.args.fuzz_deep_secs])
def step_fuzz(c: Ctx) -> Result:
    if WINDOWS:
        return skip("cargo-fuzz needs Linux or macOS")
    if not which("cargo-fuzz"):
        return skip("cargo-fuzz not installed (`cargo install cargo-fuzz`, needs a nightly toolchain)")
    probe = subprocess.run(["rustup", "run", "nightly", "rustc", "--version"], capture_output=True) if which("rustup") else None
    if not probe or probe.returncode:
        return skip("no nightly toolchain (`rustup toolchain install nightly`)")
    corpus_root = c.work / "fuzz-corpus"
    assets = test_assets_root()
    failures = []
    for target in ("package", "containers"):
        corpus = corpus_root / target
        corpus.mkdir(parents=True, exist_ok=True)
        seeds = [str(assets)] if assets and target == "package" else []
        art = c.work / "fuzz-artifacts" / target
        art.mkdir(parents=True, exist_ok=True)
        lp = c.logf(f"fuzz-{target}")
        code = run(["cargo", "+nightly", "fuzz", "run", "--fuzz-dir", "fuzz", target, str(corpus), *seeds, "--",
                    f"-max_total_time={c.args.fuzz_deep_secs}", f"-artifact_prefix={art}/", "-max_len=1048576",
                    "-rss_limit_mb=4096", "-timeout=20"], lp, timeout=c.args.fuzz_deep_secs + 900)
        if code:
            crash = sorted(art.glob("*"))
            failures.append(f"{target}: {crash[-1] if crash else 'exit ' + str(code)}: "
                            + (re.findall(r"(panicked at .+|ERROR: .+)", lp.read_text(errors='replace')) or [''])[0][:200])
    return Result("fail" if failures else "pass", f"2 targets x {c.args.fuzz_deep_secs}s", failures)


# ---- nas tier ---------------------------------------------------------------


def mods_dir(c: Ctx) -> Path | None:
    raw = c.args.mods or os.environ.get("UNREALIZER_MODS")
    return Path(raw) if raw else None


@step("mod-sweep", "nas", lambda c: [cli_inputs(c), hash_sources(["scripts/sweep.py"]), hash_tree_meta(mods_dir(c)),
                                       hash_tree_meta(c.games().get("ut2004"))])
def step_mod_sweep(c: Ctx) -> Result:
    mods = mods_dir(c)
    if not mods or not mods.is_dir():
        return skip("no mod folder (--mods DIR or UNREALIZER_MODS)")
    cli = c.cli()
    root = c.games().get("ut2004")
    sys.path.insert(0, str(ROOT / "scripts"))
    import sweep  # noqa: E402

    mod_files = sweep.ARCHIVE_EXT + sweep.UMOD_EXT
    sources, ignored = [], []
    for p in sorted(mods.iterdir()):
        if p.name.startswith("."):
            continue
        # Old sweep output folders (results/, ledger/, sweep.json ...) are not mods.
        if p.is_dir() and not any((p / x).exists() for x in ("results", "ledger", "sweep.json", "units.jsonl")) \
                and p.name not in ("converted", "shots", "overlay", "work", "results", "ledger", "report-sheets"):
            sources.append(p)
        elif p.is_file() and p.suffix.lower() in mod_files:
            sources.append(p)
        else:
            ignored.append(p.name)
    if not sources:
        return Result("fail", f"no mods found in {mods}", [f"no mod folders or archives in {mods}"],
                      notes=[f"ignored: {', '.join(ignored[:20])}"] if ignored else [])
    # One workspace per mod folder, so pointing --mods somewhere else never resumes the wrong run.
    out = c.work / "mod-sweep" / hashlib.sha256(str(mods.resolve()).encode()).hexdigest()[:12]
    stamp = out / ".cli-hash"
    cli_hash = hash_file(cli) if cli else ""
    # Same binary as an unfinished run: carry on where it stopped. New binary: start over.
    resume = stamp.exists() and stamp.read_text() == cli_hash
    if not resume:
        shutil.rmtree(out, ignore_errors=True)
    out.mkdir(parents=True, exist_ok=True)
    stamp.write_text(cli_hash)
    cmd = sweep_cmd(c) + ["run", *map(str, sources), "--out", str(out), "--cli", str(cli), "--jobs", str(c.jobs)]
    if root:
        cmd += ["--game-root", str(root)]
    if resume:
        cmd.append("--resume")
    code = run(cmd, c.logf("mod-sweep"))
    res = sweep_result(c, "mod-sweep", out, code)
    res.notes.insert(0, f"{len(sources)} mod(s) from {mods}" + (" (resumed)" if resume else "")
                     + (f"; not mods, left out: {', '.join(ignored[:10])}" if ignored else ""))
    return res


# ---------------------------------------------------------------------------
# report
# ---------------------------------------------------------------------------


def asset_diff(prev_file: str | None, cur_file: str | None) -> dict:
    """Per-asset status changes between two sweeps (only assets both runs tested)."""
    try:
        prev = json.loads(Path(prev_file).read_text())["statuses"] if prev_file else {}
        cur = json.loads(Path(cur_file).read_text())
    except (OSError, ValueError, KeyError, TypeError):
        return {}
    rank = {"pass": 0, "skipped": 0, "warn": 1, "fail": 2}
    worse, better = [], []
    for k, s in cur["statuses"].items():
        if k in prev and rank.get(s, 0) != rank.get(prev[k], 0):
            line = f"{k}: {prev[k]} -> {s}" + (f" ({cur['reasons'].get(k)})" if cur["reasons"].get(k) else "")
            (worse if rank.get(s, 0) > rank.get(prev[k], 0) else better).append(line)
    return {"worse": sorted(worse), "better": sorted(better)}


def write_report(c: Ctx, results: dict, meta: dict) -> tuple[Path, int, int]:
    prev_steps = c.prev.get("steps", {})
    lines = [f"# test-all {meta['tier']} run, {meta['stamp']}", "",
             f"Commit `{meta['commit']}`{' + uncommitted changes' if meta['dirty'] else ''}, "
             f"{meta['host']}, {meta['secs']:.0f}s. Previous run: {c.prev.get('stamp', 'none')}.", ""]
    new_total = fixed_total = 0
    table = ["| Step | Status | Time | Summary |", "|---|---|---|---|"]
    details = []
    for name, r in results.items():
        p = prev_steps.get(name, {})
        prev_fail = set(p.get("failures", []))
        new = [f for f in r["failures"] if f not in prev_fail] if p else list(r["failures"])
        fixed = [f for f in prev_fail if f not in r["failures"]] if r["status"] != "skip" else []
        diff = asset_diff(p.get("asset_file"), r.get("asset_file")) if r.get("asset_file") else {}
        r["new"], r["fixed"] = new, fixed
        new_total += len(new) + len(diff.get("worse", []))
        fixed_total += len(fixed) + len(diff.get("better", []))
        status = r["status"].upper() + (" (reused)" if r.get("cached") else "")
        if r["status"] == "fail" and not new and not diff.get("worse"):
            status += ", known"
        table.append(f"| {name} | {status} | {r.get('secs', 0):.0f}s | {r['summary']} |")
        block = []
        for title, items in (("New failures", new), ("Regressed assets", diff.get("worse", [])),
                             ("Still failing", [f for f in r["failures"] if f not in new]),
                             ("Fixed since last run", fixed), ("Improved assets", diff.get("better", []))):
            if items:
                block.append(f"**{title}** ({len(items)})")
                block += [f"- {x}" for x in items[: c.args.max_details]]
                if len(items) > c.args.max_details:
                    block.append(f"- ... {len(items) - c.args.max_details} more in results.json")
        for n in r.get("notes", []):
            if n and "\n" in n:
                block.append("```\n" + n + "\n```")
            elif n:
                block.append(f"- {n}")
        if block:
            details += [f"## {name}", ""] + block + [""]
    head = (f"**{new_total} new failure(s)**, {fixed_total} fixed since the last run."
            if c.prev else "First run: nothing to compare with yet.")
    lines += [head, ""] + table + [""] + details
    path = c.run_dir / "report.md"
    path.write_text("\n".join(lines))
    return path, new_total, fixed_total


def git(*args: str) -> str:
    try:
        return subprocess.run(["git", *args], cwd=ROOT, capture_output=True, text=True, check=True).stdout.strip()
    except (OSError, subprocess.CalledProcessError):
        return ""


VERBOSE = False


def main(argv: list[str] | None = None) -> int:
    global VERBOSE
    for stream in (sys.stdout, sys.stderr):  # Windows consoles default to cp1252
        if hasattr(stream, "reconfigure"):
            stream.reconfigure(encoding="utf-8", errors="replace")
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0], formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("tier", nargs="?", default="quick", choices=TIERS)
    ap.add_argument("--only", help="comma list of steps to run (others are left out)")
    ap.add_argument("--skip", help="comma list of steps to leave out")
    ap.add_argument("--force", action="store_true", help="run every step even when its inputs did not change")
    ap.add_argument("--list", action="store_true", help="show the steps of the tier and stop")
    ap.add_argument("--work", default=str(ROOT / "target" / "test-all"), help="output folder (default target/test-all)")
    ap.add_argument("--jobs", "-j", type=int, default=0, help="parallel jobs for sweeps (default: CPU count)")
    ap.add_argument("--sample", type=int, default=4, help="sample sweep: packages per file type per game (default 4)")
    ap.add_argument("--full-sweep", action="store_true", help="sweep every package of every installed game")
    ap.add_argument("--mods", help="mod folder for the nas tier (default $UNREALIZER_MODS)")
    ap.add_argument("--fuzz-secs", type=float, default=3, help="stable fuzz smoke budget (default 3)")
    ap.add_argument("--fuzz-deep-secs", type=int, default=120, help="cargo-fuzz time per target (default 120)")
    ap.add_argument("--max-validate", type=int, default=400, help="most glTF files to validate (default 400)")
    ap.add_argument("--max-details", type=int, default=30, help="lines per list in report.md")
    ap.add_argument("--no-nextest", action="store_true", help="use cargo test even if cargo-nextest is installed")
    ap.add_argument("--strict", action="store_true", help="exit 1 on any failure, not only new ones")
    ap.add_argument("--ci", action="store_true", help="GitHub Actions: annotations + step summary")
    ap.add_argument("-v", "--verbose", action="store_true", help="stream command output")
    args = ap.parse_args(argv)
    VERBOSE = args.verbose
    args.tier_index = TIERS.index(args.tier)
    only = set(filter(None, (args.only or "").split(",")))
    skipped = set(filter(None, (args.skip or "").split(",")))
    steps = [s for s in STEPS if TIERS.index(s["tier"]) <= args.tier_index
             and (not only or s["name"] in only) and s["name"] not in skipped]
    if args.list:
        for s in steps:
            print(f"{s['tier']:6} {s['name']:14} {(s['fn'].__doc__ or '').strip().splitlines()[0] if s['fn'].__doc__ else ''}")
        return 0

    work = Path(args.work).resolve()
    stamp = dt.datetime.now().strftime("%Y%m%d-%H%M%S")
    run_dir = work / "runs" / stamp
    run_dir.mkdir(parents=True, exist_ok=True)
    last_path = work / "last.json"
    prev = json.loads(last_path.read_text()) if last_path.exists() else {}
    c = Ctx(args, run_dir, prev)
    prev_steps = prev.get("steps", {})
    results: dict[str, dict] = {}
    started = time.monotonic()

    def reuse_or_run(name: str, inputs, fn) -> None:
        fp = fingerprint(name, inputs) if inputs is not None else None
        p = prev_steps.get(name)
        if fp and p and p.get("fingerprint") == fp and not args.force:
            results[name] = p | {"cached": True, "secs": 0}
            log(f"{name}: inputs unchanged since {p.get('ran', '?')}, reusing {p['status']}")
            return
        log(f"{name}: running")
        t = time.monotonic()
        try:
            r = fn(c)
        except Exception as e:  # a broken step must not hide the others
            r = Result("fail", f"step crashed: {e!r}", [f"{name}: {type(e).__name__}: {e}"])
        entry = r.to_json() | {"secs": time.monotonic() - t, "ran": stamp, "fingerprint": fp}
        if getattr(r, "asset_file", None):
            entry["asset_file"] = r.asset_file  # type: ignore[attr-defined]
        if r.status == "skip":
            entry["fingerprint"] = None  # retry once the tool or game shows up
        results[name] = entry
        log(f"{name}: {r.status.upper()} {r.summary}")

    for s in steps:
        if s["name"] == "test":
            crates = sorted(c.ws)
            stale = []
            for n in crates:
                fp = fingerprint(f"test:{n}", crate_inputs(c, n))
                p = prev_steps.get(f"test:{n}")
                if p and p.get("fingerprint") == fp and not args.force:
                    results[f"test:{n}"] = p | {"cached": True, "secs": 0}
                    log(f"test:{n}: inputs unchanged since {p.get('ran', '?')}, reusing {p['status']}")
                else:
                    stale.append((n, fp))
            if stale:
                t = time.monotonic()
                got = run_tests(c, [n for n, _ in stale])
                share = (time.monotonic() - t) / len(stale)
                for n, fp in stale:
                    results[f"test:{n}"] = got[n].to_json() | {"secs": share, "ran": stamp, "fingerprint": fp}
                    log(f"test:{n}: {got[n].status.upper()} {got[n].summary}")
            continue
        inputs = None
        if s["inputs"]:
            try:
                inputs = s["inputs"](c)
            except Exception as e:  # noqa: BLE001
                log(f"{s['name']}: could not fingerprint inputs ({e}); running")
        reuse_or_run(s["name"], inputs, s["fn"])

    meta = {"tier": args.tier, "stamp": stamp, "commit": git("rev-parse", "--short", "HEAD") or "?",
            "dirty": bool(git("status", "--porcelain", "--untracked-files=no")), "host": platform.node(),
            "secs": time.monotonic() - started}
    report, new_total, _ = write_report(c, results, meta)
    # Keep earlier results of steps this run left out, so the next diff still has them.
    merged = prev_steps | results
    doc = meta | {"steps": merged}
    (run_dir / "results.json").write_text(json.dumps(doc | {"steps": results}, indent=1))
    last_path.write_text(json.dumps(doc, indent=1))
    prune_runs(work / "runs", keep=20)

    if args.ci:
        summary = os.environ.get("GITHUB_STEP_SUMMARY")
        if summary:
            with open(summary, "a", encoding="utf-8") as f:
                f.write(report.read_text() + "\n")
        for name, r in results.items():
            for fail in r["failures"][:20]:
                print(f"::error title=test-all {name}::{fail}")
    print()
    print(report.read_text())
    print(f"\nReport: {report}")
    any_fail = any(r["status"] == "fail" for r in results.values())
    if args.strict or args.ci or not prev:
        return 1 if any_fail else 0
    return 1 if new_total else 0


def prune_runs(runs: Path, keep: int) -> None:
    dirs = sorted(p for p in runs.iterdir() if p.is_dir())
    for d in dirs[:-keep]:
        shutil.rmtree(d, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
