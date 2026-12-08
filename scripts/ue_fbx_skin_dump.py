"""Headless UE 5.x: import each FBX character and dump the skin Unreal actually stored.

Run inside the editor:
  RIG_IN=<dir of Name/*.fbx> RIG_OUT=<dir> UnrealEditor-Cmd <Project>.uproject \
    -run=pythonscript -script=<abs>/scripts/ue_fbx_skin_dump.py -nullrhi -unattended -nosplash -stdout
Project plugins: PythonScriptPlugin, EditorScriptingUtilities, GeometryScripting.

Writes RIG_OUT/<Name>.json: bone names, and per vertex its position (Unreal cm)
and every (bone, weight) pair read back from the imported SkeletalMesh's LOD 0.
`scripts/fbx_skin_compare.py` checks that dump against the FBX file.
Characters already in RIG_OUT are skipped, so reruns resume.
"""
import json, os, unreal

src, out = os.environ["RIG_IN"], os.environ["RIG_OUT"]
os.makedirs(out, exist_ok=True)
tools = unreal.AssetToolsHelpers.get_asset_tools()
geo = unreal.GeometryScript_AssetUtils
weights_lib = unreal.GeometryScript_BoneWeights
report = {}
for name in sorted(os.listdir(src)):
    folder = os.path.join(src, name)
    found = [f for f in os.listdir(folder) if f.endswith(".fbx")] if os.path.isdir(folder) else []
    if not found or os.path.isfile(os.path.join(out, name + ".json")):
        continue
    task = unreal.AssetImportTask()
    task.set_editor_property("filename", os.path.join(folder, found[0]))
    task.set_editor_property("destination_path", "/Game/Fbx/" + name)
    task.set_editor_property("automated", True)
    task.set_editor_property("replace_existing", True)
    task.set_editor_property("save", True)
    tools.import_asset_tasks([task])
    meshes = [unreal.load_asset(p) for p in task.get_editor_property("imported_object_paths")]
    meshes = [m for m in meshes if isinstance(m, unreal.SkeletalMesh)]
    if not meshes:
        report[name] = {"error": "no SkeletalMesh imported"}
        continue
    mesh = meshes[0]
    dyn = unreal.DynamicMesh()
    geo.copy_mesh_from_skeletal_mesh(
        mesh, dyn, unreal.GeometryScriptCopyMeshFromAssetOptions(),
        unreal.GeometryScriptMeshReadLOD())
    # Library calls return (target mesh, out params...).
    info = weights_lib.get_all_bones_info(dyn)[1]
    bones = [b.name for b in info]
    heads = {str(b.name): [b.world_transform.translation.x, b.world_transform.translation.y,
                           b.world_transform.translation.z] for b in info}
    queries = unreal.GeometryScript_MeshQueries
    verts = []
    count = getattr(queries, "get_num_vertex_i_ds", None) or queries.get_num_vertex_ids
    for vid in range(count(dyn)):
        p, valid = queries.get_vertex_position(dyn, vid)
        if not valid:
            continue
        _, bw, ok = weights_lib.get_vertex_bone_weights(dyn, vid)
        verts.append([[p.x, p.y, p.z], [[str(bones[w.bone_index]), w.weight] for w in bw] if ok else []])
    with open(os.path.join(out, name + ".json"), "w") as f:
        json.dump({"name": name, "asset": mesh.get_path_name(), "bones": [str(b) for b in bones],
                   "bone_heads": heads, "verts": verts}, f)
    report[name] = {"asset": mesh.get_path_name(), "bones": len(bones), "verts": len(verts)}
    unreal.log("FBXDUMP %s %s" % (name, json.dumps(report[name])))

with open(os.path.join(out, "report.json"), "w") as f:
    json.dump(report, f, indent=2)
