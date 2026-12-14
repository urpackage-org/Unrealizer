#!/usr/bin/env python3
"""Offline unit tests for the 4-tier E2E suite, fixtures, validators, and MCP harness."""

from __future__ import annotations

from collections import Counter
import contextlib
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
SCRIPTS_DIR = REPO_ROOT / "scripts"
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

from e2e import catalog_cases, common, fixtures, run_tiers, tier1_features, tier2_boundaries, tier3_pairwise, tier4_workloads  # noqa: E402


STUB_CLI = r'''
import json, os, struct, sys, zipfile
from pathlib import Path

args = sys.argv[1:]

def pop_global(flag):
    if flag in args:
        i = args.index(flag)
        val = args[i + 1]
        del args[i : i + 2]
        return val
    return None

json_mode = False
if "--json" in args:
    args.remove("--json")
    json_mode = True
for gf in ("--ue", "--usmap", "--game", "--aes-key"):
    pop_global(gf)

cmd = args[0] if args else ""

def opt(name, default=None):
    return args[args.index(name) + 1] if name in args else default

def write_png(p: Path, w: int = 2, h: int = 2):
    import zlib
    p.parent.mkdir(parents=True, exist_ok=True)
    raw = b"".join(b"\x00" + (b"\xff\x00\x00\xff" * w) for _ in range(h))
    def chunk(tag, data):
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xffffffff)
    ihdr = struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0)
    p.write_bytes(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b""))

def write_wav(p: Path):
    p.parent.mkdir(parents=True, exist_ok=True)
    data = b"\x01\x02\x03\x04" * 32
    fmt = struct.pack("<HHIIHH", 1, 1, 22050, 44100, 2, 16)
    body = b"WAVEfmt " + struct.pack("<I", 16) + fmt + b"data" + struct.pack("<I", len(data)) + data
    p.write_bytes(b"RIFF" + struct.pack("<I", len(body)) + body)

def write_gltf(p: Path):
    p.parent.mkdir(parents=True, exist_ok=True)
    pos = struct.pack("<9f", 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0)
    idx = struct.pack("<3H", 0, 1, 2)
    jnt = struct.pack("<12H", 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0)
    wgt = struct.pack("<12f", 1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0)
    buf = pos + idx + jnt + wgt
    (p.parent / (p.stem + ".bin")).write_bytes(buf)
    doc = {
        "asset": {"version": "2.0"},
        "buffers": [{"uri": p.stem + ".bin", "byteLength": len(buf)}],
        "bufferViews": [
            {"buffer": 0, "byteOffset": 0, "byteLength": len(pos)},
            {"buffer": 0, "byteOffset": len(pos), "byteLength": len(idx)},
            {"buffer": 0, "byteOffset": len(pos) + len(idx), "byteLength": len(jnt)},
            {"buffer": 0, "byteOffset": len(pos) + len(idx) + len(jnt), "byteLength": len(wgt)},
        ],
        "accessors": [
            {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3"},
            {"bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR"},
            {"bufferView": 2, "componentType": 5123, "count": 3, "type": "VEC4"},
            {"bufferView": 3, "componentType": 5126, "count": 3, "type": "VEC4"},
        ],
        "skins": [{"joints": [0]}],
        "nodes": [{"name": "Root"}, {"mesh": 0, "skin": 0}],
        "meshes": [{"primitives": [{"attributes": {"POSITION": 0, "JOINTS_0": 2, "WEIGHTS_0": 3}, "indices": 1}]}],
        "animations": [{
            "name": "Idle",
            "samplers": [{"input": 0, "output": 0}],
            "channels": [{"sampler": 0, "target": {"node": 0, "path": "translation"}}],
        }],
    }
    p.write_text(json.dumps(doc))

def write_fbx(p: Path):
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_text("; FBX 7.4.0 project file\nFBXHeaderExtension:  {\n}\nVertices: *9 {\n  a: 0,0,0,1,0,0,0,1,0\n}\nPolygonVertexIndex: *3 {\n  a: 0,1,-3\n}\n" + (" " * 450))

def write_3mf(p: Path):
    p.parent.mkdir(parents=True, exist_ok=True)
    ct = '<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="model" ContentType="application/vnd.ms-package.3dmanufacturing-3dmodel+xml"/></Types>'
    rels = '<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Target="/3D/3dmodel.model" Id="rel0" Type="http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel"/></Relationships>'
    model = (
        '<?xml version="1.0" encoding="UTF-8"?>'
        '<model unit="millimeter" xmlns="http://schemas.microsoft.com/3dmanufacturing/core/2015/02">'
        '<resources><object id="1" type="model"><mesh>'
        '<vertices><vertex x="0" y="0" z="0"/><vertex x="10" y="0" z="0"/><vertex x="0" y="10" z="0"/></vertices>'
        '<triangles><triangle v1="0" v2="1" v3="2"/></triangles>'
        '</mesh></object></resources><build><item objectid="1"/></build></model>'
    )
    with zipfile.ZipFile(p, "w") as zf:
        zf.writestr("[Content_Types].xml", ct)
        zf.writestr("_rels/.rels", rels)
        zf.writestr("3D/3dmodel.model", model)

if cmd == "support":
    if len(args) > 1 and args[1] == "--markdown":
        print("| game | id |\n|---|---|")
    elif len(args) > 1 and args[1] == "unknown_game_xyz":
        print("Error: unknown game", file=sys.stderr); sys.exit(1)
    else:
        print(json.dumps([{"id": i, "support": [{"kind": "static_meshes", "level": "works"}, {"kind": "maps", "level": "works"}]} for i in ("unreal", "ut99", "ut99dc", "ut99ps2", "uc1", "uc2", "udk", "ut4", "ue5")]))
elif cmd == "info":
    print(json.dumps({"generation": "UE5", "version": 1009}))
elif cmd == "scan":
    print(json.dumps({"file_kind": "linear_load", "engine": "UE2"}))
elif cmd == "weapon-info":
    print(json.dumps({"weapons": [{"name": "StubWeapon"}]}))
elif cmd == "list":
    print(json.dumps({"package": args[1], "exports": [{"index": 0, "class": "SkeletalMesh", "object": "StubMesh"}]}))
elif cmd == "unpack":
    src_utoc = Path(args[1])
    if "--list" in args:
        for i in range(5):
            print(f"{i} {'SynthCtr.uasset' if i == 0 else f'Asset{i}.uasset'}")
    else:
        out = Path(opt("-o", "out"))
        out.mkdir(parents=True, exist_ok=True)
        raw = src_utoc.read_bytes()
        sz = int.from_bytes(raw[161:166], "big") if raw.startswith(b"-==--==--==--==-") and len(raw) >= 166 else 64
        (out / "SynthCtr.uasset").write_bytes(b"X" * sz)
elif cmd == "export-texture":
    if "--all" in args:
        d = Path(opt("-o"))
        d.mkdir(parents=True, exist_ok=True)
        for i in range(6):
            write_png(d / f"tex_{i}.png")
    else:
        write_png(Path(opt("-o")))
elif cmd == "export-sound":
    if "--all" in args:
        d = Path(opt("-o"))
        d.mkdir(parents=True, exist_ok=True)
        write_wav(d / "snd_0.wav")
    else:
        write_wav(Path(opt("-o")))
elif cmd == "convert":
    to = opt("--to", "gltf")
    out = Path(opt("-o"))
    out.mkdir(parents=True, exist_ok=True)
    if to == "fbx":
        write_fbx(out / "stub.fbx")
    elif to == "gltf":
        write_gltf(out / "stub.gltf")
    else:
        print(f"Error: unsupported target {to}", file=sys.stderr); sys.exit(1)
elif cmd == "export":
    write_gltf(Path(opt("-o")))
elif cmd == "export-mesh":
    p = Path(opt("-o"))
    if p.suffix == ".fbx":
        write_fbx(p)
    else:
        write_gltf(p)
elif cmd == "print":
    p = Path(opt("-o"))
    if opt("--scale") == "0":
        print("Error: scale must be positive", file=sys.stderr); sys.exit(1)
    if p.suffix == ".3mf":
        write_3mf(p)
    if json_mode:
        print(json.dumps({"result": {"triangles": 12, "volume_mm3": 10.0}}))
elif cmd == "mcp":
    out_dir = Path(opt("--output-dir"))
    for raw in sys.stdin:
        raw = raw.strip()
        if not raw:
            continue
        msg = json.loads(raw)
        if "id" not in msg:
            continue
        mid = msg["id"]
        method = msg.get("method")
        if method == "initialize":
            resp = {"jsonrpc": "2.0", "id": mid, "result": {"protocolVersion": "2025-03-26", "capabilities": {}}}
        elif method == "tools/list":
            resp = {"jsonrpc": "2.0", "id": mid, "result": {"tools": [
                {"name": "unrealizer_export_mesh", "inputSchema": {"properties": {}}},
                {"name": "unrealizer_unpack_list", "inputSchema": {"properties": {}}},
                {"name": "unrealizer_convert", "inputSchema": {"properties": {"to": {"enum": ["gltf", "fbx"]}}}},
                {"name": "unrealizer_viewer_open", "inputSchema": {"properties": {"ue": {}, "usmap": {}, "aes_key": {}}}},
            ]}}
        elif method == "tools/call":
            tname = msg["params"]["name"]
            targs = msg["params"].get("arguments", {})
            if tname == "unrealizer_unpack_list":
                resp = {"jsonrpc": "2.0", "id": mid, "result": {"isError": False, "content": [{"type": "text", "text": "SynthCtr.uasset"}]}}
            elif tname == "unrealizer_support":
                resp = {"jsonrpc": "2.0", "id": mid, "result": {"isError": False, "content": [{"type": "text", "text": "udk"}]}}
            elif tname == "unrealizer_scan":
                resp = {"jsonrpc": "2.0", "id": mid, "result": {"isError": False, "content": [{"type": "text", "text": json.dumps({"file_kind": "linear_load", "engine": "UE1"})}]}}
            elif tname == "unrealizer_weapon_info":
                resp = {"jsonrpc": "2.0", "id": mid, "result": {"isError": False, "content": [{"type": "text", "text": json.dumps({"weapons": [{"name": "StubWeapon"}]})}]}}
            elif tname == "unrealizer_convert":
                out_sub = out_dir / targs.get("output", "out")
                write_gltf(out_sub / "stub.gltf")
                resp = {"jsonrpc": "2.0", "id": mid, "result": {"isError": False, "content": [{"type": "text", "text": "ok"}]}}
            else:
                resp = {"jsonrpc": "2.0", "id": mid, "result": {"isError": False, "content": [{"type": "text", "text": "ok"}]}}
        else:
            resp = {"jsonrpc": "2.0", "id": mid, "error": {"code": -32601, "message": "Method not found"}}
        print(json.dumps(resp), flush=True)
else:
    print(f"Error: unknown command {cmd}", file=sys.stderr)
    sys.exit(1)
'''


