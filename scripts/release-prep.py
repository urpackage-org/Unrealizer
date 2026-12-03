#!/usr/bin/env python3
"""Deterministic release version check, bump, verify, and public staging helper.

Safety invariant: never runs git commit, git push, git merge, git tag, or gh
release on the source repository. (`stage` runs `stage-public-release.sh`, which
initializes a separate single-commit public copy inside `target_dir`.)
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time

SEMVER_RE = re.compile(r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$")

WORKSPACE_CRATES = (
    "unrealizer-cli",
    "unrealizer-core",
    "unrealizer-print",
    "unrealizer-viewer",
)

FORBIDDEN_STAGE_PATHS = (
    "AGENTS.md",
    "CLAUDE.md",
    "CONTEXT.md",
    "IDENTITY.md",
    "PROGRESS.md",
    "test-assets",
    "_config",
    "import",
    "stages",
    "shared",
    "work",
    ".trail",
    ".grok",
    ".canon_sync",
    ".unrealizer-scratch",
    ".worktrees",
    "docs/agents",
    "docs/superpowers",
    "scripts/ask_canon.sh",
    "scripts/audit_chars_weapons.py",
    "scripts/e2e",
    "scripts/monitor_release.py",
    "scripts/release-prep.py",
    "scripts/run_e2e_suite.py",
    "scripts/showcase_build.py",
    "scripts/showcases.json",
    "scripts/stage-public-release.sh",
    "scripts/sync_project_canon.py",
    "scripts/sync-test-assets.sh",
    "scripts/tests",
    "scripts/wait-ci.py",
)


@dataclass
class VersionSlot:
    label: str
    path: str
    version: str | None
    ok: bool
    note: str = ""


def parse_semver(value: str) -> tuple[int, int, int]:
    """Validate strict X.Y.Z semver and return numeric components."""
    m = SEMVER_RE.fullmatch(value.strip())
    if not m:
        raise ValueError(
            f"invalid version '{value}': expected X.Y.Z numeric semver without leading 'v'"
        )
    return int(m.group(1)), int(m.group(2)), int(m.group(3))


def default_root() -> Path:
    return Path(__file__).resolve().parent.parent


def _read_text(path: Path) -> str:
    return path.read_text(encoding="utf-8")


def _write_text(path: Path, text: str) -> None:
    tmp = path.with_name(f".{path.name}.{os.getpid()}.tmp")
    tmp.write_text(text, encoding="utf-8")
    try:
        os.replace(tmp, path)
    except OSError:
        tmp.unlink(missing_ok=True)
        raise


def _extract_cargo_toml_version(text: str) -> str | None:
    in_pkg = False
    for line in text.splitlines():
        stripped = line.strip()
        if stripped.startswith("["):
            in_pkg = stripped == "[workspace.package]"
            continue
        if in_pkg:
            m = re.match(r'^version\s*=\s*"([^"]+)"\s*$', stripped)
            if m:
                return m.group(1)
    return None


def _replace_cargo_toml_version(text: str, new_ver: str) -> str:
    lines = text.splitlines(keepends=True)
    in_pkg = False
    replaced = False
    out: list[str] = []
    for line in lines:
        stripped = line.strip()
        if stripped.startswith("["):
            in_pkg = stripped == "[workspace.package]"
        elif in_pkg and not replaced:
            m = re.match(r'^(\s*version\s*=\s*)"([^"]+)"(\s*(?:\r?\n)?)$', line)
            if m:
                line = f'{m.group(1)}"{new_ver}"{m.group(3)}'
                replaced = True
        out.append(line)
    if not replaced:
        raise ValueError("Cargo.toml missing [workspace.package] version")
    return "".join(out)


def _extract_cargo_lock_versions(text: str) -> dict[str, str | None]:
    versions: dict[str, str | None] = {name: None for name in WORKSPACE_CRATES}
    blocks = text.split("[[package]]")
    for block in blocks[1:]:
        name_m = re.search(r'(?m)^name\s*=\s*"([^"]+)"\s*$', block)
        if not name_m:
            continue
        name = name_m.group(1)
        if name in versions:
            ver_m = re.search(r'(?m)^version\s*=\s*"([^"]+)"\s*$', block)
            versions[name] = ver_m.group(1) if ver_m else None
    return versions


def _check_readme(text: str) -> tuple[str | None, str]:
    badges = re.findall(r"release-v([0-9]+\.[0-9]+\.[0-9]+)-FFB61C", text)
    alts = re.findall(r'alt="Release v([0-9]+\.[0-9]+\.[0-9]+)"', text)
    tags = re.findall(r"releases/tag/v([0-9]+\.[0-9]+\.[0-9]+)", text)
    if not badges or not alts or not tags:
        return None, "missing one of badge, alt, or releases/tag link"
    all_found = badges + alts + tags
    if len(set(all_found)) != 1:
        return None, f"internal README mismatch: badges={badges}, alts={alts}, tags={tags}"
    return all_found[0], ""


def _replace_readme(text: str, new_ver: str) -> str:
    patterns = [
        (r"(release-v)([0-9]+\.[0-9]+\.[0-9]+)(-FFB61C)", rf"\g<1>{new_ver}\g<3>"),
        (r'(alt="Release v)([0-9]+\.[0-9]+\.[0-9]+)(")', rf"\g<1>{new_ver}\g<3>"),
        (r"(releases/tag/v)([0-9]+\.[0-9]+\.[0-9]+)", rf"\g<1>{new_ver}"),
    ]
    out = text
    for pat, repl in patterns:
        out, count = re.subn(pat, repl, out, count=1)
        if count != 1:
            raise ValueError(f"README.md pattern not found: {pat}")
    return out


def _extract_blender_manifest_version(text: str) -> str | None:
    m = re.search(r'(?m)^version\s*=\s*"([^"]+)"\s*$', text)
    return m.group(1) if m else None


def _replace_blender_manifest_version(text: str, new_ver: str) -> str:
    out, count = re.subn(
        r'(?m)^(version\s*=\s*)"([^"]+)"(\s*)$',
        rf'\g<1>"{new_ver}"\g<3>',
        text,
        count=1,
    )
    if count != 1:
        raise ValueError("blender_manifest.toml missing version line")
    return out


def _extract_blender_init_version(text: str) -> str | None:
    m = re.search(r'"version"\s*:\s*\(\s*([0-9]+)\s*,\s*([0-9]+)\s*,\s*([0-9]+)\s*\)', text)
    if not m:
        return None
    return f"{m.group(1)}.{m.group(2)}.{m.group(3)}"


def _replace_blender_init_version(text: str, new_ver: str) -> str:
    maj, min_, pat = parse_semver(new_ver)
    out, count = re.subn(
        r'("version"\s*:\s*\()\s*[0-9]+\s*,\s*[0-9]+\s*,\s*[0-9]+\s*(\))',
        rf"\g<1>{maj}, {min_}, {pat}\g<2>",
        text,
        count=1,
    )
    if count != 1:
        raise ValueError("blender/__init__.py missing bl_info version tuple")
    return out


def _extract_banner_svg_version(text: str) -> str | None:
    m = re.search(r">v([0-9]+\.[0-9]+\.[0-9]+)\s*//\s*GPL-3\.0<", text)
    return m.group(1) if m else None


def _replace_banner_svg_version(text: str, new_ver: str) -> str:
    out, count = re.subn(
        r"(>v)([0-9]+\.[0-9]+\.[0-9]+)(\s*//\s*GPL-3\.0<)",
        rf"\g<1>{new_ver}\g<3>",
        text,
        count=1,
    )
    if count != 1:
        raise ValueError("docs/assets/unrealizer-banner.svg missing version text")
    return out


def collect_slots(root: Path, include_lock: bool = True) -> list[VersionSlot]:
    slots: list[VersionSlot] = []

    cargo_path = root / "Cargo.toml"
    if cargo_path.is_file():
        ver = _extract_cargo_toml_version(_read_text(cargo_path))
        slots.append(VersionSlot("Cargo.toml [workspace.package]", "Cargo.toml", ver, ver is not None))
    else:
        slots.append(VersionSlot("Cargo.toml [workspace.package]", "Cargo.toml", None, False, "missing"))

    if include_lock:
        lock_path = root / "Cargo.lock"
        if lock_path.is_file():
            lock_vers = _extract_cargo_lock_versions(_read_text(lock_path))
            for crate in WORKSPACE_CRATES:
                v = lock_vers.get(crate)
                slots.append(VersionSlot(f"Cargo.lock ({crate})", "Cargo.lock", v, v is not None))
        else:
            slots.append(VersionSlot("Cargo.lock", "Cargo.lock", None, False, "missing"))

    readme_path = root / "README.md"
    if readme_path.is_file():
        ver, note = _check_readme(_read_text(readme_path))
        slots.append(VersionSlot("README.md (badge/alt/link)", "README.md", ver, ver is not None, note))
    else:
        slots.append(VersionSlot("README.md (badge/alt/link)", "README.md", None, False, "missing"))

    manifest_rel = "blender/unrealizer_import/blender_manifest.toml"
    manifest_path = root / manifest_rel
    if manifest_path.is_file():
        ver = _extract_blender_manifest_version(_read_text(manifest_path))
        slots.append(VersionSlot("blender_manifest.toml", manifest_rel, ver, ver is not None))
    else:
        slots.append(VersionSlot("blender_manifest.toml", manifest_rel, None, False, "missing"))

    init_rel = "blender/unrealizer_import/__init__.py"
    init_path = root / init_rel
    if init_path.is_file():
        ver = _extract_blender_init_version(_read_text(init_path))
        slots.append(VersionSlot("blender_import __init__.py", init_rel, ver, ver is not None))
    else:
        slots.append(VersionSlot("blender_import __init__.py", init_rel, None, False, "missing"))

    svg_rel = "docs/assets/unrealizer-banner.svg"
    svg_path = root / svg_rel
    if svg_path.is_file():
        ver = _extract_banner_svg_version(_read_text(svg_path))
        slots.append(VersionSlot("unrealizer-banner.svg", svg_rel, ver, ver is not None))
    else:
        slots.append(VersionSlot("unrealizer-banner.svg", svg_rel, None, False, "missing"))

    return slots


def evaluate_slots(slots: list[VersionSlot]) -> tuple[bool, str | None, list[VersionSlot]]:
    """Determine consensus semver across slots and mark mismatches."""
    cargo_ver = next((s.version for s in slots if s.path == "Cargo.toml" and s.version), None)
    target = cargo_ver or next((s.version for s in slots if s.version), None)

    valid_target = None
    if target is not None:
        try:
            parse_semver(target)
            valid_target = target
        except ValueError:
            valid_target = None

    all_ok = valid_target is not None
    for slot in slots:
        if not slot.ok or slot.version is None:
            slot.ok = False
            all_ok = False
        elif valid_target is None:
            slot.ok = False
            slot.note = slot.note or "invalid semver"
            all_ok = False
        elif slot.version != valid_target:
            slot.ok = False
            slot.note = f"expected {valid_target}, found {slot.version}"
            all_ok = False
        else:
            try:
                parse_semver(slot.version)
            except ValueError:
                slot.ok = False
                slot.note = "invalid semver"
                all_ok = False
    return all_ok, valid_target, slots


def print_check_table(slots: list[VersionSlot]) -> None:
    w_label = max(len(s.label) for s in slots)
    w_ver = max(len(s.version or "-") for s in slots)
    for s in slots:
        status = "OK" if s.ok else "MISMATCH"
        ver = s.version or "-"
        note = f"  ({s.note})" if s.note else ""
        print(f"[{status:8}] {s.label:<{w_label}}  {ver:<{w_ver}}{note}")


def cmd_check(root: Path, include_lock: bool = True) -> int:
    slots = collect_slots(root, include_lock=include_lock)
    ok, target, evaluated = evaluate_slots(slots)
    print_check_table(evaluated)
    if ok:
        print(f"Version check passed: {target}")
        return 0
    print("Version check failed.", file=sys.stderr)
    return 1


def cmd_bump(root: Path, version: str, dry_run: bool, skip_cargo: bool) -> int:
    try:
        parse_semver(version)
    except ValueError as exc:
        print(f"Error: {exc}", file=sys.stderr)
        return 2

    updates: list[tuple[Path, str, str]] = []
    targets = [
        (root / "Cargo.toml", _replace_cargo_toml_version),
        (root / "README.md", _replace_readme),
        (root / "blender/unrealizer_import/blender_manifest.toml", _replace_blender_manifest_version),
        (root / "blender/unrealizer_import/__init__.py", _replace_blender_init_version),
        (root / "docs/assets/unrealizer-banner.svg", _replace_banner_svg_version),
    ]

    for path, updater in targets:
        if not path.is_file():
            print(f"Error: missing version target {path}", file=sys.stderr)
            return 1
        old_text = _read_text(path)
        try:
            new_text = updater(old_text, version)
        except ValueError as exc:
            print(f"Error: {exc}", file=sys.stderr)
            return 1
        updates.append((path, old_text, new_text))

    for path, old_text, new_text in updates:
        rel = path.relative_to(root)
        state = "unchanged" if old_text == new_text else ("would update" if dry_run else "updated")
        print(f"[{state:12}] {rel} -> {version}")
        if not dry_run and old_text != new_text:
            _write_text(path, new_text)

    if dry_run:
        print("Dry run complete; no files modified.")
        return 0

    if not skip_cargo:
        print("Refreshing Cargo.lock with `cargo check --workspace --offline`...")
        res = subprocess.run(
            ["cargo", "check", "--workspace", "--offline"],
            cwd=root,
            check=False,
        )
        if res.returncode != 0:
            print(
                "Error: source files were updated, but `cargo check` failed; Cargo.lock may be stale.",
                file=sys.stderr,
            )
            return res.returncode

    return cmd_check(root, include_lock=not skip_cargo)


def _run_step(cmd: list[str], cwd: Path, label: str) -> int:
    print(f"==> {label}: {' '.join(cmd)}")
    res = subprocess.run(cmd, cwd=cwd, check=False)
    if res.returncode != 0:
        print(f"Step failed ({res.returncode}): {label}", file=sys.stderr)
    return res.returncode


def cmd_verify(root: Path, skip_tests: bool) -> int:
    steps: list[tuple[list[str], str]] = [
        (["cargo", "fmt", "--all", "--check"], "Rust formatting"),
    ]
    if not skip_tests:
        steps.append((["cargo", "test", "--workspace", "--offline"], "Workspace tests"))

    for cmd, label in steps:
        rc = _run_step(cmd, root, label)
        if rc != 0:
            return rc

    print("==> Version sync check")
    if cmd_check(root, include_lock=True) != 0:
        return 1

    if shutil.which("privacy-scan"):
        rc = _run_step(
            ["privacy-scan", str(root), "--git-diff", "origin/main"],
            root,
            "Privacy scan (--git-diff origin/main)",
        )
        if rc != 0:
            return rc
    else:
        print("[SKIP] privacy-scan not found on PATH")

    print("All release verification checks passed.")
    return 0


def cmd_stage(root: Path, target_dir: Path) -> int:
    target_dir = target_dir.resolve()
    if target_dir == root or root in target_dir.parents:
        print(f"Error: target_dir must live outside repo root ({root}): {target_dir}", file=sys.stderr)
        return 2
    stage_script = root / "scripts/stage-public-release.sh"
    if not stage_script.is_file():
        print(f"Error: missing {stage_script}", file=sys.stderr)
        return 1

    rc = _run_step(["bash", str(stage_script), str(target_dir)], root, "Stage public release copy")
    if rc != 0:
        return rc

    leaks = [rel for rel in FORBIDDEN_STAGE_PATHS if (target_dir / rel).exists()]
    if leaks:
        print("Error: forbidden internal paths leaked into staged copy:", file=sys.stderr)
        for rel in leaks:
            print(f"  - {rel}", file=sys.stderr)
        return 1
    print(f"Forbidden path check passed ({len(FORBIDDEN_STAGE_PATHS)} verified absent).")

    if shutil.which("privacy-scan"):
        rc = _run_step(["privacy-scan", str(target_dir)], root, "Privacy scan (staged copy)")
        if rc != 0:
            return rc
    else:
        print("[SKIP] privacy-scan not found on PATH")

    print(f"Clean public stage verified at {target_dir}")
    return 0


def default_hub_dir() -> Path:
    return Path.home() / "Projects/urpackage.github.io"


HUB_HTML_RULES: tuple[tuple[str, str, Any], ...] = (
    (
        "tag badge",
        r"UNREALIZER v(\d+\.\d+\.\d+)",
        lambda v: f"UNREALIZER v{v}",
    ),
    (
        "release tag URL",
        r"https://github\.com/urpackage-org/Unrealizer/releases/tag/v(\d+\.\d+\.\d+)",
        lambda v: f"https://github.com/urpackage-org/Unrealizer/releases/tag/v{v}",
    ),
    (
        "download button",
        r"(https://github\.com/urpackage-org/Unrealizer/releases/tag/v\d+\.\d+\.\d+\"[^>]*>Download )v(\d+\.\d+\.\d+)",
        None,
    ),
    (
        "channel blurb",
        r"Unrealizer v(\d+\.\d+\.\d+) installers",
        lambda v: f"Unrealizer v{v} installers",
    ),
    (
        "artifact URL",
        r"https://github\.com/urpackage-org/Unrealizer/releases/download/v(\d+\.\d+\.\d+)/unrealizer-(\d+\.\d+\.\d+)-",
        lambda v: f"https://github.com/urpackage-org/Unrealizer/releases/download/v{v}/unrealizer-{v}-",
    ),
    (
        "alt version",
        r"Unrealizer (\d+\.\d+\.\d+) ",
        lambda v: f"Unrealizer {v} ",
    ),
    (
        "checksum URL",
        r"https://github\.com/urpackage-org/Unrealizer/releases/download/v(\d+\.\d+\.\d+)/SHA256SUMS\.txt",
        lambda v: f"https://github.com/urpackage-org/Unrealizer/releases/download/v{v}/SHA256SUMS.txt",
    ),
    (
        "downloads label",
        r"Unrealizer v(\d+\.\d+\.\d+) direct downloads",
        lambda v: f"Unrealizer v{v} direct downloads",
    ),
)

HUB_JS_RULES: tuple[tuple[str, str, Any], ...] = (
    (
        "alt version",
        r"Unrealizer (\d+\.\d+\.\d+) ",
        lambda v: f"Unrealizer {v} ",
    ),
)


def _extract_versions(text: str, rules: tuple[tuple[str, str, Any], ...]) -> tuple[set[str], list[str]]:
    found: set[str] = set()
    errors: list[str] = []
    for label, pat, _ in rules:
        matches = re.findall(pat, text)
        if not matches:
            errors.append(f"missing hub pattern: {label}")
            continue
        vals: set[str] = set()
        for m in matches:
            if isinstance(m, tuple):
                # e.g., download button captures prefix + version, or artifact captures v1 + v2
                if label == "download button":
                    vals.add(m[-1])
                else:
                    vals.update(m)
            else:
                vals.add(m)
        if len(vals) > 1:
            errors.append(f"multiple versions in hub {label}: {sorted(vals)}")
        found |= vals
    return found, errors


def _hub_texts_ok(html: str, js: str, expected: str | None = None) -> tuple[bool, list[str], set[str]]:
    errors: list[str] = []
    found_html, err_html = _extract_versions(html, HUB_HTML_RULES)
    found_js, err_js = _extract_versions(js, HUB_JS_RULES)
    errors.extend(err_html)
    errors.extend(f"app.js {e}" for e in err_js)
    found = found_html | found_js

    if not found:
        errors.append("no Unrealizer versions detected in Mod Hub")
    elif len(found) != 1:
        errors.append(f"inconsistent versions across Mod Hub files: {sorted(found)}")
    elif expected is not None and found != {expected}:
        errors.append(f"expected hub version {expected}, found {sorted(found)}")
    return not errors, errors, found


def _hub_targets_ok(hub_dir: Path, expected: str | None = None) -> tuple[bool, list[str], set[str]]:
    index_path = hub_dir / "index.html"
    app_path = hub_dir / "app.js"
    if not index_path.is_file() or not app_path.is_file():
        return False, [f"missing index.html or app.js in {hub_dir}"], set()

    html = _read_text(index_path)
    js = _read_text(app_path)
    ok, errors, found = _hub_texts_ok(html, js, expected=expected)
    for rel in re.findall(r'assets/img/[^"\']+', f"{html}\n{js}"):
        if not (hub_dir / rel).is_file():
            errors.append(f"missing referenced image: {rel}")
    return not errors and ok, errors, found


def cmd_hub_check(hub_dir: Path, expected: str | None = None) -> int:
    hub_dir = hub_dir.expanduser().resolve()
    ok, errors, found = _hub_targets_ok(hub_dir, expected=expected)
    if not ok:
        for err in errors:
            print(f"Error: {err}", file=sys.stderr)
        return 1
    if shutil.which("privacy-scan"):
        # Run from Unrealizer root so git author matches local privacy-scan expectations rather than `urpackage`.
        rc = _run_step(["privacy-scan", str(hub_dir)], default_root(), "Privacy scan (Mod Hub)")
        if rc != 0:
            return rc
    else:
        print("[SKIP] privacy-scan not found on PATH")
    ver = next(iter(found)) if found else "?"
    print(f"Mod Hub check passed: v{ver} ({hub_dir})")
    return 0


def _apply_hub_rules(text: str, version: str, rules: tuple[tuple[str, str, Any], ...]) -> str:
    updated = text
    for label, pat, repl in rules:
        if label == "download button":
            updated = re.sub(pat, lambda m: f"{m.group(1)}v{version}", updated)
        else:
            assert repl is not None
            updated = re.sub(pat, repl(version), updated)
    return updated


def cmd_hub_bump(hub_dir: Path, version: str, dry_run: bool = False) -> int:
    try:
        parse_semver(version)
    except ValueError as exc:
        print(f"Error: {exc}", file=sys.stderr)
        return 2
    hub_dir = hub_dir.expanduser().resolve()
    index_path = hub_dir / "index.html"
    app_path = hub_dir / "app.js"
    if not index_path.is_file() or not app_path.is_file():
        print(f"Error: missing index.html or app.js in {hub_dir}", file=sys.stderr)
        return 1
    old_html = _read_text(index_path)
    old_js = _read_text(app_path)
    new_html = _apply_hub_rules(old_html, version, HUB_HTML_RULES)
    new_js = _apply_hub_rules(old_js, version, HUB_JS_RULES)
    ok, errors, _ = _hub_texts_ok(new_html, new_js, expected=version)
    if not ok:
        for err in errors:
            print(f"Error: {err}", file=sys.stderr)
        return 1
    for path, old, new in ((index_path, old_html, new_html), (app_path, old_js, new_js)):
        state = "unchanged" if old == new else ("would update" if dry_run else "updated")
        print(f"[{state:12}] {path.name} -> {version}")
        if not dry_run and old != new:
            _write_text(path, new)
    if dry_run:
        return 0
    return cmd_hub_check(hub_dir, expected=version)


def _check_no_symlinks(directory: Path) -> list[str]:
    bad: list[str] = []
    for item in directory.rglob("*"):
        if item.name == ".git" or ".git" in item.parts:
            continue
        if item.is_symlink():
            bad.append(str(item.relative_to(directory)))
    return bad


def cmd_public_sync(root: Path, target_dir: Path, public_url: str, source_stage: Path | None = None) -> int:
    """Prepare a clean public repo clone synced from staged release files without committing or pushing."""
    target_dir = target_dir.expanduser().resolve()
    if target_dir == root or root in target_dir.parents:
        print(f"Error: target_dir must live outside repo root ({root}): {target_dir}", file=sys.stderr)
        return 2
    if target_dir.exists():
        print(f"Error: target_dir already exists: {target_dir}", file=sys.stderr)
        return 1
    if not shutil.which("privacy-scan"):
        print("Error: privacy-scan is required on PATH for public-sync", file=sys.stderr)
        return 1

    with tempfile.TemporaryDirectory(prefix="unrealizer-stage-sync-") as tmp:
        stage_dir = source_stage.expanduser().resolve() if source_stage else (Path(tmp) / "staged")
        if source_stage is None:
            rc = cmd_stage(root, stage_dir)
            if rc != 0:
                return rc
        else:
            if not stage_dir.is_dir():
                print(f"Error: source stage missing: {stage_dir}", file=sys.stderr)
                return 1
            leaks = [rel for rel in FORBIDDEN_STAGE_PATHS if (stage_dir / rel).exists()]
            if leaks:
                print(f"Error: forbidden paths in source stage: {leaks}", file=sys.stderr)
                return 1
            if _run_step(["privacy-scan", str(stage_dir)], root, "Privacy scan (supplied stage)") != 0:
                return 1

        syms = _check_no_symlinks(stage_dir)
        if syms:
            print(f"Error: symlinks disallowed in staged public tree: {syms}", file=sys.stderr)
            return 1

        clone = subprocess.run(
            ["git", "clone", "--branch", "main", "--single-branch", "--", public_url, str(target_dir)],
            capture_output=True,
            text=True,
            check=False,
        )
        if clone.returncode != 0:
            shutil.rmtree(target_dir, ignore_errors=True)
            print(f"Error cloning {public_url}: {(clone.stderr or clone.stdout).strip()}", file=sys.stderr)
            return clone.returncode or 1

        try:
            for item in list(target_dir.iterdir()):
                if item.name == ".git":
                    continue
                if item.is_symlink() or not item.is_dir():
                    item.unlink()
                else:
                    shutil.rmtree(item)
            for item in stage_dir.iterdir():
                if item.name == ".git":
                    continue
                dst = target_dir / item.name
                if item.is_dir():
                    shutil.copytree(item, dst, symlinks=True)
                else:
                    shutil.copy2(item, dst)

            leaks = [rel for rel in FORBIDDEN_STAGE_PATHS if (target_dir / rel).exists()]
            if leaks:
                raise RuntimeError(f"forbidden internal paths leaked into {target_dir}: {leaks}")
            if _run_step(["privacy-scan", str(target_dir)], target_dir, "Privacy scan (public sync)") != 0:
                raise RuntimeError("privacy-scan failed on synced clone")
            # Set after the scan (privacy-scan flags the clone's own git user.name).
            # Commits made in this clone must carry the public identity, never the
            # machine's global git user (that would publish a personal account name).
            for key, env, default in (
                ("user.name", "PUBLIC_AUTHOR_NAME", "urpackage"),
                ("user.email", "PUBLIC_AUTHOR_EMAIL", "308992349+urpackage@users.noreply.github.com"),
            ):
                subprocess.run(
                    ["git", "-C", str(target_dir), "config", key, os.environ.get(env, default)],
                    check=True,
                )
        except Exception as exc:
            shutil.rmtree(target_dir, ignore_errors=True)
            print(f"Error: {exc}", file=sys.stderr)
            return 1

    print(f"Public clone ready at {target_dir}. Review `git -C {target_dir} status` then commit/tag/push when ready.")
    return 0


def cmd_tidy(
    root: Path,
    tmp_root: Path,
    dry_run: bool = False,
    min_age_secs: int = 3600,
    allow_custom_tmp: bool = False,
) -> int:
    """Remove stale `unrealizer-*` temp entries and script `__pycache__` folders safely."""
    tmp_root = tmp_root.expanduser().resolve()
    sys_tmp = Path(tempfile.gettempdir()).resolve()
    if not allow_custom_tmp and tmp_root != sys_tmp and sys_tmp not in tmp_root.parents:
        print(
            f"Error: --tmp-root must live inside {sys_tmp} unless --force-tmp-root is passed: {tmp_root}",
            file=sys.stderr,
        )
        return 2

    now = time.time()
    uid = os.getuid() if hasattr(os, "getuid") else None
    removed_tmp = 0
    if tmp_root.is_dir():
        for entry in sorted(tmp_root.glob("unrealizer-*")):
            if entry.is_symlink():
                continue
            try:
                st = entry.lstat()
            except OSError:
                continue
            if uid is not None and st.st_uid != uid:
                continue
            if min_age_secs > 0 and (now - st.st_mtime) < min_age_secs:
                continue
            if dry_run:
                removed_tmp += 1
                continue
            if entry.is_dir():
                shutil.rmtree(entry, ignore_errors=True)
            else:
                entry.unlink(missing_ok=True)
            if not entry.exists():
                removed_tmp += 1

    removed_cache = 0
    for rel in ("scripts/__pycache__", "scripts/e2e/__pycache__", "scripts/tests/__pycache__"):
        cache = root / rel
        if cache.exists() and not cache.is_symlink():
            if dry_run:
                removed_cache += 1
            else:
                shutil.rmtree(cache, ignore_errors=True)
                if not cache.exists():
                    removed_cache += 1

    verb = "Would remove" if dry_run else "Removed"
    print(f"{verb} {removed_tmp} unrealizer-* temp entry(ies) in {tmp_root} and {removed_cache} __pycache__ dir(s).")
    return 0


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Deterministic Unrealizer release preparation helper (never commits/pushes/tags)."
    )
    sub = parser.add_subparsers(dest="command", required=True)

    for name, help_text in (
        ("check", "Verify all 6 version files match the same X.Y.Z semver."),
        ("bump", "Update version files to X.Y.Z and refresh Cargo.lock."),
        ("verify", "Run fmt, tests, version check, and privacy scan."),
        ("stage", "Run stage-public-release.sh, verify exclusions, and run privacy scan."),
        ("hub-check", "Verify Mod Hub version tags, image assets, and privacy scan."),
        ("hub-bump", "Update Mod Hub (urpackage.github.io) version strings cleanly."),
        ("public-sync", "Clone urpackage-org/Unrealizer main and overlay a clean public stage."),
        ("tidy", "Clean stale unrealizer-* temp files and script __pycache__ dirs."),
    ):
        sp = sub.add_parser(name, help=help_text)
        sp.add_argument(
            "--root",
            type=Path,
            default=default_root(),
            help="Repository root (defaults to parent of scripts/).",
        )
        if name == "bump":
            sp.add_argument("version", help="New semantic version X.Y.Z (without leading 'v').")
            sp.add_argument(
                "--dry-run",
                action="store_true",
                help="Preview edits without writing files or running cargo.",
            )
            sp.add_argument(
                "--skip-cargo",
                action="store_true",
                help="Skip `cargo check --workspace --offline` and Cargo.lock verification.",
            )
        elif name == "verify":
            sp.add_argument(
                "--skip-tests",
                action="store_true",
                help="Skip `cargo test --workspace --offline`.",
            )
        elif name == "stage":
            sp.add_argument("target_dir", type=Path, help="Non-existent directory for staged public repo.")
        elif name == "hub-check":
            sp.add_argument("--hub-dir", type=Path, default=default_hub_dir())
            sp.add_argument("--expected", default=None)
        elif name == "hub-bump":
            sp.add_argument("version", help="New semantic version X.Y.Z (without leading 'v').")
            sp.add_argument("--hub-dir", type=Path, default=default_hub_dir())
            sp.add_argument("--dry-run", action="store_true")
        elif name == "public-sync":
            sp.add_argument("target_dir", type=Path, help="Non-existent directory for synced public repo clone.")
            sp.add_argument("--public-url", default="https://github.com/urpackage-org/Unrealizer.git")
            sp.add_argument("--source-stage", type=Path, default=None)
        elif name == "tidy":
            sp.add_argument("--tmp-root", type=Path, default=Path(tempfile.gettempdir()))
            sp.add_argument("--min-age-secs", type=int, default=3600)
            sp.add_argument("--force-tmp-root", action="store_true")
            sp.add_argument("--dry-run", action="store_true")

    return parser


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    root = args.root.resolve()
    if args.command == "check":
        return cmd_check(root)
    if args.command == "bump":
        return cmd_bump(root, args.version, dry_run=args.dry_run, skip_cargo=args.skip_cargo)
    if args.command == "verify":
        return cmd_verify(root, skip_tests=args.skip_tests)
    if args.command == "stage":
        return cmd_stage(root, args.target_dir.resolve())
    if args.command == "hub-check":
        return cmd_hub_check(args.hub_dir, expected=args.expected)
    if args.command == "hub-bump":
        return cmd_hub_bump(args.hub_dir, args.version, dry_run=args.dry_run)
    if args.command == "public-sync":
        return cmd_public_sync(root, args.target_dir, public_url=args.public_url, source_stage=args.source_stage)
    if args.command == "tidy":
        return cmd_tidy(
            root,
            args.tmp_root,
            dry_run=args.dry_run,
            min_age_secs=args.min_age_secs,
            allow_custom_tmp=args.force_tmp_root,
        )
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
