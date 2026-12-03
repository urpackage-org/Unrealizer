#!/usr/bin/env python3
"""Deterministic showcase recipe builder, normal checker, contact sheet, and hub exporter.

Full builds mix recipes inside a TemporaryDirectory so intermediates never leak
into the workspace, render 1920x1080 PNGs into `docs/showcases/`, and rebuild
`docs/recipes/examples/index.html`. `--preview` renders 640x360 into an isolated
preview folder and never touches tracked showcase images.
"""

from __future__ import annotations

import argparse
import json
import math
import os
from pathlib import Path, PurePosixPath
import shutil
import struct
import subprocess
import sys
import tempfile
from typing import Any

VALID_GROUPS = ("characters", "weapons")


def default_root() -> Path:
    return Path(__file__).resolve().parent.parent


def _is_safe_segment(value: Any, field: str) -> str:
    text = str(value)
    if not text or "/" in text or "\\" in text or text in (".", ".."):
        raise ValueError(f"manifest field '{field}' must be a single path segment: {value!r}")
    return text


def _validate_recipe_path(root: Path, recipe_rel: Any) -> str:
    text = str(recipe_rel)
    p = PurePosixPath(text)
    if not text or p.is_absolute() or ".." in p.parts or p.parts[:2] != ("docs", "recipes"):
        raise ValueError(f"manifest recipe must stay inside docs/recipes/: {recipe_rel!r}")
    resolved = (root / text).resolve()
    recipes_root = (root / "docs/recipes").resolve()
    if recipes_root not in resolved.parents:
        raise ValueError(f"manifest recipe escapes docs/recipes/: {recipe_rel!r}")
    return text


def load_manifest(root: Path, manifest_path: Path | None = None) -> list[dict[str, Any]]:
    """Load and validate showcase manifest entries from `scripts/showcases.json`."""
    path = manifest_path or (root / "scripts/showcases.json")
    data = json.loads(path.read_text(encoding="utf-8"))
    items = data.get("items")
    if not isinstance(items, list) or not items:
        raise ValueError(f"manifest {path} must define a non-empty 'items' list")
    required = ("slug", "group", "recipe", "gltf", "style", "shot", "orbit", "title", "subtitle")
    for idx, item in enumerate(items):
        missing = [k for k in required if k not in item]
        if missing:
            raise ValueError(f"manifest item {idx} missing fields: {', '.join(missing)}")
        _is_safe_segment(item["slug"], "slug")
        _is_safe_segment(item["gltf"], "gltf")
        if item["group"] not in VALID_GROUPS:
            raise ValueError(f"manifest item {idx} invalid group: {item['group']!r}")
        _validate_recipe_path(root, item["recipe"])
    return items


def find_unrealizer_bin(root: Path) -> str:
    """Locate the release CLI binary first, then fall back to PATH."""
    rel = root / "target/release/unrealizer"
    if rel.is_file() and os.access(rel, os.X_OK):
        return str(rel)
    found = shutil.which("unrealizer")
    if found:
        return found
    raise FileNotFoundError("could not find target/release/unrealizer or 'unrealizer' on PATH")


