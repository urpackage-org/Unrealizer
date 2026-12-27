"""Headless UE 5.x: import each FBX character and dump the skin Unreal actually stored.

Run inside the editor:
  RIG_IN=<dir of Name/*.fbx> RIG_OUT=<dir> UnrealEditor-Cmd <Project>.uproject \
    -run=pythonscript -script=<abs>/scripts/ue_fbx_skin_dump.py -nullrhi -unattended -nosplash -stdout
Project plugins: PythonScriptPlugin, EditorScriptingUtilities, GeometryScripting.

Each RIG_IN/<Name>/ holds `<Stem>.fbx` (the character) and, from
`convert --to fbx`, `<Stem>_Anims/*.fbx` (one take per file). The character
is imported without its takes; each animation file is then imported onto the
character's Skeleton (Interchange "import only animations"), the way Unreal
expects animations at differing frame rates.

Writes RIG_OUT/<Name>.json: bone names, and per vertex its position (Unreal cm)
and every (bone, weight) pair read back from the imported SkeletalMesh's LOD 0;
plus, per animation file, the AnimSequence's length, frame count and every
bone's component-space position at its first, middle and last frame.
`scripts/fbx_skin_compare.py` checks the skin and `scripts/fbx_anim_compare.py`
the animations against the FBX files.
Characters already in RIG_OUT are skipped, so reruns resume.
"""
import json, os, unreal

src, out = os.environ["RIG_IN"], os.environ["RIG_OUT"]
os.makedirs(out, exist_ok=True)
interchange = unreal.InterchangeManager.get_interchange_manager_scripted()


def import_fbx(path, dest, animations=False, skeleton=None, sample_rate=0):
    """Interchange import of one FBX; returns the created assets. A non-zero
    sample_rate is the take's own rate for files whose rate FBX cannot name
    (convert writes them to <Stem>_Anims/unreal_import_rates.json)."""
    pipe = unreal.InterchangeGenericAssetsPipeline()
    anim_pipe = pipe.get_editor_property("animation_pipeline")
    anim_pipe.set_editor_property("import_animations", animations)
    if sample_rate:
        anim_pipe.set_editor_property("custom_bone_animation_sample_rate", int(round(sample_rate)))
    if skeleton is not None:
        common = pipe.get_editor_property("common_skeletal_meshes_and_animations_properties")
        common.set_editor_property("import_only_animations", True)
        common.set_editor_property("skeleton", skeleton)
    params = unreal.ImportAssetParameters()
    params.set_editor_property("is_automated", True)
    params.set_editor_property("override_pipelines", [unreal.SoftObjectPath(pipe.get_path_name())])
    source = unreal.InterchangeManager.create_source_data(path)
    result = interchange.import_asset(dest, source, params)
    objects = result[1] if isinstance(result, tuple) else []
    if not objects:
        objects = [unreal.load_asset(a) for a in unreal.EditorAssetLibrary.list_assets(dest, recursive=False)]
    return [o for o in objects if o is not None]


geo = unreal.GeometryScript_AssetUtils
weights_lib = unreal.GeometryScript_BoneWeights
report = {}
for name in sorted(os.listdir(src)):
    folder = os.path.join(src, name)
    found = sorted(f for f in os.listdir(folder) if f.endswith(".fbx")) if os.path.isdir(folder) else []
    if not found or os.path.isfile(os.path.join(out, name + ".json")):
        continue
    assets = import_fbx(os.path.join(folder, found[0]), "/Game/Fbx/" + name)
    meshes = [m for m in assets if isinstance(m, unreal.SkeletalMesh)]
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
    opts = unreal.AnimPoseEvaluationOptions()
    opts.set_editor_property("evaluation_type", unreal.AnimDataEvalType.RAW)
    opts.set_editor_property("should_retarget", False)
    opts.set_editor_property("optional_skeletal_mesh", mesh)
    poses = unreal.AnimPoseExtensions
    anim_lib = unreal.AnimationLibrary
    anim_dir = os.path.join(folder, found[0][:-4] + "_Anims")
    anim_files = sorted(f for f in os.listdir(anim_dir) if f.endswith(".fbx")) if os.path.isdir(anim_dir) else []
    rates_path = os.path.join(anim_dir, "unreal_import_rates.json")
    if os.path.isfile(rates_path):
        with open(rates_path) as f:
            rates = json.load(f)
    else:
        rates = {}
    anim_out = {}
    for fname in anim_files:
        stem = fname[:-4]
        made = import_fbx(os.path.join(anim_dir, fname), "/Game/Fbx/%s/Anims/%s" % (name, stem),
                          animations=True, skeleton=mesh.get_editor_property("skeleton"),
                          sample_rate=rates.get(stem, 0))
        anims = [a for a in made if isinstance(a, unreal.AnimSequence)]
        if len(anims) != 1:
            anim_out[stem] = {"error": "%d AnimSequences imported" % len(anims)}
            continue
        anim = anims[0]
        length = anim_lib.get_sequence_length(anim)
        frames = anim_lib.get_num_frames(anim)
        samples = []
        for f in sorted({0, frames // 2, frames}):
            t = anim_lib.get_time_at_frame(anim, f)
            pose = poses.get_anim_pose_at_time(anim, t, opts)
            pos = {}
            for b in bones:
                tr = poses.get_bone_pose(pose, b, unreal.AnimPoseSpaces.WORLD).translation
                pos[str(b)] = [tr.x, tr.y, tr.z]
            samples.append([t, pos])
        anim_out[stem] = {"asset": anim.get_path_name(), "length": length, "frames": frames,
                          "samples": samples}
    with open(os.path.join(out, name + ".json"), "w") as f:
        json.dump({"name": name, "asset": mesh.get_path_name(), "bones": [str(b) for b in bones],
                   "bone_heads": heads, "verts": verts, "anims": anim_out}, f)
    report[name] = {"asset": mesh.get_path_name(), "bones": len(bones), "verts": len(verts),
                    "anims": len(anim_files),
                    "anims_imported": sum("error" not in a for a in anim_out.values())}
    unreal.log("FBXDUMP %s %s" % (name, json.dumps(report[name])))

with open(os.path.join(out, "report.json"), "w") as f:
    json.dump(report, f, indent=2)
