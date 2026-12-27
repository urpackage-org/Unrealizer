#!/usr/bin/env python3
"""Compare the skin Unreal stored for an imported FBX with the FBX file itself.

    fbx_skin_compare.py <x.fbx> <ue_dump.json>

`ue_dump.json` comes from scripts/ue_fbx_skin_dump.py (run inside UE). The FBX
is read directly (binary FBX 7.x; zlib arrays). The axis change between the
file and Unreal is found by testing all 48 axis swaps/flips. Every FBX weight is
normalized per vertex (Unreal does the same) and compared with Unreal's weights
for the vertex at the same position; Unreal stores 8-bit weights by default, so
the tolerance is 3/255. Prints a JSON report; exit 0 when every vertex keeps
every bone with matching weights and every weighted bone sits where the FBX
bind pose puts it.
"""
import itertools
import json
import struct
import sys
import zlib

TOLERANCE = 3 / 255
POS_TOL = 0.01  # cm


def read_fbx(path):
    """Top-level node list of a binary FBX: (name, props, children)."""
    with open(path, "rb") as f:
        data = f.read()
    assert data.startswith(b"Kaydara FBX Binary"), "binary FBX expected"
    version = struct.unpack_from("<I", data, 23)[0]
    wide = version >= 7500
    head = "<3Q" if wide else "<3I"
    head_len = 24 if wide else 12

    def prop(at):
        kind = chr(data[at])
        at += 1
        scalar = {"Y": "<h", "C": "<?", "I": "<i", "F": "<f", "D": "<d", "L": "<q"}
        if kind in scalar:
            fmt = scalar[kind]
            return struct.unpack_from(fmt, data, at)[0], at + struct.calcsize(fmt)
        if kind in "SR":
            n = struct.unpack_from("<I", data, at)[0]
            return data[at + 4 : at + 4 + n], at + 4 + n
        count, enc, length = struct.unpack_from("<3I", data, at)
        raw = data[at + 12 : at + 12 + length]
        if enc == 1:
            raw = zlib.decompress(raw)
        fmt = {"f": "f", "d": "d", "l": "q", "i": "i", "b": "?"}[kind]
        return list(struct.unpack(f"<{count}{fmt}", raw)), at + 12 + length

    def node(at):
        end, count, _ = struct.unpack_from(head, data, at)
        if end == 0:
            return None, at + head_len + 1
        name_len = data[at + head_len]
        name = data[at + head_len + 1 : at + head_len + 1 + name_len].decode()
        at += head_len + 1 + name_len
        props = []
        for _ in range(count):
            value, at = prop(at)
            props.append(value)
        children = []
        while at < end:
            child, at = node(at)
            if child:
                children.append(child)
        return (name, props, children), end

    nodes, at = [], 27
    while True:
        n, at = node(at)
        if n is None:
            return nodes
        nodes.append(n)


def child(n, name):
    return next((c for c in n[2] if c[0] == name), None)


def fbx_skin(path):
    """Vertex positions and per-vertex {bone: weight} from the FBX clusters."""
    top = read_fbx(path)
    objects = {o[1][0]: o for o in child(("", [], top), "Objects")[2]}
    links = [(c[1][1], c[1][2]) for c in child(("", [], top), "Connections")[2]]
    geom = next(o for o in objects.values() if o[0] == "Geometry")
    flat = child(geom, "Vertices")[1][0]
    verts = [tuple(flat[i : i + 3]) for i in range(0, len(flat), 3)]
    weights = [{} for _ in verts]
    for cid, o in objects.items():
        if o[0] != "Deformer" or o[1][2] != b"Cluster":
            continue
        bone_id = next(src for src, dst in links if dst == cid and objects.get(src, ("",))[0] == "Model")
        bone = objects[bone_id][1][1].split(b"\x00\x01")[0].decode()
        idx, ws = child(o, "Indexes"), child(o, "Weights")
        for i, w in zip(idx[1][0] if idx else [], ws[1][0] if ws else []):
            weights[i][bone] = weights[i].get(bone, 0.0) + w
    heads = {}
    for o in objects.values():
        if o[0] == "Deformer" and o[1][2] == b"Cluster":
            link = child(o, "TransformLink")
            bone_id = next(src for src, dst in links if dst == o[1][0] and objects.get(src, ("",))[0] == "Model")
            heads[objects[bone_id][1][1].split(b"\x00\x01")[0].decode()] = tuple(link[1][0][12:15])
    return verts, weights, heads