def measure_gltf_outward_normals(gltf_path: Path) -> list[tuple[str, int, float]]:
    """Measure per-primitive percentage of triangles whose stored normal agrees with winding."""
    doc = json.loads(gltf_path.read_text(encoding="utf-8"))
    uri = doc["buffers"][0]["uri"]
    if uri.startswith("data:"):
        raise ValueError("embedded data: glTF buffers are not supported by measure_gltf_outward_normals")
    bin_data = (gltf_path.parent / uri).read_bytes()

    def read_acc(idx: int) -> list[Any]:
        acc = doc["accessors"][idx]
        bv = doc["bufferViews"][acc["bufferView"]]
        off = bv.get("byteOffset", 0) + acc.get("byteOffset", 0)
        ncomp = {"SCALAR": 1, "VEC2": 2, "VEC3": 3, "VEC4": 4}[acc["type"]]
        fmt = {5126: "f", 5125: "I", 5123: "H", 5121: "B"}[acc["componentType"]]
        stride = bv.get("byteStride", ncomp * struct.calcsize(fmt))
        return [
            vals[0] if ncomp == 1 else vals
            for i in range(acc["count"])
            for vals in [struct.unpack_from(f"<{ncomp}{fmt}", bin_data, off + i * stride)]
        ]

    report: list[tuple[str, int, float]] = []
    materials = doc.get("materials", [])
    for pi, prim in enumerate(doc["meshes"][0]["primitives"]):
        attrs = prim["attributes"]
        if "POSITION" not in attrs or "NORMAL" not in attrs or "indices" not in prim:
            continue
        pos = read_acc(attrs["POSITION"])
        nrm = read_acc(attrs["NORMAL"])
        idx = read_acc(prim["indices"])
        outward = 0
        total = 0
        for i in range(0, len(idx) - 2, 3):
            a, b, c = idx[i], idx[i + 1], idx[i + 2]
            pa, pb, pc = pos[a], pos[b], pos[c]
            ab = (pb[0] - pa[0], pb[1] - pa[1], pb[2] - pa[2])
            ac = (pc[0] - pa[0], pc[1] - pa[1], pc[2] - pa[2])
            fn = (
                ab[1] * ac[2] - ab[2] * ac[1],
                ab[2] * ac[0] - ab[0] * ac[2],
                ab[0] * ac[1] - ab[1] * ac[0],
            )
            fl = math.sqrt(fn[0] ** 2 + fn[1] ** 2 + fn[2] ** 2)
            if fl < 1e-8:
                continue
            total += 1
            an = nrm[a]
            if (fn[0] * an[0] + fn[1] * an[1] + fn[2] * an[2]) / fl > 0.0:
                outward += 1
        mat_idx = prim.get("material")
        mat_name = (
            materials[mat_idx].get("name", f"prim_{pi}")
            if mat_idx is not None and mat_idx < len(materials)
            else f"prim_{pi}"
        )
        pct = 100.0 * outward / max(1, total)
        report.append((mat_name, total, pct))
    return report


def cmd_check(root: Path, manifest_path: Path | None = None) -> int:
    items = load_manifest(root, manifest_path)
    binary = find_unrealizer_bin(root)
    examples_dir = root / "docs/recipes/examples"
    recipes = sorted(examples_dir.glob("*.recipe.json"))
    if not recipes:
        print(f"Error: no recipes found in {examples_dir}", file=sys.stderr)
        return 1
    for item in items:
        rec = root / item["recipe"]
        if not rec.is_file():
            print(f"Error: manifest recipe missing on disk: {item['recipe']}", file=sys.stderr)
            return 1
    for rec in recipes:
        res = subprocess.run([binary, "recipe", "check", str(rec)], capture_output=True, text=True)
        if res.returncode != 0:
            print(f"FAIL {rec.name}: {(res.stderr or res.stdout).strip()}", file=sys.stderr)
            return res.returncode or 1
    missing_pngs = [
        str((root / "docs/showcases" / item["group"] / f"{item['slug']}.png").relative_to(root))
        for item in items
        if not (root / "docs/showcases" / item["group"] / f"{item['slug']}.png").is_file()
    ]
    if missing_pngs:
        print("Error: missing showcase PNGs:", ", ".join(missing_pngs), file=sys.stderr)
        return 1
    print(f"Showcase check OK: {len(recipes)} recipes checked, {len(items)} PNGs present.")
    return 0