class E2ETierSuiteTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.stub = self.root / "bin/unrealizer"
        self.stub.parent.mkdir(parents=True, exist_ok=True)
        self.stub.write_text(f"#!{sys.executable}\n{STUB_CLI}")
        self.stub.chmod(0o755)

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def test_case_counts_and_unique_ids(self) -> None:
        all_cases = run_tiers.ALL_CASES
        ids = [c.case_id for c in all_cases]
        self.assertEqual(len(ids), len(set(ids)), "duplicate case_id found")
        self.assertGreaterEqual(len(all_cases), 190)

        t1_counts = Counter(c.feature_id for c in tier1_features.TIER1_CASES)
        t2_counts = Counter(c.feature_id for c in tier2_boundaries.TIER2_CASES)
        for fid in catalog_cases.FEATURE_IDS:
            self.assertGreaterEqual(t1_counts[fid], 5, f"Tier 1 {fid} < 5")
            self.assertGreaterEqual(t2_counts[fid], 5, f"Tier 2 {fid} < 5")

        self.assertGreaterEqual(len(tier1_features.TIER1_CASES), 80)
        self.assertGreaterEqual(len(tier2_boundaries.TIER2_CASES), 80)
        self.assertGreaterEqual(len(tier3_pairwise.TIER3_CASES), 20)
        self.assertGreaterEqual(len(tier4_workloads.TIER4_CASES), 10)

    def test_runner_list_json_and_dry_run(self) -> None:
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = run_tiers.main(["--list", "--json", "--tier", "1,3"])
        self.assertEqual(rc, 0)
        listing = json.loads(buf.getvalue())
        self.assertEqual(
            listing["count"],
            len(tier1_features.TIER1_CASES) + len(tier3_pairwise.TIER3_CASES),
        )

        out_dir = self.root / "dry_out"
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = run_tiers.main(["--tier", "all", "--mode", "dry-run", "--out-dir", str(out_dir)])
        self.assertEqual(rc, 0)
        rep = json.loads((out_dir / "e2e-tiers-report.json").read_text())
        self.assertEqual(rep["summary"]["failed"], 0)
        self.assertEqual(rep["summary"]["passed"], len(run_tiers.ALL_CASES))
        self.assertTrue((out_dir / "e2e-tiers-report.md").is_file())

    def test_deterministic_fixtures_and_aes256_vector(self) -> None:
        # NIST FIPS-197 Appendix C.3 AES-256 test vector
        key = bytes.fromhex("000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f")
        pt = bytes.fromhex("00112233445566778899aabbccddeeff")
        ct = fixtures.aes256_encrypt_block(key, pt)
        self.assertEqual(ct.hex(), "8ea2b7ca516745bfeafc49904b496089")

        # AES-CTR round-trip + OpenSSL / NIST SP 800-38A F.5.5 KATs (matching aes_key.rs)
        iv = bytes(range(12))
        msg = b"Unrealizer IoStore AES-CTR test payload 1234567890"
        enc = fixtures.aes256_ctr_crypt(key, iv, msg)
        self.assertNotEqual(enc, msg)
        self.assertEqual(fixtures.aes256_ctr_crypt(key, iv, enc), msg)

        kat_iv = bytes(0xA0 + i for i in range(12))
        kat_pt = bytes(range(37))
        self.assertEqual(
            fixtures.aes256_ctr_crypt(key, kat_iv, kat_pt).hex(),
            "b7a537cd414165b068d588c3344b841e4c788436bb5e85b7e03b10317d04dbcfc6395e0e61",
        )

        nist_key = bytes.fromhex("603deb1015ca71be2b73aef0857d77811f352c073b6108d72d9810a30914dff4")
        nist_iv = bytes.fromhex("f0f1f2f3f4f5f6f7f8f9fafb")
        nist_ct = bytes.fromhex(
            "601ec313775789a5b7a7f504bbf3d228f443e3ca4d62b59aca84e990cacaf5c5"
            "2b0930daa23de94ce87017ba2d84988ddfc9c58db67aada613c2dd08457941a6"
        )
        nist_pt = bytes.fromhex(
            "6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e51"
            "30c81c46a35ce411e5fbc1191a0a52eff69f2445df4f9b17ad2b417be66c3710"
        )
        self.assertEqual(
            fixtures.aes256_ctr_crypt(nist_key, nist_iv, nist_ct, initial_counter=0xFCFDFEFF),
            nist_pt,
        )

        d1 = self.root / "fx1"
        d2 = self.root / "fx2"
        fx1 = fixtures.generate_all_fixtures(d1)
        fx2 = fixtures.generate_all_fixtures(d2)

        # Exact byte-for-byte determinism across runs
        self.assertEqual(fx1["iostore_ctr_indexed"]["utoc"].read_bytes(), fx2["iostore_ctr_indexed"]["utoc"].read_bytes())
        self.assertEqual(fx1["iostore_ctr_indexed"]["ucas"].read_bytes(), fx2["iostore_ctr_indexed"]["ucas"].read_bytes())
        self.assertEqual(fx1["nanite_only"].read_bytes(), fx2["nanite_only"].read_bytes())
        self.assertEqual(fx1["acl_stripped"].read_bytes(), fx2["acl_stripped"].read_bytes())
        self.assertEqual(fx1["acl_skel_mesh"].read_bytes(), fx2["acl_skel_mesh"].read_bytes())

        utoc_bytes = fx1["iostore_ctr_indexed"]["utoc"].read_bytes()
        utoc_unidx_bytes = fx1["iostore_ctr_unindexed"]["utoc"].read_bytes()
        self.assertEqual(utoc_bytes[:16], b"-==--==--==--==-")
        self.assertEqual(utoc_bytes[16], 10)  # VER_CONTAINER_ENCRYPTION_METHOD
        self.assertEqual(utoc_bytes[81], 2)   # AES_CTR
        self.assertEqual(struct.unpack_from("<I", utoc_bytes, 104)[0], 2)
        self.assertEqual(struct.unpack_from("<I", utoc_unidx_bytes, 104)[0], 1)
        # Verify IVs are serialized immediately after comp_block (144 + 12 + 10 + 12 = 178) and before enc_index
        self.assertEqual(utoc_bytes[178:190], fx1["iostore_ctr_indexed"]["iv_block0"])
        self.assertEqual(utoc_bytes[190:202], fx1["iostore_ctr_indexed"]["iv_index"])
        self.assertEqual(len(fx1["uncooked_textures"]), 8)
        self.assertEqual(len(fx1["ue5_soundwaves"]), 4)
        self.assertEqual(len(fx1["pvrt"]), 4)
        self.assertEqual(len(fx1["negative"]), 7)
        self.assertTrue(fx1["pvrt"]["yuv422_rect"].read_bytes().startswith(b"PVRT"))

    def test_structural_validators(self) -> None:
        # STL valid + invalid size + non-finite
        stl_ok = self.root / "tri.stl"
        tri = struct.pack("<12fH", 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0)
        stl_ok.write_bytes(b"Unrealizer STL".ljust(80, b"\x00") + struct.pack("<I", 1) + tri)
        self.assertTrue(common.validate_stl(stl_ok)[0])

        stl_nan = self.root / "nan.stl"
        tri_nan = struct.pack("<12fH", 0, 0, 1, float("nan"), 0, 0, 1, 0, 0, 0, 1, 0, 0)
        stl_nan.write_bytes(b"\x00" * 80 + struct.pack("<I", 1) + tri_nan)
        self.assertFalse(common.validate_stl(stl_nan)[0])

        # OBJ valid + out-of-range face + invalid vt/vn components
        obj_ok = self.root / "tri.obj"
        obj_ok.write_text("v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1/1 2/2 3/3\n")
        self.assertTrue(common.validate_obj(obj_ok)[0])
        obj_vn_only = self.root / "vn_only.obj"
        obj_vn_only.write_text("v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1//1 2//1 3//1\n")
        self.assertTrue(common.validate_obj(obj_vn_only)[0])
        obj_bad = self.root / "bad.obj"
        obj_bad.write_text("v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 99\n")
        self.assertFalse(common.validate_obj(obj_bad)[0])
        obj_bad_vtvn = self.root / "bad_vtvn.obj"
        obj_bad_vtvn.write_text("v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1/bad/bad 2/2/2 3/3/3\n")
        self.assertFalse(common.validate_obj(obj_bad_vtvn)[0])
        obj_zero_vt = self.root / "zero_vt.obj"
        obj_zero_vt.write_text("v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1/0/1 2/2/2 3/3/3\n")
        self.assertFalse(common.validate_obj(obj_zero_vt)[0])
        obj_zero_vn = self.root / "zero_vn.obj"
        obj_zero_vn.write_text("v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1/1/0 2/2/2 3/3/3\n")
        self.assertFalse(common.validate_obj(obj_zero_vn)[0])

        # FBX ASCII + binary (positive & adversarial negative)
        fbx_ok = self.root / "mesh.fbx"
        fbx_ok.write_text("; FBX 7.4.0\nFBXHeaderExtension: {\n}\nVertices: *9 {\n  a: 0,0,0,1,0,0,0,1,0\n}\nPolygonVertexIndex: *3 {\n  a: 0,1,-3\n}\n")
        self.assertTrue(common.validate_fbx(fbx_ok)[0])
        self.assertFalse(common.validate_fbx(self.root / "missing.fbx")[0])

        fbx_bin_zeros = self.root / "zeros.fbx"
        fbx_bin_zeros.write_bytes(b"Kaydara FBX Binary  \x00" + b"\x00" * 1000)
        self.assertFalse(common.validate_fbx(fbx_bin_zeros)[0])

        fbx_bin_ok = self.root / "bin_ok.fbx"
        node_name = b"FBXHeaderExtension"
        end_off = 27 + 13 + len(node_name)
        fbx_bin_ok.write_bytes(
            b"Kaydara FBX Binary  \x00\x1a\x00"
            + struct.pack("<I", 7400)
            + struct.pack("<IIIB", end_off, 0, 0, len(node_name))
            + node_name
        )
        self.assertTrue(common.validate_fbx(fbx_bin_ok)[0])

        fbx_comments = self.root / "comments.fbx"
        fbx_comments.write_text("; FBX 7.4.0\n; Vertices: PolygonVertexIndex:\nFBXHeaderExtension: {}\n" + (" " * 120))
        self.assertFalse(common.validate_fbx(fbx_comments)[0])

        fbx_nan = self.root / "nan.fbx"
        fbx_nan.write_text("; FBX 7.4.0\nFBXHeaderExtension: {}\nVertices: *3 {\n  a: nan,0,0\n}\nPolygonVertexIndex: *3 {\n  a: 0,1,-3\n}\n")
        self.assertFalse(common.validate_fbx(fbx_nan)[0])

        fbx_single = self.root / "single_vert.fbx"
        fbx_single.write_text("; FBX 7.4.0\nFBXHeaderExtension: {}\nVertices: *3 {\n  a: 0,0,0\n}\nPolygonVertexIndex: *3 {\n  a: 0,1,-3\n}\n" + (" " * 64))
        self.assertFalse(common.validate_fbx(fbx_single)[0])

        fbx_mismatch_v = self.root / "mismatch_v.fbx"
        fbx_mismatch_v.write_text("; FBX 7.4.0\nFBXHeaderExtension: {}\nVertices: *99 {\n  a: 0,0,0,1,0,0,0,1,0\n}\nPolygonVertexIndex: *3 {\n  a: 0,1,-3\n}\n" + (" " * 64))
        self.assertFalse(common.validate_fbx(fbx_mismatch_v)[0])

        fbx_mismatch_p = self.root / "mismatch_p.fbx"
        fbx_mismatch_p.write_text("; FBX 7.4.0\nFBXHeaderExtension: {}\nVertices: *9 {\n  a: 0,0,0,1,0,0,0,1,0\n}\nPolygonVertexIndex: *99 {\n  a: 0,1,-3\n}\n" + (" " * 64))
        self.assertFalse(common.validate_fbx(fbx_mismatch_p)[0])

        # 3MF (positive & adversarial negative)
        tmf_ok = self.root / "mesh.3mf"
        with zipfile.ZipFile(tmf_ok, "w") as zf:
            zf.writestr("[Content_Types].xml", "<Types/>")
            zf.writestr("_rels/.rels", "<Relationships/>")
            zf.writestr(
                "3D/3dmodel.model",
                "<model><resources><object id='1'><mesh>"
                "<vertices><vertex x='0' y='0' z='0'/><vertex x='1' y='0' z='0'/><vertex x='0' y='1' z='0'/></vertices>"
                "<triangles><triangle v1='0' v2='1' v3='2'/></triangles>"
                "</mesh></object></resources></model>",
            )
        self.assertTrue(common.validate_3mf(tmf_ok)[0])

        tmf_bad_xml = self.root / "bad_xml.3mf"
        with zipfile.ZipFile(tmf_bad_xml, "w") as zf:
            zf.writestr("[Content_Types].xml", "<Types/>")
            zf.writestr("_rels/.rels", "<Relationships/>")
            zf.writestr("3D/3dmodel.model", "<<<<NOT VALID XML>>>>")
        self.assertFalse(common.validate_3mf(tmf_bad_xml)[0])

        tmf_empty_mesh = self.root / "empty.3mf"
        with zipfile.ZipFile(tmf_empty_mesh, "w") as zf:
            zf.writestr("[Content_Types].xml", "<Types/>")
            zf.writestr("_rels/.rels", "<Relationships/>")
            zf.writestr("3D/3dmodel.model", "<model><resources></resources><build/></model>")
        self.assertFalse(common.validate_3mf(tmf_empty_mesh)[0])

        # Image (PNG + EXR + TGA positive & truncated negative)
        import zlib
        png_ok = self.root / "ok.png"
        ihdr = struct.pack(">IIBBBBB", 2, 2, 8, 6, 0, 0, 0)
        idat = zlib.compress(b"\x00" + b"\xff\x00\x00\xff" * 2 + b"\x00" + b"\xff\x00\x00\xff" * 2)
        def _png_chunk(tag: bytes, payload: bytes) -> bytes:
            return struct.pack(">I", len(payload)) + tag + payload + struct.pack(">I", zlib.crc32(tag + payload) & 0xFFFFFFFF)
        png_ok.write_bytes(b"\x89PNG\r\n\x1a\n" + _png_chunk(b"IHDR", ihdr) + _png_chunk(b"IDAT", idat) + _png_chunk(b"IEND", b""))
        self.assertTrue(common.validate_image_file(png_ok)[0])

        png_24b = self.root / "trunc24.png"
        png_24b.write_bytes(b"\x89PNG\r\n\x1a\n" + struct.pack(">I", 13) + b"IHDR" + struct.pack(">II", 16, 16))
        self.assertFalse(common.validate_image_file(png_24b)[0])

        exr_ok = self.root / "hdr.exr"
        exr_ok.write_bytes(b"\x76\x2f\x31\x01\x02\x00\x00\x00" + b"channels\x00chlist\x00" + struct.pack("<i", 1) + b"\x00" + b"\x00" + b"\x00" * 16)
        self.assertTrue(common.validate_image_file(exr_ok)[0])
        exr_8b = self.root / "trunc8.exr"
        exr_8b.write_bytes(b"\x76\x2f\x31\x01\x02\x00\x00\x00")
        self.assertFalse(common.validate_image_file(exr_8b)[0])

        tga_ok = self.root / "img.tga"
        tga_ok.write_bytes(b"\x00\x00\x02" + b"\x00" * 9 + struct.pack("<HH", 4, 4) + b"\x20\x00" + (b"\xff" * (4 * 4 * 4)))
        self.assertTrue(common.validate_image_file(tga_ok)[0])
        tga_18b = self.root / "trunc18.tga"
        tga_18b.write_bytes(b"\x00\x00\x02" + b"\x00" * 9 + struct.pack("<HH", 4, 4) + b"\x20\x00")
        self.assertFalse(common.validate_image_file(tga_18b)[0])

        # Audio (WAV + OGG + IT positive & negative)
        wav_ok = self.root / "ok.wav"
        fmt_chunk = b"fmt " + struct.pack("<IHHIIHH", 16, 1, 1, 22050, 44100, 2, 16)
        data_chunk = b"data" + struct.pack("<I", 16) + (b"\x01\x02" * 8)
        wav_ok.write_bytes(b"RIFF" + struct.pack("<I", 4 + len(fmt_chunk) + len(data_chunk)) + b"WAVE" + fmt_chunk + data_chunk)
        self.assertTrue(common.validate_audio_file(wav_ok)[0])

        wav_45b = self.root / "bad45.wav"
        wav_45b.write_bytes(b"RIFF\x00\x00\x00\x00WAVE" + b"\x00" * 33)
        self.assertFalse(common.validate_audio_file(wav_45b)[0])

        ogg_ok = self.root / "a.ogg"
        ogg_ok.write_bytes(b"OggS" + b"\x00" * 22 + bytes([1, 8]) + b"\x01vorbis\x00")
        self.assertTrue(common.validate_audio_file(ogg_ok)[0])
        ogg_zeros = self.root / "zeros.ogg"
        ogg_zeros.write_bytes(b"OggS" + b"\x00" * 24)
        self.assertFalse(common.validate_audio_file(ogg_zeros)[0])

        it = self.root / "a.it"
        it.write_bytes(b"IMPM" + b"\x00" * 16)
        self.assertTrue(common.validate_audio_file(it)[0])

    def test_validate_gltf_adversarial_and_check_clean_error(self) -> None:
        import base64

        # Valid data: URI + percent-encoded path
        pos = struct.pack("<9f", 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0)
        idx = struct.pack("<3H", 0, 1, 2)
        wgt_zero = struct.pack("<12f", 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0)
        wgt_neg = struct.pack("<12f", -0.5, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0)
        wgt_ok = struct.pack("<12f", 1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0)
        jnt = struct.pack("<12H", 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0)

        def _make_gltf(name: str, buf_bytes: bytes, w_bytes: bytes, idx_bytes: bytes = idx, idx_count: int = 3, use_data_uri: bool = False):
            gp = self.root / f"{name}.gltf"
            bpath = self.root / f"{name} with space.bin"
            payload = pos + idx_bytes + jnt + w_bytes
            if use_data_uri:
                uri = "data:application/octet-stream;base64," + base64.b64encode(payload).decode("ascii")
            else:
                bpath.write_bytes(payload)
                uri = f"{name}%20with%20space.bin"
            doc = {
                "asset": {"version": "2.0"},
                "buffers": [{"uri": uri, "byteLength": len(payload)}],
                "bufferViews": [
                    {"buffer": 0, "byteOffset": 0, "byteLength": len(pos)},
                    {"buffer": 0, "byteOffset": len(pos), "byteLength": len(idx_bytes)},
                    {"buffer": 0, "byteOffset": len(pos) + len(idx_bytes), "byteLength": len(jnt)},
                    {"buffer": 0, "byteOffset": len(pos) + len(idx_bytes) + len(jnt), "byteLength": len(w_bytes)},
                ],
                "accessors": [
                    {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3"},
                    {"bufferView": 1, "componentType": 5123, "count": idx_count, "type": "SCALAR"},
                    {"bufferView": 2, "componentType": 5123, "count": 3, "type": "VEC4"},
                    {"bufferView": 3, "componentType": 5126, "count": 3, "type": "VEC4"},
                ],
                "skins": [{"joints": [0]}],
                "nodes": [{"name": "Root"}, {"mesh": 0, "skin": 0}],
                "meshes": [{"primitives": [{"attributes": {"POSITION": 0, "JOINTS_0": 2, "WEIGHTS_0": 3}, "indices": 1}]}],
            }
            gp.write_text(json.dumps(doc))
            return gp

        self.assertTrue(common.validate_gltf(_make_gltf("ok_pct", pos, wgt_ok, use_data_uri=False))["valid"])
        self.assertTrue(common.validate_gltf(_make_gltf("ok_data", pos, wgt_ok, use_data_uri=True))["valid"])

        info_zero_w = common.validate_gltf(_make_gltf("zero_w", pos, wgt_zero))
        self.assertFalse(info_zero_w["valid"])
        self.assertTrue(any("0 skin weight" in e for e in info_zero_w["errors"]))

        info_neg_w = common.validate_gltf(_make_gltf("neg_w", pos, wgt_neg))
        self.assertFalse(info_neg_w["valid"])

        info_bad_idx = common.validate_gltf(_make_gltf("bad_idx", pos, wgt_ok, idx_bytes=struct.pack("<4H", 0, 1, 2, 0), idx_count=4))
        self.assertFalse(info_bad_idx["valid"])

        list_gltf = self.root / "list.gltf"
        list_gltf.write_text("[]")
        self.assertFalse(common.validate_gltf(list_gltf)["valid"])

        trunc_gltf = self.root / "trunc.gltf"
        trunc_bin = self.root / "trunc.bin"
        trunc_bin.write_bytes(b"\x00\x01")
        trunc_gltf.write_text(json.dumps({
            "buffers": [{"uri": "trunc.bin", "byteLength": 2}],
            "bufferViews": [{"buffer": 0, "byteOffset": 0, "byteLength": 2}],
            "accessors": [{"bufferView": 0, "componentType": 5126, "count": 1, "type": "VEC3"}],
            "meshes": [{"primitives": [{"attributes": {"POSITION": 0}}]}],
        }))
        self.assertFalse(common.validate_gltf(trunc_gltf)["valid"])

        # require_animations=True must reject empty animation stub (no channels/samplers)
        empty_anim_gltf = self.root / "empty_anim.gltf"
        empty_anim_bin = self.root / "empty_anim.bin"
        empty_anim_bin.write_bytes(pos + idx + jnt + wgt_ok)
        empty_anim_gltf.write_text(json.dumps({
            "asset": {"version": "2.0"},
            "buffers": [{"uri": "empty_anim.bin", "byteLength": len(pos + idx + jnt + wgt_ok)}],
            "bufferViews": [
                {"buffer": 0, "byteOffset": 0, "byteLength": len(pos)},
                {"buffer": 0, "byteOffset": len(pos), "byteLength": len(idx)},
                {"buffer": 0, "byteOffset": len(pos) + len(idx), "byteLength": len(jnt)},
                {"buffer": 0, "byteOffset": len(pos) + len(idx) + len(jnt), "byteLength": len(wgt_ok)},
            ],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3"},
                {"bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR"},
                {"bufferView": 2, "componentType": 5123, "count": 3, "type": "VEC4"},
                {"bufferView": 3, "componentType": 5126, "count": 3, "type": "VEC4"},
            ],
            "skins": [{"joints": [0]}],
            "nodes": [{"name": "Root"}, {"mesh": 0, "skin": 0}],
            "meshes": [{"primitives": [{"attributes": {"POSITION": 0, "JOINTS_0": 2, "WEIGHTS_0": 3}, "indices": 1}]}],
            "animations": [{"name": "Idle", "samplers": [], "channels": []}],
        }))
        self.assertFalse(common.validate_gltf(empty_anim_gltf, require_animations=True)["valid"])

        # check_clean_error rejects signals / backtraces / aborts / rc=2 usage errors
        self.assertTrue(catalog_cases.check_clean_error(1, "Error: invalid input")[0])
        for bad_rc, bad_err in (
            (0, ""),
            (134, "Aborted (core dumped)"),
            (139, "Segmentation fault"),
            (1, "SIGABRT received"),
            (1, "fatal runtime error: out of memory"),
            (101, "stack backtrace:\n  0: rust_begin_unwind"),
            (2, "error: unexpected argument '--typo' found\n\nUsage: unrealizer [OPTIONS] <COMMAND>"),
        ):
            self.assertFalse(catalog_cases.check_clean_error(bad_rc, bad_err)[0], f"failed to reject ({bad_rc}, {bad_err})")

    def test_batch_report_unreadable_rejection_and_mcp_json(self) -> None:
        # T1_E2E08_04 must FAIL when batch exits 0 with converted=0, unreadable=1
        fake_cli = self.root / "bin/fake_batch_cli"
        fake_cli.write_text(
            f"#!{sys.executable}\n"
            "import json, sys\n"
            "from pathlib import Path\n"
            "args = sys.argv[1:]\n"
            "if args[0] == 'batch':\n"
            "    out = Path(args[args.index('-o') + 1])\n"
            "    out.mkdir(parents=True, exist_ok=True)\n"
            "    (out / 'batch-report.json').write_text(json.dumps({\n"
            "        'summary': {'packages': 1, 'converted': 0, 'failed': 0, 'unreadable': 1, 'files_written': 0}\n"
            "    }))\n"
            "    sys.exit(0)\n"
            "sys.exit(1)\n"
        )
        fake_cli.chmod(0o755)
        udk_dir = self.root / "udk_game"
        (udk_dir / "CookedPC/Maps").mkdir(parents=True, exist_ok=True)
        (udk_dir / "CookedPC/Maps/Corrupt.udk").write_bytes(b"corrupt")
        ctx = catalog_cases.RunContext(
            cli=fake_cli,
            work_root=self.root / "work_batch",
            fixtures={},
            assets={"nas_udk_tfc_dir": udk_dir},
        )
        res = tier1_features._t1_e2e08_04(ctx)
        self.assertEqual(res.status, "FAIL", f"expected FAIL on unreadable batch, got {res}")

        # T2_E2E10_05 and T2_E2E14_05 pass with stub JSON MCP output and fail on non-JSON MCP output
        dat_file = self.root / "sample.dat"
        dat_file.write_bytes(b"DAT")
        kw_file = self.root / "K_Weapons.ukx"
        kw_file.write_bytes(b"UKX")
        stub_ctx = catalog_cases.RunContext(
            cli=self.stub,
            work_root=self.root / "work_mcp_ok",
            fixtures={},
            assets={"nas_ut99_dc_dat": dat_file, "nas_uc2_k_weapons": kw_file},
        )
        self.assertEqual(tier2_boundaries._t2_e2e10_05(stub_ctx).status, "PASS")
        self.assertEqual(tier2_boundaries._t2_e2e14_05(stub_ctx).status, "PASS")

        non_json_mcp = self.root / "bin/non_json_mcp"
        non_json_mcp.write_text(
            f"#!{sys.executable}\n"
            "import json, sys\n"
            "for line in sys.stdin:\n"
            "    m = json.loads(line)\n"
            "    if 'id' not in m: continue\n"
            "    if m.get('method') == 'initialize':\n"
            "        print(json.dumps({'jsonrpc': '2.0', 'id': m['id'], 'result': {}}), flush=True)\n"
            "    else:\n"
            "        print(json.dumps({'jsonrpc': '2.0', 'id': m['id'], 'result': {'isError': False, 'content': [{'type': 'text', 'text': 'not-json'}]}}), flush=True)\n"
        )
        non_json_mcp.chmod(0o755)
        bad_ctx = catalog_cases.RunContext(
            cli=non_json_mcp,
            work_root=self.root / "work_mcp_bad",
            fixtures={},
            assets={"nas_ut99_dc_dat": dat_file, "nas_uc2_k_weapons": kw_file},
        )
        self.assertEqual(tier2_boundaries._t2_e2e10_05(bad_ctx).status, "FAIL")
        self.assertEqual(tier2_boundaries._t2_e2e14_05(bad_ctx).status, "FAIL")

    def test_resolve_cli_and_work_root(self) -> None:
        self.assertEqual(common.resolve_cli(self.stub), self.stub)
        with self.assertRaises(FileNotFoundError):
            common.resolve_cli(self.root / "does_not_exist")

        prev_bin = os.environ.get("UNREALIZER_BIN")
        self.addCleanup(
            lambda: os.environ.__setitem__("UNREALIZER_BIN", prev_bin)
            if prev_bin is not None
            else os.environ.pop("UNREALIZER_BIN", None)
        )
        os.environ["UNREALIZER_BIN"] = str(self.stub)
        self.assertEqual(common.resolve_cli(), self.stub)

        os.environ["UNREALIZER_BIN"] = str(self.root / "nonexistent_env_bin")
        with self.assertRaises(FileNotFoundError):
            common.resolve_cli()
        os.environ.pop("UNREALIZER_BIN", None)

        prev_cli_env = os.environ.get("UNREALIZER_CLI")
        self.addCleanup(
            lambda: os.environ.__setitem__("UNREALIZER_CLI", prev_cli_env)
            if prev_cli_env is not None
            else os.environ.pop("UNREALIZER_CLI", None)
        )
        os.environ["UNREALIZER_CLI"] = str(self.root / "nonexistent_env_cli")
        with self.assertRaises(FileNotFoundError):
            common.resolve_cli()
        os.environ.pop("UNREALIZER_CLI", None)

        prev_out = os.environ.get("UNREALIZER_E2E_OUT")
        self.addCleanup(
            lambda: os.environ.__setitem__("UNREALIZER_E2E_OUT", prev_out)
            if prev_out is not None
            else os.environ.pop("UNREALIZER_E2E_OUT", None)
        )
        os.environ["UNREALIZER_E2E_OUT"] = str(self.root / "env_out")
        self.assertEqual(common.resolve_work_root("tiers"), self.root / "env_out/tiers")
        self.assertEqual(
            common.resolve_work_root("tiers", self.root / "explicit_out"),
            self.root / "explicit_out/tiers",
        )

    def test_mcp_session_and_stub_runner(self) -> None:
        mcp_out = self.root / "mcp_sandbox"
        resps, stderr = common.run_mcp_session(
            self.stub,
            [
                {"id": 1, "method": "tools/list"},
                {"id": 2, "method": "no/such/method"},
            ],
            mcp_out,
        )
        self.assertEqual(stderr, "")
        self.assertEqual(len(resps), 2)
        self.assertEqual(resps[0]["id"], 1)
        self.assertEqual(resps[1]["error"]["code"], -32601)

        out_dir = self.root / "stub_run"
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = run_tiers.main(
                [
                    "--tier",
                    "1",
                    "--feature",
                    "E2E-01,E2E-09",
                    "--skip-nas",
                    "--skip-blender",
                    "--skip-render",
                    "--cli",
                    str(self.stub),
                    "--out-dir",
                    str(out_dir),
                    "--workers",
                    "1",
                ]
            )
        self.assertEqual(rc, 0)
        rep = json.loads((out_dir / "e2e-tiers-report.json").read_text())
        self.assertEqual(rep["summary"]["failed"], 0)
        self.assertGreater(rep["summary"]["passed"], 0)

    def test_runner_nas_flags_and_mcp_edge_cases(self) -> None:
        from unittest import mock

        # Conflicting --skip-nas and --require-nas must fail argparse with exit code 2
        err_buf = io.StringIO()
        with contextlib.redirect_stderr(err_buf):
            with self.assertRaises(SystemExit) as cm:
                run_tiers.main(["--tier", "1", "--mode", "baseline", "--skip-nas", "--require-nas"])
        self.assertEqual(cm.exception.code, 2)

        # --mode dry-run --require-nas must fail when NAS assets are missing
        missing_assets = {
            k: (self.root / "missing_nas" / k if k.startswith("nas_") else v)
            for k, v in catalog_cases.discover_real_assets().items()
        }
        dry_dir = self.root / "dry_req_nas"
        with mock.patch.object(run_tiers, "discover_real_assets", return_value=missing_assets):
            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                rc = run_tiers.main(["--tier", "1", "--mode", "dry-run", "--require-nas", "--out-dir", str(dry_dir)])
        self.assertEqual(rc, 1)

        # MCP notification filtering, non-dict rejection, and missing response error
        notif_mcp = self.root / "bin/notif_mcp"
        notif_mcp.write_text(
            f"#!{sys.executable}\n"
            "import json, sys\n"
            "for line in sys.stdin:\n"
            "    m = json.loads(line)\n"
            "    if 'id' not in m: continue\n"
            "    if m['id'] == 1:\n"
            "        print(json.dumps({'jsonrpc': '2.0', 'method': 'notifications/progress', 'params': {}}), flush=True)\n"
            "    print(json.dumps({'jsonrpc': '2.0', 'id': m['id'], 'result': {'ok': True}}), flush=True)\n"
        )
        notif_mcp.chmod(0o755)
        resps, _ = common.run_mcp_session(notif_mcp, [{"id": 1, "method": "tools/list"}], self.root / "mcp_n")
        self.assertEqual(len(resps), 1)
        self.assertEqual(resps[0]["id"], 1)

        drop_mcp = self.root / "bin/drop_mcp"
        drop_mcp.write_text(
            f"#!{sys.executable}\n"
            "import json, sys\n"
            "for line in sys.stdin:\n"
            "    m = json.loads(line)\n"
            "    if m.get('method') == 'initialize':\n"
            "        print(json.dumps({'jsonrpc': '2.0', 'id': m['id'], 'result': {}}), flush=True)\n"
            "        sys.exit(0)\n"
        )
        drop_mcp.chmod(0o755)
        with self.assertRaises(RuntimeError):
            common.run_mcp_session(drop_mcp, [{"id": 1, "method": "tools/list"}], self.root / "mcp_d")

        null_mcp = self.root / "bin/null_mcp"
        null_mcp.write_text(
            f"#!{sys.executable}\n"
            "import json, sys\n"
            "for line in sys.stdin:\n"
            "    m = json.loads(line)\n"
            "    if m.get('method') == 'initialize':\n"
            "        print(json.dumps({'jsonrpc': '2.0', 'id': m['id'], 'result': {}}), flush=True)\n"
            "        print('null', flush=True)\n"
        )
        null_mcp.chmod(0o755)
        with self.assertRaises(RuntimeError):
            common.run_mcp_session(null_mcp, [{"id": 1, "method": "tools/list"}], self.root / "mcp_u")


if __name__ == "__main__":
    unittest.main()