def fold(name):
    return name.replace(" ", "_").replace("-", "_").lower()


def best_frame(src, dst):
    """Axis permutation + signs mapping FBX positions onto Unreal's."""
    def key(p):
        return tuple(round(c, 1) for c in p)

    targets = {key(p) for p in dst}
    sample = src[:: max(1, len(src) // 300)]
    best = None
    for perm in itertools.permutations(range(3)):
        for signs in itertools.product((1, -1), repeat=3):
            hits = sum(key(tuple(signs[k] * p[perm[k]] for k in range(3))) in targets for p in sample)
            if best is None or hits > best[0]:
                best = (hits, perm, signs)
    _, perm, signs = best
    return lambda p: tuple(signs[k] * p[perm[k]] for k in range(3)), perm, signs


def main():
    fbx_path, dump_path = sys.argv[1:3]
    verts, weights, heads = fbx_skin(fbx_path)
    with open(dump_path) as f:
        dump = json.load(f)
    ue = [(tuple(p), {fold(b): w for b, w in bw}) for p, bw in dump["verts"]]
    to_ue, perm, signs = best_frame(verts, [p for p, _ in ue])

    grid = {}
    for p, w in ue:
        grid.setdefault(tuple(round(c, 1) for c in p), []).append((p, w))

    missing_pos = 0
    max_diff = 0.0
    bad = 0
    over_4 = 0
    lost_bones = 0
    for v, w in zip(verts, weights):
        q = to_ue(v)
        k = tuple(round(c, 1) for c in q)
        cands = [c for dx in (-0.1, 0, 0.1) for dy in (-0.1, 0, 0.1) for dz in (-0.1, 0, 0.1)
                 for c in grid.get((round(k[0] + dx, 1), round(k[1] + dy, 1), round(k[2] + dz, 1)), [])]
        cands = [c for c in cands if max(abs(a - b) for a, b in zip(c[0], q)) <= POS_TOL]
        if not cands:
            missing_pos += 1
            continue
        total = sum(w.values())
        src = {fold(b): x / total for b, x in w.items()} if total else {}
        over_4 += len(src) > 4

        def diff(u):
            return max((abs(src.get(b, 0.0) - u.get(b, 0.0)) for b in set(src) | set(u)), default=0.0)

        best_u = min((c[1] for c in cands), key=diff)
        d = diff(best_u)
        max_diff = max(max_diff, d)
        bad += d > TOLERANCE
        # A weight under one 8-bit step can round to zero; that is not a loss.
        lost_bones += sum(1 for b in src if b not in best_u and src[b] > 1 / 255)

    ue_heads = {fold(b): p for b, p in dump.get("bone_heads", {}).items()}
    bone_offset = max((max(abs(a - b) for a, b in zip(to_ue(p), ue_heads[fold(n)]))
                       for n, p in heads.items() if fold(n) in ue_heads), default=None)
    bones_missing = sorted(n for n in heads if fold(n) not in ue_heads)
    report = {
        "fbx": fbx_path,
        "fbx_vertices": len(verts),
        "ue_vertices": len(ue),
        "axis_map": {"perm": perm, "signs": signs},
        "vertices_not_found_in_ue": missing_pos,
        "vertices_over_4": over_4,
        "influences_lost": lost_bones,
        "max_weight_diff": round(max_diff, 6),
        "max_weight_diff_steps_of_255": round(max_diff * 255, 2),
        "vertices_over_tolerance": bad,
        "weighted_bones_missing_in_ue": bones_missing,
        "max_bone_head_offset_cm": None if bone_offset is None else round(bone_offset, 5),
    }
    report["ok"] = (missing_pos == 0 and bad == 0 and lost_bones == 0 and not bones_missing
                    and bone_offset is not None and bone_offset <= POS_TOL)
    print(json.dumps(report))
    sys.exit(0 if report["ok"] else 1)


if __name__ == "__main__":
    main()