def cmd_build(
    root: Path,
    only: list[str] | None,
    preview: bool,
    preview_dir: Path | None,
    no_gallery: bool,
    check_normals: bool,
    manifest_path: Path | None = None,
) -> int:
    items = load_manifest(root, manifest_path)
    if only is not None and len(only) == 0:
        print("Error: --only requires at least one showcase slug", file=sys.stderr)
        return 2
    if only:
        by_slug = {i["slug"]: i for i in items}
        unknown = [s for s in only if s not in by_slug]
        if unknown:
            print(f"Error: unknown showcase slug(s): {', '.join(unknown)}", file=sys.stderr)
            return 2
        items = [by_slug[s] for s in only]

    out_base: Path | None = None
    if preview:
        if preview_dir is None:
            out_base = Path(tempfile.mkdtemp(prefix="unrealizer-showcase-preview-"))
        else:
            out_base = preview_dir.expanduser().resolve()
            showcases_root = (root / "docs/showcases").resolve()
            if out_base == showcases_root or showcases_root in out_base.parents:
                print("Error: --preview-dir must live outside docs/showcases", file=sys.stderr)
                return 2
            out_base.mkdir(parents=True, exist_ok=True)

    binary = find_unrealizer_bin(root)
    width, height, ss = ("640", "360", "1") if preview else ("1920", "1080", "2")

    with tempfile.TemporaryDirectory(prefix="unrealizer-showcase-build-") as tmp:
        work = Path(tmp)
        for item in items:
            slug = item["slug"]
            recipe = root / item["recipe"]
            mdir = work / slug
            mix = subprocess.run([binary, "mix", str(recipe), "-o", str(mdir)], capture_output=True, text=True)
            if mix.returncode != 0:
                print(f"Mix failed for {slug}: {(mix.stderr or mix.stdout).strip()}", file=sys.stderr)
                return mix.returncode or 1
            gltf = mdir / item["gltf"]
            if not gltf.is_file():
                print(f"Error: expected {gltf.name} after mixing {slug}", file=sys.stderr)
                return 1
            if check_normals:
                for mat, tris, pct in measure_gltf_outward_normals(gltf):
                    if tris >= 20 and pct < 90.0:
                        print(f"Error: {slug} {mat} outward normals too low ({pct:.1f}%)", file=sys.stderr)
                        return 1

            if preview:
                assert out_base is not None
                out_png = out_base / f"{slug}-preview.png"
            else:
                out_png = root / "docs/showcases" / item["group"] / f"{slug}.png"
            out_png.parent.mkdir(parents=True, exist_ok=True)
            cmd = [
                binary,
                "render",
                str(gltf),
                "--style",
                str(item["style"]),
                "--shot",
                str(item["shot"]),
                f"--orbit={item['orbit']}",
                "--width",
                width,
                "--height",
                height,
                "--supersample",
                ss,
                f"--title={item['title']}",
                f"--subtitle={item['subtitle']}",
                "-o",
                str(out_png),
            ]
            if "anim" in item:
                cmd.extend(["--anim", str(item["anim"]), "--frame", str(item.get("frame", 0))])
            ren = subprocess.run(cmd, capture_output=True, text=True)
            if ren.returncode != 0:
                print(f"Render failed for {slug}: {(ren.stderr or ren.stdout).strip()}", file=sys.stderr)
                return ren.returncode or 1
            print(f"Rendered {out_png} ({width}x{height})")

    if not preview and not only and not no_gallery:
        examples_dir = root / "docs/recipes/examples"
        gal = subprocess.run(
            [binary, "recipe", "gallery", str(examples_dir), "-o", str(examples_dir / "index.html")],
            capture_output=True,
            text=True,
        )
        if gal.returncode != 0:
            print(f"Gallery failed: {(gal.stderr or gal.stdout).strip()}", file=sys.stderr)
            return gal.returncode or 1
        print(f"Updated {(examples_dir / 'index.html').relative_to(root)}")
    return 0


def build_contact_sheet(
    items: list[dict[str, Any]],
    image_resolver: Any,
    out_path: Path,
    cols: int = 2,
    tile_w: int = 640,
    tile_h: int = 360,
) -> Path:
    """Composite showcase PNGs into a single labeled grid image for 1-read visual review."""
    if cols < 1:
        raise ValueError(f"cols must be >= 1, got {cols}")
    try:
        from PIL import Image, ImageDraw
    except ImportError as exc:
        raise RuntimeError("Pillow is required to build contact sheets") from exc

    rows = max(1, math.ceil(len(items) / cols))
    label_h = 26
    canvas = Image.new("RGB", (cols * tile_w, rows * (tile_h + label_h)), (18, 20, 26))
    draw = ImageDraw.Draw(canvas)

    for idx, item in enumerate(items):
        r, c = divmod(idx, cols)
        x0, y0 = c * tile_w, r * (tile_h + label_h)
        src = Path(image_resolver(item))
        if not src.is_file():
            raise FileNotFoundError(f"missing showcase image for {item['slug']}: {src}")
        with Image.open(src) as im:
            thumb = im.convert("RGB").resize((tile_w, tile_h), Image.Resampling.LANCZOS)
        canvas.paste(thumb, (x0, y0 + label_h))
        draw.rectangle([x0, y0, x0 + tile_w, y0 + label_h], fill=(28, 32, 42))
        draw.text((x0 + 10, y0 + 6), f"{item['slug']} ({item['group']})", fill=(240, 210, 120))

    out_path.parent.mkdir(parents=True, exist_ok=True)
    canvas.save(out_path, format="PNG", optimize=True)
    return out_path


def cmd_contact_sheet(root: Path, out_path: Path, cols: int, manifest_path: Path | None = None) -> int:
    try:
        items = load_manifest(root, manifest_path)
        out = build_contact_sheet(
            items,
            lambda item: root / "docs/showcases" / item["group"] / f"{item['slug']}.png",
            out_path,
            cols=cols,
        )
    except (ValueError, RuntimeError, FileNotFoundError) as exc:
        print(f"Error: {exc}", file=sys.stderr)
        return 1
    print(f"Wrote contact sheet: {out} ({len(items)} tiles)")
    return 0


def cmd_sync_hub(root: Path, hub_dir: Path, manifest_path: Path | None = None) -> int:
    try:
        from PIL import Image
    except ImportError:
        print("Error: Pillow is required for sync-hub", file=sys.stderr)
        return 1
    hub_dir = hub_dir.expanduser().resolve()
    if not hub_dir.is_dir() or not (hub_dir / "index.html").is_file():
        print(f"Error: hub directory missing or missing index.html: {hub_dir}", file=sys.stderr)
        return 1
    items = load_manifest(root, manifest_path)
    dst_dir = hub_dir / "assets/img/showcases"
    dst_dir.mkdir(parents=True, exist_ok=True)
    for item in items:
        src = root / "docs/showcases" / item["group"] / f"{item['slug']}.png"
        if not src.is_file():
            print(f"Error: missing {src}", file=sys.stderr)
            return 1
        dst = dst_dir / f"{item['slug']}.jpg"
        with Image.open(src) as im:
            im.convert("RGB").resize((1280, 720), Image.Resampling.LANCZOS).save(
                dst, format="JPEG", quality=88, optimize=True
            )
        print(f"Synced {dst.relative_to(hub_dir)}")
    return 0


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="Unrealizer showcase recipe builder & inspector.")
    sub = parser.add_subparsers(dest="command", required=True)
    for name in ("check", "build", "contact-sheet", "sync-hub"):
        sp = sub.add_parser(name)
        sp.add_argument("--root", type=Path, default=default_root())
        sp.add_argument("--manifest", type=Path, default=None)
        if name == "build":
            sp.add_argument("--only", nargs="*", default=None)
            sp.add_argument("--preview", action="store_true")
            sp.add_argument("--preview-dir", type=Path, default=None)
            sp.add_argument("--no-gallery", action="store_true")
            sp.add_argument("--check-normals", action="store_true")
        elif name == "contact-sheet":
            sp.add_argument(
                "--out",
                type=Path,
                default=Path(tempfile.gettempdir()) / "unrealizer-contact-sheet.png",
            )
            sp.add_argument("--cols", type=int, default=2)
        elif name == "sync-hub":
            sp.add_argument("--hub-dir", type=Path, default=Path.home() / "Projects/urpackage.github.io")
    return parser


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    root = args.root.resolve()
    if args.command == "check":
        return cmd_check(root, args.manifest)
    if args.command == "build":
        return cmd_build(
            root,
            args.only,
            args.preview,
            args.preview_dir,
            args.no_gallery,
            args.check_normals,
            args.manifest,
        )
    if args.command == "contact-sheet":
        return cmd_contact_sheet(root, args.out, args.cols, args.manifest)
    if args.command == "sync-hub":
        return cmd_sync_hub(root, args.hub_dir, args.manifest)
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
