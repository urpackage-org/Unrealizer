// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Convert assets between engines/formats.
//!
//! v1: thin dispatcher that validates inputs, calls into the library per target,
//! and writes a conversion report. Real target-package writers are added per
//! engine under `unrealizer_core::convert::<target>`.

use std::path::Path;

use anyhow::{bail, Context};
use std::io::Write;

use unrealizer_core::export::{fbx, gltf};
use unrealizer_core::files::{write_atomic, OutputGuard, StagedFiles};
use unrealizer_core::ir::scale::ExportScaleMode;
use unrealizer_core::{convert_material, convert_texture, ConvertedPackage, Provenance};

#[derive(serde::Serialize)]
struct ConvertOutput {
    source: String,
    target: String,
    asset: Option<String>,
    status: String,
    output: Option<String>,
    report: Option<String>,
    warnings: Vec<String>,
    errors: Vec<String>,
    /// Provenance extracted from the source package, if the converter was able
    /// to resolve a concrete asset and target writer for it.
    provenance: Option<unrealizer_core::convert::provenance::Provenance>,
}

#[derive(serde::Serialize)]
struct ConversionReport {
    source: String,
    target: String,
    asset: Option<String>,
    decisions: Vec<String>,
    preserved: Vec<String>,
    dropped: Vec<String>,
    defaulted: Vec<String>,
    needs_editor_steps: Vec<String>,
}

pub(super) struct Outputs<'a> {
    pub guard: OutputGuard,
    pub report: Option<&'a Path>,
    /// Print no result: the conversion is a step of a command that prints its own.
    pub quiet: bool,
}

impl<'a> Outputs<'a> {
    pub fn new(source: &Path, report: Option<&'a Path>) -> anyhow::Result<Self> {
        Ok(Self {
            guard: super::ue45::output_guard(source)?,
            report,
            quiet: false,
        })
    }

    pub fn quiet(source: &Path) -> anyhow::Result<Self> {
        let mut outputs = Self::new(source, None)?;
        outputs.quiet = true;
        Ok(outputs)
    }

    pub fn claim_report(&mut self) -> anyhow::Result<()> {
        if let Some(path) = self.report {
            self.guard.export(path)?;
        }
        Ok(())
    }

    pub fn summary(
        &self,
        source: &Path,
        target: &str,
        asset: &str,
        output: &Path,
    ) -> anyhow::Result<serde_json::Value> {
        let summary = self.summary_value(source, target, asset, output, &[]);
        if let Some(path) = self.report {
            super::write_json_atomic(path, &summary)?;
        }
        Ok(summary)
    }

    pub fn stage_gltf_summary(
        &self,
        files: &mut StagedFiles,
        source: &Path,
        asset: &str,
        output: &Path,
        warnings: &[String],
    ) -> anyhow::Result<serde_json::Value> {
        let summary = self.summary_value(source, "gltf", asset, output, warnings);
        if let Some(path) = self.report {
            files
                .stage(path, &serde_json::to_vec_pretty(&summary)?)
                .with_context(|| format!("failed to write {}", path.display()))?;
        }
        Ok(summary)
    }

    fn summary_value(
        &self,
        source: &Path,
        target: &str,
        asset: &str,
        output: &Path,
        warnings: &[String],
    ) -> serde_json::Value {
        let mut summary = serde_json::json!({
            "source": source.display().to_string(), "target": target, "asset": asset,
            "output": output.display().to_string(), "status": "ok",
        });
        if !warnings.is_empty() {
            summary["warnings"] = serde_json::json!(warnings);
        }
        summary
    }
}

fn supported_targets() -> &'static [(&'static str, &'static str)] {
    &[
        (
            "gltf",
            "one-folder glTF character (UE2 closure: mesh, skeleton, anims, slot textures)",
        ),
        (
            "fbx",
            "one-folder FBX: characters (UE1-UE5: mesh, skeleton, every skin weight, bind pose, skeletal animations as takes plus one FBX per animation for Unreal, slot textures) and static meshes (UE2-UE5)",
        ),
        ("png", "PNG texture export"),
        ("ue45", "UE4/UE5-style package (first modern hub writer)"),
        (
            "ut2004",
            "UT2004 static mesh sources (ASE + TGA + #exec script) for `ucc make`; -o is the UT2004 folder",
        ),
    ]
}

fn supported_target_names() -> Vec<String> {
    supported_targets()
        .iter()
        .map(|(t, _)| t.to_string())
        .collect()
}

fn describe_target(target: &str) -> Result<&str, String> {
    supported_targets()
        .iter()
        .find_map(|(t, d)| if *t == target { Some(d) } else { None })
        .copied()
        .ok_or_else(|| {
            let names = supported_target_names().join(", ");
            format!("unknown target `{target}`; supported: {names}")
        })
}

// Batch conversion still uses the original name and physical defaults.
pub use ConvertOptions as BakeSkeletalOptions;

/// glTF/FBX units and optional vertex-to-skeletal baking settings.
#[derive(Debug, Clone, Default)]
pub struct ConvertOptions<'a> {
    pub scale: ExportScaleMode,
    pub preset: Option<unrealizer_core::convert::vertex_to_skeletal::SkeletalBakePreset>,
    pub ref_rig: Option<&'a Path>,
    /// Inpaint weights that have no trustworthy match on `ref_rig`.
    pub inpaint_weights: bool,
    pub max_bones: Option<usize>,
}

#[allow(clippy::too_many_arguments)]
pub fn run(
    source: &Path,
    asset: Option<&str>,
    target: &str,
    _output: &Path,
    report_path: Option<&Path>,
    skins: &[std::path::PathBuf],
    search: &[std::path::PathBuf],
    anims: &[std::path::PathBuf],
    options: &ConvertOptions<'_>,
    json: bool,
) -> anyhow::Result<()> {
    let target_desc = describe_target(target).map_err(|e| anyhow::anyhow!("{e}"))?;

    let mut outputs = Outputs::new(source, report_path)?;
    for path in skins
        .iter()
        .chain(anims)
        .map(|p| p.as_path())
        .chain(options.ref_rig)
    {
        outputs.guard.protect(path);
    }
    if target == "gltf" || target == "fbx" {
        if options.preset.is_none()
            && (options.ref_rig.is_some() || options.max_bones.is_some())
            && !json
        {
            eprintln!("warning: --ref-rig / --max-bones are ignored without --bake-skeletal");
        }
        // FBX shares the character routes; it carries every skin influence
        // (glTF stops at 4 per vertex in Unreal's importer).
        let fbx = target == "fbx";
        let fbx_unsupported =
            |what: &str| anyhow::anyhow!("--to fbx does not support {what}: use --to gltf");
        let warn_ignored_anims = || {
            if !anims.is_empty() {
                eprintln!(
                    "warning: --anim is only supported when converting UE4/UE5 skeletal meshes to glTF"
                );
            }
        };
        let warn_ignored_bake = |what: &str| {
            if options.preset.is_some() && !json {
                eprintln!("warning: --bake-skeletal is ignored for {what}");
            }
        };
        let umap = super::ue45::is_ue45_umap(source);
        if umap && asset.is_none() {
            if fbx {
                return Err(fbx_unsupported("a UE4/UE5 map"));
            }
            warn_ignored_anims();
            warn_ignored_bake("a UE4/UE5 map");
            return gltf::with_default_scale(options.scale, || {
                super::ue45::convert_map_with_search(source, _output, search, json, outputs)
            });
        }
        if matches!(
            unrealizer_core::games::catalog::sniff_file(source).ok(),
            Some(unrealizer_core::games::catalog::FileKind::Psk)
        ) {
            return run_gltf_psk(
                source, asset, _output, outputs, skins, anims, options, json, fbx,
            );
        }
        if matches!(
            unrealizer_core::games::catalog::sniff_file(source).ok(),
            Some(unrealizer_core::games::catalog::FileKind::Psa)
        ) {
            anyhow::bail!(
                "{} is an ActorX .psa animation archive; convert a .psk mesh with `--anim {}`",
                source.display(),
                source.display()
            );
        }
        if umap
            || super::ue45::using_game()
            || source
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("uasset"))
        {
            if umap || fbx || super::ue45::using_game() {
                let loaded = super::ue45::load(source)?;
                if super::ue45::selects_map(&loaded, asset) {
                    if fbx {
                        return Err(fbx_unsupported("a UE4/UE5 map"));
                    }
                    warn_ignored_anims();
                    warn_ignored_bake("a UE4/UE5 map");
                    return gltf::with_default_scale(options.scale, || {
                        super::ue45::convert_map_with_search(source, _output, search, json, outputs)
                    });
                }
                if fbx {
                    warn_ignored_anims();
                    warn_ignored_bake("UE4/UE5 or .uasset meshes");
                    let (mesh, _) = super::ue45::read_mesh_named(&loaded, asset)?;
                    return write_mesh_fbx_dir(
                        source,
                        &mesh,
                        _output,
                        options.scale,
                        json,
                        outputs,
                    );
                }
            }
            warn_ignored_bake("UE4/UE5 or .uasset meshes");
            return gltf::with_default_scale(options.scale, || {
                super::ue45::export_textured_gltf_with_search(
                    source, asset, anims, search, _output, json, outputs,
                )
            });
        }
        warn_ignored_anims();
        if unrealizer_core::assets::ue1::is_loose_model_path(source) {
            return run_gltf_loose_model(source, asset, _output, outputs, options, json, fbx);
        }
        if unrealizer_core::games::catalog::sniff_file(source).ok()
            == Some(unrealizer_core::games::catalog::FileKind::Golem)
        {
            return run_gltf_golem(
                source, asset, _output, outputs, skins, search, options, json, fbx,
            );
        }
        if asset.is_none() && super::convert_map::is_map(source)? {
            if fbx {
                return Err(fbx_unsupported("a map"));
            }
            warn_ignored_bake("a map");
            return gltf::with_default_scale(options.scale, || {
                super::convert_map::run_guarded(source, _output, outputs, search, json)
            });
        }
        let found;
        let skins = if skins.is_empty() {
            found = auto_skins(source);
            for s in &found {
                outputs.guard.protect(s);
                eprintln!(
                    "using skins from {} (pass --skins to choose others)",
                    s.display()
                );
            }
            &found[..]
        } else {
            skins
        };
        return run_gltf_closure(
            source, asset, _output, outputs, skins, search, options, json, fbx,
        );
    }
    if options.preset.is_some() && !json {
        eprintln!("warning: --bake-skeletal is ignored for --to {target}");
    }
    if target == "ut2004" {
        if !anims.is_empty() {
            eprintln!("warning: --anim is ignored for --to ut2004");
        }
        return run_ut2004_static_mesh(source, asset, _output, search, json, outputs);
    }
    if !anims.is_empty() {
        eprintln!("warning: --anim is ignored for --to {target}");
    }

    let warnings: Vec<String> = Vec::new();
    let errors: Vec<String> = Vec::new();

    // v1 dispatcher is intentionally small: route by target string and asset
    // type as far as we have real writers, and fail clearly when a path is not
    // yet implemented. This is the surface both the GUI and AI agents call.
    let (status, output_path, mut report_msgs, pkg): (
        &str,
        Option<&Path>,
        Vec<String>,
        Option<ConvertedPackage>,
    ) = match target {
        "png" => {
            bail!("png texture export is exposed via `export-texture`; use `unrealizer export-texture --help`")
        }
        "ue45" => {
            // First modern-hub writer: load the package and route the first
            // texture (or the named asset) through the library. It writes
            // textures only so far, so anything else fails with a pointer to
            // the target that does handle it.
            let mut warnings: Vec<String> = Vec::new();
            let mut errors: Vec<String> = Vec::new();
            let mut resolved: Option<ConvertedPackage> = None;

            let (pkg, raw, bulk, optional) = if super::ue45::using_game()
                || source
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("uasset"))
                || super::ue45::is_ue45_umap(source)
            {
                let loaded = super::ue45::load(source)?;
                (loaded.package, loaded.data, loaded.bulk, loaded.optional)
            } else {
                let (pkg, raw) = super::open_package(source)?;
                (pkg, raw, None, None)
            };
            let selected = super::export_texture::select_texture(
                &pkg,
                &raw,
                bulk.as_deref(),
                optional.as_deref(),
                asset,
            )?;
            let routed = asset.or_else(|| {
                selected
                    .as_ref()
                    .map(|(i, _)| pkg.exports[*i].object_name.as_str())
            });
            if let Some(name) = routed {
                let provenance = Provenance::from_package(source.display().to_string(), &pkg, name);
                if let Some((_, texture)) = selected {
                    check_texture_layers(&texture)?;
                    match convert_texture(source, &texture, target) {
                        Ok(mut cp) => {
                            cp = cp.with_provenance(provenance);
                            resolved = Some(cp);
                        }
                        Err(_) => {
                            errors.push(format!("texture conversion path failed for `{name}`"))
                        }
                    }
                } else if let Ok(_material) = pkg.material_by_name(name, &raw) {
                    // material_by_name is not implemented in this commit, so this
                    // branch is currently unreachable; once material readers exist,
                    // route here.
                    match convert_material(source, &_material, target) {
                        Ok(mut cp) => {
                            cp = cp.with_provenance(provenance);
                            resolved = Some(cp);
                        }
                        Err(_) => errors
                            .push("material conversion path failed for the first export".into()),
                    }
                } else {
                    warnings.push(format!(
                        "export `{name}` is not a texture or material we can write yet"
                    ));
                }
            } else {
                warnings.push("package has no exports we can route yet".into());
            }

            let Some(converted) = resolved else {
                if let Some(e) = errors.first() {
                    bail!("{e}");
                }
                let file = source
                    .file_name()
                    .unwrap_or(source.as_os_str())
                    .to_string_lossy();
                let holds = unrealizer_core::diagnose::PackageContents::of(&pkg).describe();
                let why = match asset {
                    Some(name) => format!("`{name}` in {file} is not a texture"),
                    None => format!("{file} has no texture to write (it holds {holds})"),
                };
                bail!(
                    "--to ue45 writes textures only so far, and {why}.\n  What to do: \
                     For a character, mesh or map use `--to gltf` and import the result \
                     into Unreal Engine."
                );
            };
            ("ok", Some(_output), warnings, Some(converted))
        }
        other => bail!(
            "unsupported target `{other}`; run `unrealizer convert --help` for supported targets"
        ),
    };

    if let Some(ref p) = pkg {
        for w in p.warnings.clone() {
            report_msgs.push(w);
        }
        for e in p.errors.clone() {
            report_msgs.push(e);
        }
    }

    let output_str = output_path.map(|p: &Path| p.display().to_string());
    let report_str = report_path.map(|p| p.display().to_string());

    let mut report_obj = ConversionReport {
        source: source.display().to_string(),
        target: target.to_string(),
        asset: asset.map(String::from),
        decisions: Vec::new(),
        preserved: Vec::new(),
        dropped: Vec::new(),
        defaulted: Vec::new(),
        needs_editor_steps: vec![target_desc.to_string()],
    };

    let out_status = if let Some(ref p) = pkg {
        if !p.errors.is_empty() {
            "error"
        } else if !p.warnings.is_empty() {
            "partial"
        } else {
            "ok"
        }
    } else {
        status
    };
    let out_output = pkg.as_ref().and_then(|p| {
        if p.body_bytes.is_empty() {
            None
        } else {
            Some(output_str.clone().unwrap_or_else(|| "<no path>".into()))
        }
    });
    let out_report = report_str.clone();
    let out_warnings: Vec<String> = if let Some(ref p) = pkg {
        p.warnings.clone()
    } else {
        warnings.clone()
    };
    let out_errors: Vec<String> = if let Some(ref p) = pkg {
        p.errors.clone()
    } else {
        errors.clone()
    };

    // With errors nothing is written, but they are still printed below.
    let failed = pkg.as_ref().is_some_and(|p| !p.errors.is_empty());
    if let Some(p) = pkg.as_ref().filter(|_| !failed) {
        if let Some(path) = output_path {
            outputs.guard.package(path)?;
            outputs.claim_report()?;
            write_atomic(path, &p.body_bytes)
                .with_context(|| format!("failed to write {}", path.display()))?;
            if report_path.is_some() {
                report_obj
                    .needs_editor_steps
                    .push(format!("written: {}", path.display()));
            }
        }
    }
    if let Some(path) = report_path.filter(|_| !failed) {
        super::write_json_atomic(path, &report_obj)?;
    }

    if json {
        let out = ConvertOutput {
            source: source.display().to_string(),
            target: target.to_string(),
            asset: asset.map(String::from),
            status: out_status.to_string(),
            output: out_output,
            report: out_report,
            warnings: out_warnings,
            errors: out_errors,
            provenance: pkg.as_ref().and_then(|p| p.provenance.clone()),
        };
        serde_json::to_writer_pretty(std::io::stdout(), &out)?;
        std::io::stdout().write_all(b"\n")?;
    } else {
        printer(
            source,
            target,
            asset,
            out_status,
            &out_output,
            &out_report,
            &out_warnings,
            &out_errors,
            target_desc,
        );
    }

    if failed {
        bail!("conversion had errors");
    }
    Ok(())
}

fn check_texture_layers(texture: &unrealizer_core::ir::IrTexture) -> anyhow::Result<()> {
    if texture.layer_count() > 1 {
        bail!("--to ue45 cannot preserve the layers of {}. Use export-texture to save every face or layer.", texture.name);
    }
    Ok(())
}

fn append_skin_dirs(dirs: &mut Vec<std::path::PathBuf>, skins: &[std::path::PathBuf]) {
    for skin in skins {
        let dir = skin
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        if !dirs.iter().any(|d| d == dir) {
            dirs.push(dir.to_path_buf());
        }
    }
}

/// `--to gltf`: write one folder (`<asset>.gltf`, `<asset>.bin`,
/// `textures/<TexName>.png`, `closure.json`) from a UE2 skeletal character
/// or a UE1 vertex-animated mesh (`LodMesh` / `Mesh`).
/// Skin packages a UE2 game keeps next to a mesh package: for
/// `<install>/Animations/X.ukx`, `<install>/Textures/PlayerSkins.utx`
/// (characters) or `WeaponSkins.utx` (Weapons.ukx), or UC2's skin packages
/// (`uc2_skins::skin_packages`). Empty when not found.
fn auto_skins(source: &Path) -> Vec<std::path::PathBuf> {
    let ext = source
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext != "ukx" {
        return Vec::new();
    }
    let Some(root) = source.parent().and_then(Path::parent) else {
        return Vec::new();
    };
    let stem = source
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let wanted = if stem.contains("weapon") {
        "WeaponSkins.utx"
    } else {
        "PlayerSkins.utx"
    };
    let in_textures = |name: &str| {
        ["Textures", "textures"]
            .iter()
            .map(|d| root.join(d).join(name))
            .find(|p| p.is_file())
    };
    if let Some(p) = in_textures(wanted) {
        return vec![p];
    }
    // UC2 keeps character skins in T_CharacterSkins.utx, cinematic ones in
    // T_CinematicSkins.utx, and weapon, pickup and vehicle skins apart.
    let file = source.file_name().and_then(|n| n.to_str()).unwrap_or("");
    unrealizer_core::assets::ue2::uc2_skins::skin_packages(file)
        .into_iter()
        .filter_map(in_textures)
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn run_gltf_closure(
    source: &Path,
    asset: Option<&str>,
    output_dir: &Path,
    outputs: Outputs<'_>,
    skins: &[std::path::PathBuf],
    search: &[std::path::PathBuf],
    options: &ConvertOptions<'_>,
    json: bool,
    fbx: bool,
) -> anyhow::Result<()> {
    use unrealizer_core::convert::character::{
        load_ue1_skeletal_closure, load_ue1_vertex_closure, load_ue2_closure, load_ue3_closure,
        resolve_ue2_slots_from_search,
    };
    use unrealizer_core::ir::closure::CharacterSource;
    use unrealizer_core::package::{EngineGeneration, Package};

    let (pkg, data) =
        Package::open(source).with_context(|| format!("failed to parse {}", source.display()))?;
    let generation = pkg.header.generation;
    if matches!(generation, EngineGeneration::Ue4 | EngineGeneration::Ue5) {
        if options.preset.is_some() && !json {
            eprintln!("warning: --bake-skeletal is ignored for UE4/UE5 meshes");
        }
        if fbx {
            let loaded = super::ue45::load(source)?;
            let (mesh, _) = super::ue45::read_mesh_named(&loaded, asset)?;
            return write_mesh_fbx_dir(source, &mesh, output_dir, options.scale, json, outputs);
        }
        return gltf::with_default_scale(options.scale, || {
            super::ue45::export_textured_gltf_with_search(
                source,
                asset,
                &[],
                search,
                output_dir,
                json,
                outputs,
            )
        });
    }
    if !matches!(
        generation,
        EngineGeneration::Ue1 | EngineGeneration::Ue2 | EngineGeneration::Ue3
    ) {
        bail!(
            "gltf conversion is implemented for UE1-UE5 meshes; {} is {}",
            source.display(),
            generation
        );
    }

    // UE2/UE3 StaticMeshes convert directly to a mesh:
    // either when named explicitly with `--asset`, or when the package has no
    // SkeletalMesh exports (e.g., `.usx` files without `--asset`).
    if let Some((name, extra_count)) = pick_gltf_static_mesh(&pkg, asset) {
        if options.preset.is_some() && !json {
            eprintln!("warning: --bake-skeletal is ignored for StaticMesh exports");
        }
        if !skins.is_empty() && !json {
            eprintln!("  note: --skin is ignored when exporting a StaticMesh");
        }
        if asset.is_none() && extra_count > 0 && !json {
            eprintln!(
                "  note: picked {name} ({extra_count} other StaticMesh export(s) in this package; use --asset <name> to choose)"
            );
        }
        if fbx {
            let mesh =
                super::export_mesh::read_legacy_static_mesh(&pkg, &data, Some(name), source)?;
            return write_mesh_fbx_dir(source, &mesh, output_dir, options.scale, json, outputs);
        }
        return run_gltf_static_mesh(
            source,
            &pkg,
            &data,
            name,
            output_dir,
            search,
            json,
            options.scale,
            outputs,
        );
    }

    // Shared with the search packages (one read per batch worker).
    let skin_packages: Vec<unrealizer_core::convert::map::SharedPackage> = skins
        .iter()
        .map(|p| {
            unrealizer_core::convert::map::open_shared(p)
                .with_context(|| format!("failed to parse {}", p.display()))
        })
        .collect::<anyhow::Result<_>>()?;
    let skin_refs: Vec<(&Package, &[u8])> = skin_packages
        .iter()
        .map(|s| (&s.0, s.1.as_slice()))
        .collect();

    let package_name = source
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Package")
        .to_string();
    let closure = if generation == EngineGeneration::Ue1 {
        let src = CharacterSource::Ue1Package {
            path: source.display().to_string(),
            package_name,
            object_name: asset.map(String::from),
        };
        let dirs = unrealizer_core::convert::map::default_search_dirs(source, search);
        if unrealizer_core::assets::ue1::has_skeletal_mesh(&pkg, asset) {
            load_ue1_skeletal_closure(src, &pkg, &data, asset, &skin_refs, &dirs)
        } else {
            load_ue1_vertex_closure(src, &pkg, &data, asset, &skin_refs, &dirs)
        }
    } else if generation == EngineGeneration::Ue3 {
        load_ue3_closure(
            CharacterSource::Ue3Package {
                path: source.display().to_string(),
                package_name,
                object_name: asset.map(String::from),
            },
            &pkg,
            &data,
            asset,
        )
        .map(|mut closure| {
            let mut dirs = unrealizer_core::convert::map::default_search_dirs(source, search);
            append_skin_dirs(&mut dirs, skins);
            unrealizer_core::convert::character::resolve_ue3_slots_from_search(
                &mut closure,
                &pkg,
                &data,
                &dirs,
            );
            closure
        })
    } else {
        load_ue2_closure(
            CharacterSource::Ue2Package {
                path: source.display().to_string(),
                package_name,
                object_name: asset.map(String::from),
            },
            &pkg,
            &data,
            asset,
            &skin_refs,
        )
        .map(|mut closure| {
            let dirs = unrealizer_core::convert::map::default_search_dirs(source, search);
            resolve_ue2_slots_from_search(&mut closure, &pkg, &data, &dirs);
            closure
        })
    }
    .context("failed to load mesh closure")
    .map_err(|e| super::explain_missing_asset(e, source))?;

    write_gltf_closure_dir(
        source, asset, closure, output_dir, outputs, options, json, fbx,
    )
}

fn write_mesh_fbx_dir(
    source: &Path,
    mesh: &unrealizer_core::ir::IrSkeletalMesh,
    output_dir: &Path,
    scale: ExportScaleMode,
    json: bool,
    mut outputs: Outputs<'_>,
) -> anyhow::Result<()> {
    let name = sanitize_output_stem(&mesh.name);
    let output = output_dir.join(format!("{name}.fbx"));
    outputs.guard.export(&output)?;
    outputs.claim_report()?;
    std::fs::create_dir_all(output_dir)
        .with_context(|| format!("failed to create {}", output_dir.display()))?;
    let bytes = fbx::export_mesh_as_with_scale(mesh, fbx::FbxFormat::Binary, scale)
        .context("failed to build FBX document")?;
    write_atomic(&output, &bytes)
        .with_context(|| format!("failed to write {}", output.display()))?;
    outputs.summary(source, "fbx", &mesh.name, &output)?;
    if json {
        let out = serde_json::json!({
            "source": source.display().to_string(),
            "target": "fbx",
            "asset": mesh.name,
            "status": "ok",
            "output": output.display().to_string(),
            "vertices": mesh.vertices.len(),
            "bones": mesh.skeleton.bone_count(),
        });
        serde_json::to_writer_pretty(std::io::stdout(), &out)?;
        std::io::stdout().write_all(b"\n")?;
    } else {
        println!(
            "Exported {}: {} vertices, {} bones",
            output.display(),
            mesh.vertices.len(),
            mesh.skeleton.bone_count()
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_gltf_golem(
    source: &Path,
    asset: Option<&str>,
    output_dir: &Path,
    outputs: Outputs<'_>,
    skins: &[std::path::PathBuf],
    search: &[std::path::PathBuf],
    options: &ConvertOptions<'_>,
    json: bool,
    fbx: bool,
) -> anyhow::Result<()> {
    use unrealizer_core::convert::character::load_golem_closure;
    use unrealizer_core::package::Package;

    let raw =
        std::fs::read(source).with_context(|| format!("failed to read {}", source.display()))?;
    let abs_source = std::fs::canonicalize(source).unwrap_or_else(|_| {
        if source.is_relative() {
            std::env::current_dir()
                .map(|cwd| cwd.join(source))
                .unwrap_or_else(|_| source.to_path_buf())
        } else {
            source.to_path_buf()
        }
    });

    let mut gem_paths = Vec::new();
    let mut pkg_paths = Vec::new();
    for p in skins {
        if unrealizer_core::games::catalog::sniff_file(p).ok()
            == Some(unrealizer_core::games::catalog::FileKind::Golem)
        {
            gem_paths.push(p.clone());
        } else {
            pkg_paths.push(p.clone());
        }
    }

    let gem_bytes: Vec<(std::path::PathBuf, Vec<u8>)> = gem_paths
        .iter()
        .map(|p| {
            std::fs::read(p)
                .with_context(|| format!("failed to read {}", p.display()))
                .map(|b| (p.clone(), b))
        })
        .collect::<anyhow::Result<_>>()?;
    let gem_refs: Vec<(&Path, &[u8])> = gem_bytes
        .iter()
        .map(|(p, b)| (p.as_path(), b.as_slice()))
        .collect();

    let skin_data: Vec<Vec<u8>> = pkg_paths
        .iter()
        .map(|p| Package::read_bytes(p).with_context(|| format!("failed to read {}", p.display())))
        .collect::<anyhow::Result<_>>()?;
    let skin_packages: Vec<Package> = pkg_paths
        .iter()
        .zip(&skin_data)
        .map(|(p, bytes)| {
            Package::parse(bytes).with_context(|| format!("failed to parse {}", p.display()))
        })
        .collect::<anyhow::Result<_>>()?;
    let skin_refs: Vec<(&Package, &[u8])> = skin_packages
        .iter()
        .zip(&skin_data)
        .map(|(p, bytes)| (p, bytes.as_slice()))
        .collect();

    let mut extra_search = search.to_vec();
    append_skin_dirs(&mut extra_search, &pkg_paths);
    let search_dirs =
        unrealizer_core::convert::map::default_search_dirs(&abs_source, &extra_search);

    let closure = load_golem_closure(
        &abs_source,
        &raw,
        asset,
        &gem_refs,
        &skin_refs,
        &search_dirs,
    )
    .context("failed to load Golem .gem closure")?;

    write_gltf_closure_dir(
        &abs_source,
        asset,
        closure,
        output_dir,
        outputs,
        options,
        json,
        fbx,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_gltf_psk(
    source: &Path,
    asset: Option<&str>,
    output_dir: &Path,
    outputs: Outputs<'_>,
    skins: &[std::path::PathBuf],
    anims: &[std::path::PathBuf],
    options: &ConvertOptions<'_>,
    json: bool,
    fbx: bool,
) -> anyhow::Result<()> {
    use unrealizer_core::assets::psk::load_psk_character;
    use unrealizer_core::games::catalog::{sniff_file, FileKind};
    use unrealizer_core::ir::closure::CharacterSource;
    use unrealizer_core::ir::CharacterClosure;

    let abs_source = std::fs::canonicalize(source).unwrap_or_else(|_| {
        if source.is_relative() {
            std::env::current_dir()
                .map(|cwd| cwd.join(source))
                .unwrap_or_else(|_| source.to_path_buf())
        } else {
            source.to_path_buf()
        }
    });
    let mut psa_paths: Vec<std::path::PathBuf> = anims.to_vec();
    for p in skins {
        if sniff_file(p).ok() == Some(FileKind::Psa) && !psa_paths.contains(p) {
            psa_paths.push(p.clone());
        }
    }
    let character = load_psk_character(source, asset, &psa_paths)
        .with_context(|| format!("failed to read ActorX .psk {}", source.display()))?;

    // A `.psk` names materials only; its skins come from the class script
    // that imports it, when one sits beside the model folder.
    let textures = unrealizer_core::assets::ue1::psk_script_skins(&abs_source, &character.mesh);
    let mut closure = CharacterClosure::new(
        CharacterSource::ActorXPsk {
            path: abs_source.display().to_string(),
        },
        character,
    );
    closure.materials = closure
        .character
        .mesh
        .materials
        .iter()
        .zip(&textures)
        .map(|(slot, tex)| {
            tex.as_ref().map(|t| {
                unrealizer_core::ir::material::translate_legacy_to_pbr(
                    &t.name,
                    Some(t.clone()),
                    None,
                    None,
                    slot.poly_flags,
                    false,
                )
            })
        })
        .collect();
    closure.textures = textures;

    write_gltf_closure_dir(
        &abs_source,
        asset,
        closure,
        output_dir,
        outputs,
        options,
        json,
        fbx,
    )
}

/// A loose UE1 vertex mesh (`.3d` pair or `.mac` import script) with the
/// script's PCX skins, as one glTF folder.
fn run_gltf_loose_model(
    source: &Path,
    asset: Option<&str>,
    output_dir: &Path,
    mut outputs: Outputs<'_>,
    options: &ConvertOptions<'_>,
    json: bool,
    fbx: bool,
) -> anyhow::Result<()> {
    use unrealizer_core::ir::closure::CharacterSource;
    use unrealizer_core::ir::{CharacterClosure, IrCharacter};

    let model = unrealizer_core::assets::ue1::load_loose_asset(source, asset)
        .with_context(|| format!("failed to open UE1 vertex mesh {}", source.display()))?;
    outputs.guard.protect(&model.data_path);
    for path in model.anim_path.iter().chain(&model.script) {
        outputs.guard.protect(path);
    }
    let abs = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let mut character = IrCharacter::new(model.mesh.name.clone());
    character.skeleton = model.mesh.skeleton.clone();
    character.mesh = model.mesh;
    character.sync_mesh_skeleton();
    let slot_count = character.mesh.materials.len();
    let mut closure = CharacterClosure::new(
        CharacterSource::Ue1VertexMesh {
            data_path: abs(&model.data_path).display().to_string(),
            anim_path: model
                .anim_path
                .as_deref()
                .map(|p| abs(p).display().to_string())
                .unwrap_or_default(),
            object_name: asset.map(str::to_string),
        },
        character,
    );
    closure.textures = model.slot_textures;
    closure.textures.resize(slot_count, None);
    closure.materials = closure
        .character
        .mesh
        .materials
        .iter()
        .zip(&closure.textures)
        .enumerate()
        .map(|(i, (slot, tex))| {
            let name = tex
                .as_ref()
                .map(|t| t.name.clone())
                .unwrap_or_else(|| format!("Skin{i}"));
            Some(unrealizer_core::ir::material::translate_legacy_to_pbr(
                &name,
                tex.clone(),
                None,
                None,
                slot.poly_flags,
                false,
            ))
        })
        .collect();
    write_gltf_closure_dir(
        &abs(source),
        asset,
        closure,
        output_dir,
        outputs,
        options,
        json,
        fbx,
    )
}

pub(crate) fn sanitize_output_stem(name: &str) -> String {
    unrealizer_core::export::gltf::sanitize_file_stem(name, "asset")
}

/// Load a reference skeletal character from a `.psk` file or a UE1/UE2/UE3 package.
/// The biggest skeletal mesh: packages hold loose heads next to whole bodies.
fn biggest_skeletal_mesh(pkg: &unrealizer_core::package::Package) -> Option<&str> {
    use unrealizer_core::assets::common::export_class_name;
    pkg.exports
        .iter()
        .filter(|e| export_class_name(pkg, e).eq_ignore_ascii_case("SkeletalMesh"))
        .rev()
        .max_by_key(|e| e.serial_size)
        .map(|e| e.object_name.as_str())
}

fn load_reference_rig(ref_path: &Path) -> anyhow::Result<unrealizer_core::ir::IrCharacter> {
    use unrealizer_core::convert::character::{
        load_ue1_skeletal_closure, load_ue2_closure, load_ue3_closure,
    };
    use unrealizer_core::games::catalog::{sniff_file, FileKind};
    use unrealizer_core::ir::closure::CharacterSource;
    use unrealizer_core::ir::IrCharacter;
    use unrealizer_core::package::{EngineGeneration, Package};

    let is_psk = matches!(sniff_file(ref_path).ok(), Some(FileKind::Psk))
        || ref_path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("psk"));
    let mut character = if is_psk {
        let bytes = std::fs::read(ref_path)
            .with_context(|| format!("failed to read reference rig {}", ref_path.display()))?;
        let stem = ref_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("ReferenceRig");
        let mesh = unrealizer_core::assets::psk::read_psk(stem, &bytes)
            .with_context(|| format!("failed to parse reference .psk {}", ref_path.display()))?;
        let mut ch = IrCharacter::new(mesh.name.clone());
        ch.skeleton = mesh.skeleton.clone();
        ch.mesh = mesh;
        ch
    } else {
        let (pkg, data) = Package::open(ref_path)
            .with_context(|| format!("failed to parse reference rig {}", ref_path.display()))?;
        let package_name = ref_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("RefPkg")
            .to_string();
        let mesh = biggest_skeletal_mesh(&pkg);
        let object_name = mesh.map(String::from);
        let closure = match pkg.header.generation {
            EngineGeneration::Ue1 => load_ue1_skeletal_closure(
                CharacterSource::Ue1Package {
                    path: ref_path.display().to_string(),
                    package_name,
                    object_name,
                },
                &pkg,
                &data,
                mesh,
                &[],
                &[],
            ),
            EngineGeneration::Ue2 => load_ue2_closure(
                CharacterSource::Ue2Package {
                    path: ref_path.display().to_string(),
                    package_name,
                    object_name,
                },
                &pkg,
                &data,
                mesh,
                &[],
            ),
            EngineGeneration::Ue3 => load_ue3_closure(
                CharacterSource::Ue3Package {
                    path: ref_path.display().to_string(),
                    package_name,
                    object_name,
                },
                &pkg,
                &data,
                mesh,
            ),
            other => bail!(
                "--ref-rig supports .psk or UE1/UE2/UE3 skeletal packages; {} is {other}",
                ref_path.display()
            ),
        }
        .with_context(|| {
            format!(
                "failed to load skeletal reference rig from {}",
                ref_path.display()
            )
        })?;
        closure.character
    };

    character.sync_mesh_skeleton();
    if character.skeleton.bone_count() < 2 {
        bail!(
            "reference rig {} has only {} bone(s); a skeletal rig with at least 2 bones is required",
            ref_path.display(),
            character.skeleton.bone_count()
        );
    }
    Ok(character)
}

/// Bake a UE1 vertex-animated closure's character into a skeletal rig + bone animations.
fn bake_closure_vertex_to_skeletal(
    closure: &mut unrealizer_core::ir::CharacterClosure,
    preset: unrealizer_core::convert::vertex_to_skeletal::SkeletalBakePreset,
    options: &ConvertOptions<'_>,
    json: bool,
) -> anyhow::Result<()> {
    use unrealizer_core::convert::vertex_to_skeletal::{
        bake_character_vertex_to_skeletal, bake_character_with_reference_rig, SkeletalBakePreset,
        VertexToSkeletalOptions,
    };
    use unrealizer_core::ir::fidelity::FidelitySeverity;

    let mut opts = VertexToSkeletalOptions::for_preset(preset);
    opts.max_bones = options.max_bones;
    opts.weight_inpainting = options.inpaint_weights;

    let (mut baked, report) = if let Some(ref_path) = options.ref_rig {
        let ref_char = load_reference_rig(ref_path)?;
        let text = format!("reference rig: {}", ref_char.name);
        if !json {
            eprintln!("  {text}");
        }
        closure
            .report
            .note(FidelitySeverity::Info, "skeleton", text);
        opts.reference_rig = Some(ref_char);
        bake_character_with_reference_rig(&closure.character, &opts).with_context(|| {
            format!(
                "failed to bake {} with reference rig {}",
                closure.character.name,
                ref_path.display()
            )
        })?
    } else {
        bake_character_vertex_to_skeletal(&closure.character, &opts)
            .with_context(|| format!("failed to bake {} to skeletal rig", closure.character.name))?
    };

    // Baking rebuilds the mesh in the source coordinate system.
    baked.mesh.meters_per_uu = closure.character.mesh.meters_per_uu;
    baked.mesh.legacy_placement = closure.character.mesh.legacy_placement;
    closure.character = baked;

    let preset_name = match preset {
        SkeletalBakePreset::GameReady => "game-ready",
        SkeletalBakePreset::HighFidelity => "high-fidelity",
        SkeletalBakePreset::Lossless => "lossless",
    };
    let summary = format!(
        "baked vertex->skeletal ({preset_name}): {} bones ({} aux), {} morphs, mean/p95/max {:.3}/{:.3}/{:.3} UU, {} flips",
        report.bone_count,
        report.aux_bone_count,
        report.residual_morph_count,
        report.mean_error_uu,
        report.p95_error_uu,
        report.max_error_uu,
        report.flip_count,
    );
    if !json {
        eprintln!("  {summary}");
    }
    closure
        .report
        .note(FidelitySeverity::Info, "skeleton", summary);
    if let Some(cap) = options.max_bones.filter(|&cap| report.bone_count > cap) {
        let text = format!(
            "--max-bones {cap} not met: the rig has {} bones",
            report.bone_count
        );
        if !json {
            eprintln!("warning: {text}");
        }
        closure
            .report
            .note(FidelitySeverity::Warning, "skeleton", text);
    }
    closure.report.preserve(format!(
        "skeletal bake ({preset_name}): {} animations, {} bones",
        closure.character.animations.len(),
        report.bone_count
    ));

    Ok(())
}

/// One folder per character: `<Name>.gltf` + `.bin` (or `<Name>.fbx` when
/// `fbx`), `textures/*.png` and `closure.json`.
#[allow(clippy::too_many_arguments)]
fn write_gltf_closure_dir(
    source: &Path,
    asset: Option<&str>,
    mut closure: unrealizer_core::ir::CharacterClosure,
    output_dir: &Path,
    mut outputs: Outputs<'_>,
    options: &ConvertOptions<'_>,
    json: bool,
    fbx: bool,
) -> anyhow::Result<()> {
    use unrealizer_core::convert::vertex_to_skeletal::SkeletalBakePreset;
    use unrealizer_core::export::gltf::closure_texture_files;

    let mut baked_lossless_fbx = false;
    if let Some(preset) = options.preset {
        let is_unrigged_vertex_mesh = !closure.character.mesh.morph_targets.is_empty()
            && closure.character.skeleton.bone_count() <= 1
            && closure.character.mesh.skeleton.bone_count() <= 1
            && closure.character.animations.is_empty();
        if is_unrigged_vertex_mesh {
            bake_closure_vertex_to_skeletal(&mut closure, preset, options, json)?;
            if fbx && preset == SkeletalBakePreset::Lossless {
                baked_lossless_fbx = true;
                if !json {
                    eprintln!(
                        "warning: FBX export does not write morph targets; only the skeletal tracks will be exported (use --to gltf to preserve lossless residual morphs)"
                    );
                }
            }
        } else if !json {
            if closure.character.mesh.morph_targets.is_empty() {
                eprintln!(
                    "  note: --bake-skeletal skipped for `{}` (mesh has no vertex morph frames)",
                    closure.character.name
                );
            } else {
                eprintln!(
                    "warning: --bake-skeletal skipped for `{}` (mesh is already rigged: {} bones, {} animations)",
                    closure.character.name,
                    closure.character.skeleton.bone_count(),
                    closure.character.animations.len()
                );
            }
        }
    }

    std::fs::create_dir_all(output_dir)
        .with_context(|| format!("failed to create {}", output_dir.display()))?;
    let textures_dir = output_dir.join("textures");
    std::fs::create_dir_all(&textures_dir)
        .with_context(|| format!("failed to create {}", textures_dir.display()))?;

    let raw_name = asset
        .map(str::to_string)
        .unwrap_or_else(|| closure.character.name.clone());
    let asset_name = sanitize_output_stem(&raw_name);
    let target = if fbx { "fbx" } else { "gltf" };
    let closure_json_path = output_dir.join("closure.json");
    outputs.guard.export(&closure_json_path)?;
    let pngs: Vec<_> = closure_texture_files(&closure)
        .into_iter()
        .map(|(file_name, texture)| (textures_dir.join(file_name), texture))
        .collect();
    for (path, _) in &pngs {
        outputs.guard.export(path)?;
    }
    let mut skin_loss = None;
    let (gltf_path, vertex_count, bone_count, animation_count) = if fbx {
        let path = output_dir.join(format!("{asset_name}.fbx"));
        let names: Vec<String> = closure
            .materials
            .iter()
            .enumerate()
            .map(|(i, m)| {
                m.as_ref()
                    .map_or_else(|| format!("Mat{i}"), |m| m.name.clone())
            })
            .collect();
        let text = fbx::export_character_with_scale(
            &closure.character,
            &names,
            true,
            fbx::FbxFormat::Binary,
            options.scale,
        )
        .context("failed to build FBX document")?;
        outputs.guard.export(&path)?;
        let c = &closure.character;
        let anim_dir = output_dir.join(format!("{asset_name}_Anims"));
        let rates_path = anim_dir.join("unreal_import_rates.json");
        let mut used = std::collections::HashSet::new();
        let mut animations = Vec::new();
        let mut custom_rates = serde_json::Map::new();
        for seq in c.animations.iter().filter(|a| !a.tracks.is_empty()) {
            let base = sanitize_output_stem(&seq.name);
            let mut stem = base.clone();
            let mut n = 2;
            while !used.insert(stem.to_ascii_lowercase()) {
                stem = format!("{base}_{n}");
                n += 1;
            }
            let anim_path = anim_dir.join(format!("{stem}.fbx"));
            outputs.guard.export(&anim_path)?;
            animations.push((seq, anim_path));
            if let Some(rate) = fbx::unreal_import_frame_rate(seq) {
                custom_rates.insert(stem, serde_json::json!(rate));
            }
        }
        let takes = animations.len();
        if takes > 0 {
            outputs.guard.export(&rates_path)?;
        }
        outputs.claim_report()?;
        write_atomic(&path, &text)
            .with_context(|| format!("failed to write {}", path.display()))?;
        // Unreal imports every take of one file at one frame rate.
        if takes > 0 {
            std::fs::create_dir_all(&anim_dir)
                .with_context(|| format!("failed to create {}", anim_dir.display()))?;
            for (seq, anim_path) in animations {
                let bytes =
                    fbx::export_animation_with_scale(c, seq, fbx::FbxFormat::Binary, options.scale)
                        .with_context(|| {
                            format!("failed to build FBX for animation {}", seq.name)
                        })?;
                write_atomic(&anim_path, &bytes)
                    .with_context(|| format!("failed to write {}", anim_path.display()))?;
            }
            if custom_rates.is_empty() {
                let _ = std::fs::remove_file(&rates_path);
            } else {
                let path = rates_path;
                if !json {
                    eprintln!(
                        "  note: {} animation(s) run at a frame rate FBX has no standard mode for; \
                         set Unreal's \"Custom Bone Animation Sample Rate\" to the rate in {} when importing them",
                        custom_rates.len(),
                        path.display()
                    );
                }
                super::write_json_atomic(&path, &custom_rates)?;
            }
        }
        if !c.mesh.morph_sequences.is_empty() && !baked_lossless_fbx && !json {
            eprintln!(
                "  note: {} vertex animation(s) are not written to FBX (use --to gltf for them)",
                c.mesh.morph_sequences.len()
            );
        }
        (path, c.mesh.vertices.len(), c.skeleton.bone_count(), takes)
    } else {
        let path = output_dir.join(format!("{asset_name}.gltf"));
        let bin_name = format!("{asset_name}.bin");
        let bin_path = output_dir.join(&bin_name);
        super::claim_gltf(&mut outputs.guard, &path)?;
        outputs.claim_report()?;
        let doc = gltf::export_closure_with_scale(&closure, &bin_name, "textures", options.scale)
            .context("failed to build glTF document")?;
        write_atomic(&path, doc.json.as_bytes())
            .with_context(|| format!("failed to write {}", path.display()))?;
        write_atomic(&bin_path, &doc.bin)
            .with_context(|| format!("failed to write {}", bin_path.display()))?;
        let st = &doc.stats;
        skin_loss = st.skin_loss_message();
        (path, st.vertex_count, st.bone_count, st.animation_count)
    };

    super::write_texture_pngs(&pngs)?;
    if let Some(message) = &skin_loss {
        closure.report.loss(
            unrealizer_core::ir::fidelity::FidelitySeverity::Lossy,
            "mesh",
            message,
        );
        if !json {
            eprintln!("  warning: {message}");
        }
    }

    let resolved = closure.textures.iter().filter(|t| t.is_some()).count();
    let unresolved = closure.textures.len() - resolved;

    super::write_json_atomic(
        &closure_json_path,
        &serde_json::json!({ "manifest": closure.manifest, "report": closure.report }),
    )?;
    if let Some(path) = outputs.report {
        super::write_json_atomic(
            path,
            &serde_json::json!({
                "source": source.display().to_string(),
                "target": target,
                "asset": asset,
                "manifest": closure.manifest,
                "report": closure.report,
            }),
        )?;
    }

    if json {
        let mut out = serde_json::json!({
            "source": source.display().to_string(),
            "target": target,
            "asset": asset,
            "status": "ok",
            "output": gltf_path.display().to_string(),
            "vertices": vertex_count,
            "bones": bone_count,
            "animations": animation_count,
            "materials": closure.materials.len(),
            "images_resolved": resolved,
            "images_unresolved": unresolved,
        });
        if let Some(message) = skin_loss {
            out["warnings"] = serde_json::json!([message]);
        }
        serde_json::to_writer_pretty(std::io::stdout(), &out)?;
        std::io::stdout().write_all(b"\n")?;
    } else {
        println!("\nunrealizer convert --to {target}");
        println!("  output: {}", gltf_path.display());
        println!(
            "  {} vertices, {} bones, {} animation(s), {} material(s), {} image(s) resolved, {} unresolved",
            vertex_count,
            bone_count,
            animation_count,
            closure.materials.len(),
            resolved,
            unresolved,
        );
    }

    Ok(())
}

/// Pure selection helper so StaticMesh choice can be unit-tested without fixtures.
/// Returns `(selected_export_name, other_static_mesh_count)`.
fn choose_static_mesh<'a>(
    generation: unrealizer_core::package::EngineGeneration,
    exports: &[(&'a str, String)],
    asset: Option<&str>,
) -> Option<(&'a str, usize)> {
    use unrealizer_core::package::EngineGeneration;

    if generation == EngineGeneration::Ue1 {
        return None;
    }
    if let Some(name) = asset {
        return exports
            .iter()
            .filter(|(obj, cls)| obj.eq_ignore_ascii_case(name) && cls == "StaticMesh")
            .min_by_key(|(obj, _)| *obj != name)
            .map(|(obj, _)| (*obj, 0));
    }
    if exports.iter().any(|(_, cls)| cls == "SkeletalMesh") {
        return None;
    }
    let mut static_meshes = exports
        .iter()
        .filter(|(_, cls)| cls == "StaticMesh")
        .map(|(obj, _)| *obj);
    let first = static_meshes.next()?;
    Some((first, static_meshes.count()))
}

/// Choose which UE2/UE3 `StaticMesh` export to convert to glTF: the explicitly
/// requested `--asset`, or the first `StaticMesh` when no `SkeletalMesh` exists.
fn pick_gltf_static_mesh<'a>(
    pkg: &'a unrealizer_core::package::Package,
    asset: Option<&str>,
) -> Option<(&'a str, usize)> {
    use unrealizer_core::assets::common::export_class_name;

    let exports: Vec<(&'a str, String)> = pkg
        .exports
        .iter()
        .map(|e| (e.object_name.as_str(), export_class_name(pkg, e)))
        .collect();
    choose_static_mesh(pkg.header.generation, &exports, asset)
}

/// Write static mesh export `index` for `batch`, which puts many meshes in one
/// folder. `pictures` remembers what the texture files there show.
pub(crate) fn write_gltf_static_mesh(
    source: &Path,
    pkg: &unrealizer_core::package::Package,
    data: &[u8],
    index: usize,
    output_dir: &Path,
    search: &mut unrealizer_core::convert::map::PackageSearch,
    pictures: &mut std::collections::HashMap<std::path::PathBuf, u64>,
) -> anyhow::Result<(
    std::path::PathBuf,
    unrealizer_core::convert::map::StaticMeshClosure,
)> {
    write_gltf_static_mesh_with_scale(
        source,
        pkg,
        data,
        index,
        output_dir,
        search,
        ExportScaleMode::Physical,
        &mut super::ue45::output_guard(source)?,
        Some(pictures),
    )
}

/// The texture folder for a mesh in `output_dir`: the shared one, or its own
/// when it would replace another mesh's picture of the same name.
fn texture_folder(
    pictures: &mut std::collections::HashMap<std::path::PathBuf, u64>,
    output_dir: &Path,
    mesh: &str,
    files: &[(String, &unrealizer_core::ir::IrTexture)],
) -> String {
    use std::hash::{Hash, Hasher};

    let shown: Vec<_> = files
        .iter()
        .map(|(file, texture)| {
            let mut hasher = std::hash::DefaultHasher::new();
            if let Some(mip) = texture.base() {
                (mip.width, mip.height, &mip.pixels).hash(&mut hasher);
            }
            (output_dir.join(file.to_lowercase()), hasher.finish())
        })
        .collect();
    if shown
        .iter()
        .any(|(path, hash)| pictures.get(path).is_some_and(|old| old != hash))
    {
        return format!("textures_{mesh}");
    }
    pictures.extend(shown);
    "textures".into()
}

/// Write a UE2/UE3 `StaticMesh` as `<asset>.gltf` + `.bin` with its slot
/// textures in `output_dir/textures/`, resolving companion packages through
/// `search` (shared, so `batch` loads each texture package once).
#[allow(clippy::too_many_arguments)]
fn write_gltf_static_mesh_with_scale(
    source: &Path,
    pkg: &unrealizer_core::package::Package,
    data: &[u8],
    index: usize,
    output_dir: &Path,
    search: &mut unrealizer_core::convert::map::PackageSearch,
    scale: ExportScaleMode,
    guard: &mut OutputGuard,
    pictures: Option<&mut std::collections::HashMap<std::path::PathBuf, u64>>,
) -> anyhow::Result<(
    std::path::PathBuf,
    unrealizer_core::convert::map::StaticMeshClosure,
)> {
    use unrealizer_core::convert::map::{
        collision_meshes, load_static_mesh_at, load_ue3_static_mesh_at,
    };
    use unrealizer_core::package::EngineGeneration;

    let name = &pkg.exports[index].object_name;
    let closure = if pkg.header.generation == EngineGeneration::Ue3 {
        load_ue3_static_mesh_at(pkg, data, index, search)
    } else {
        load_static_mesh_at(pkg, data, index, search)
    }
    .with_context(|| format!("failed to load StaticMesh {name}"))
    .map_err(|e| super::explain_missing_asset(e, source))?;
    let safe_mesh = sanitize_output_stem(name);
    let mut meshes = vec![closure.mesh.clone()];
    meshes.extend(collision_meshes(&closure, &format!("UCX_{name}")));
    let files = gltf::TextureFileAllocator::new().alloc_slot_maps(
        closure.materials.len(),
        &closure.textures,
        &closure.normal_textures,
        &closure.emissive_textures,
    );
    let texture_dir = pictures.map_or_else(
        || "textures".to_string(),
        |pictures| texture_folder(pictures, output_dir, &safe_mesh, &files),
    );
    std::fs::create_dir_all(output_dir.join(&texture_dir))
        .with_context(|| format!("failed to create {}", output_dir.display()))?;
    let gltf_path = output_dir.join(format!("{safe_mesh}.gltf"));
    let bin_name = format!("{safe_mesh}.bin");
    let doc = gltf::export_resolved_level_with_maps(
        name,
        &meshes,
        &[],
        &[],
        &[],
        &closure.materials,
        &closure.textures,
        &closure.normal_textures,
        &closure.emissive_textures,
        &bin_name,
        &texture_dir,
        closure.mesh.meters_per_uu,
        scale,
    )
    .context("failed to build glTF document")?;
    let pngs: Vec<_> = files
        .into_iter()
        .map(|(file_name, texture)| (output_dir.join(&texture_dir).join(file_name), texture))
        .collect();
    super::claim_gltf(guard, &gltf_path)?;
    for (path, _) in &pngs {
        guard.export(path)?;
    }
    write_atomic(&gltf_path, doc.json.as_bytes())
        .with_context(|| format!("failed to write {}", gltf_path.display()))?;
    write_atomic(&output_dir.join(&bin_name), &doc.bin)?;
    super::write_texture_pngs(&pngs)?;
    Ok((gltf_path, closure))
}

/// `--to gltf` for a UE2/UE3 `StaticMesh`: `<asset>.gltf`, `<asset>.bin`,
/// `textures/*.png` and `closure.json` (texture manifest). Simple collision
/// shapes (UE3 `RB_BodySetup` hulls), when the source has them, are
/// `UCX_<asset>_NN` nodes.
#[allow(clippy::too_many_arguments)]
fn run_gltf_static_mesh(
    source: &Path,
    pkg: &unrealizer_core::package::Package,
    data: &[u8],
    name: &str,
    output_dir: &Path,
    search: &[std::path::PathBuf],
    json: bool,
    scale: ExportScaleMode,
    mut outputs: Outputs<'_>,
) -> anyhow::Result<()> {
    use unrealizer_core::convert::map::{default_search_dirs, static_mesh_index, PackageSearch};

    let index = static_mesh_index(pkg, name)
        .with_context(|| format!("failed to load StaticMesh {name}"))
        .map_err(|e| super::explain_missing_asset(e, source))?;
    let manifest = output_dir.join("closure.json");
    outputs.guard.export(&manifest)?;
    outputs.claim_report()?;
    let mut search = PackageSearch::new(default_search_dirs(source, search));
    let (gltf_path, closure) = write_gltf_static_mesh_with_scale(
        source,
        pkg,
        data,
        index,
        output_dir,
        &mut search,
        scale,
        &mut outputs.guard,
        None,
    )?;
    let resolved = closure.texture_status.iter().filter(|(_, ok)| *ok).count();
    let unresolved = closure.texture_status.len() - resolved;
    let textures: Vec<serde_json::Value> = closure
        .texture_status
        .iter()
        .map(|(n, ok)| serde_json::json!({ "texture": n, "resolved": ok }))
        .collect();
    super::write_json_atomic(
        &manifest,
        &serde_json::json!({
            "static_mesh": name,
            "textures": textures,
            "collision_triangles": closure.collision.len(),
            "collision_hulls": closure.hulls.len(),
        }),
    )?;
    outputs.summary(source, "gltf", name, &gltf_path)?;
    if json {
        let out = serde_json::json!({
            "source": source.display().to_string(),
            "target": "gltf",
            "asset": name,
            "status": "ok",
            "output": gltf_path.display().to_string(),
            "vertices": closure.mesh.vertices.len(),
            "collision_triangles": closure.collision.len(),
            "collision_hulls": closure.hulls.len(),
            "images_resolved": resolved,
            "images_unresolved": unresolved,
        });
        serde_json::to_writer_pretty(std::io::stdout(), &out)?;
        std::io::stdout().write_all(b"\n")?;
    } else {
        println!("\nunrealizer convert --to gltf");
        println!("  output: {}", gltf_path.display());
        println!(
            "  {} vertices, {} triangles, {} collision triangles, {} collision hull(s), static mesh, {} image(s) resolved, {} unresolved",
            closure.mesh.vertices.len(),
            closure.mesh.indices.len() / 3,
            closure.collision.len(),
            closure.hulls.len(),
            resolved,
            unresolved,
        );
    }
    Ok(())
}

/// `--to ut2004` for a UE2/UE3 `StaticMesh`: write the sources `ucc make`
/// imports into `output` (the UT2004 folder): `<Pkg>/Models/<Mesh>.ase`,
/// `<Pkg>/Textures/*.tga`, `<Pkg>/Classes/<Pkg>.uc`. The package is
/// `<Mesh>Pkg`, so its class does not share the mesh's name. Existing files
/// are left alone.
fn run_ut2004_static_mesh(
    source: &Path,
    asset: Option<&str>,
    output: &Path,
    search: &[std::path::PathBuf],
    json: bool,
    mut outputs: Outputs<'_>,
) -> anyhow::Result<()> {
    use unrealizer_core::convert::map::{
        default_search_dirs, load_static_mesh, load_ue3_static_mesh, PackageSearch,
    };
    use unrealizer_core::games::{sanitize_name, ut2004};
    use unrealizer_core::package::{EngineGeneration, Package};

    let Some(name) = asset else {
        bail!("--to ut2004 needs --asset <StaticMesh name>");
    };
    let (pkg, data) =
        Package::open(source).with_context(|| format!("failed to parse {}", source.display()))?;
    let mut search = PackageSearch::new(default_search_dirs(source, search));
    let closure = match pkg.header.generation {
        EngineGeneration::Ue3 => load_ue3_static_mesh(&pkg, &data, name, &mut search),
        EngineGeneration::Ue2 => load_static_mesh(&pkg, &data, name, &mut search),
        other => bail!(
            "--to ut2004 reads UE2/UE3 StaticMesh exports; {} is {other}",
            source.display()
        ),
    }
    .with_context(|| format!("failed to load StaticMesh {name}"))
    .map_err(|e| super::explain_missing_asset(e, source))?;
    let package = format!("{}Pkg", sanitize_name(name));
    let files = ut2004::static_mesh_files(&closure, &package);
    let mut written = Vec::new();
    let mut skipped = Vec::new();
    let mut paths: Vec<_> = files.keys().collect();
    paths.sort();
    for rel in &paths {
        outputs.guard.export(&output.join(rel))?;
    }
    outputs.claim_report()?;
    for rel in paths {
        let dest = output.join(rel);
        if dest.exists() {
            skipped.push(dest.display().to_string());
            continue;
        }
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        write_atomic(&dest, &files[rel])
            .with_context(|| format!("failed to write {}", dest.display()))?;
        written.push(dest.display().to_string());
    }
    let steps = ut2004::static_mesh_build_steps(&package, &sanitize_name(&closure.mesh.name));
    outputs.summary(source, "ut2004", name, output)?;
    if json {
        let out = serde_json::json!({
            "source": source.display().to_string(),
            "target": "ut2004",
            "asset": name,
            "package": package,
            "written": written,
            "skipped_existing": skipped,
            "build_steps": steps,
        });
        serde_json::to_writer_pretty(std::io::stdout(), &out)?;
        std::io::stdout().write_all(b"\n")?;
    } else {
        println!("\nunrealizer convert --to ut2004");
        for w in &written {
            println!("  wrote {w}");
        }
        for s in &skipped {
            println!("  kept existing {s}");
        }
        println!("\nnext steps:");
        for (i, s) in steps.iter().enumerate() {
            println!("  {}. {s}", i + 1);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn printer(
    source: &Path,
    target: &str,
    asset: Option<&str>,
    status: &str,
    output: &Option<String>,
    report: &Option<String>,
    warnings: &[String],
    errors: &[String],
    target_desc: &str,
) {
    println!("\nunrealizer convert");
    println!("  source: {}", source.display());
    println!("  target: {target}");
    if let Some(a) = asset {
        println!("  asset: {a}");
    }
    println!("  status: {status}");
    if let Some(o) = output {
        println!("  output: {o}");
    }
    if let Some(r) = report {
        println!("  report: {r}");
    }
    if !warnings.is_empty() {
        println!("\nwarnings:");
        for w in warnings {
            println!("  - {w}");
        }
    }
    if !errors.is_empty() {
        println!("\nerrors:");
        for e in errors {
            println!("  - {e}");
        }
    }
    println!("\nneeds editor steps:");
    println!("  - {target_desc}");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_dir(label: &str) -> std::path::PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        loop {
            let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "unrealizer-convert-{label}-{}-{n}",
                std::process::id()
            ));
            match std::fs::create_dir(&dir) {
                Ok(()) => return dir,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("cannot reserve test folder: {e}"),
            }
        }
    }

    #[test]
    fn clashing_textures_get_their_own_folder() {
        use unrealizer_core::ir::{IrTexture, IrTextureMip};
        let skin = |red| {
            let mut t = IrTexture::new("Skin");
            t.push_mip(IrTextureMip::new(1, 1, vec![red, 0, 0, 255]).unwrap())
                .unwrap();
            t
        };
        let (red, dark) = (skin(255), skin(9));
        let mut pictures = std::collections::HashMap::new();
        let mut folder = |mesh: &str, file: &str, texture: &IrTexture| {
            let files = [(file.to_string(), texture)];
            texture_folder(&mut pictures, Path::new("out"), mesh, &files)
        };
        assert_eq!(folder("Rock", "Skin.png", &red), "textures");
        assert_eq!(folder("Wall", "skin.png", &red), "textures");
        assert_eq!(folder("Tree", "Skin.png", &dark), "textures_Tree");
        assert_eq!(folder("Bush", "Skin.png", &red), "textures");
    }

    fn texture_package() -> Vec<u8> {
        use unrealizer_core::ir::{IrTexture, IrTextureMip};
        let mut tex = IrTexture::new("Tex");
        tex.push_mip(IrTextureMip::new(2, 2, vec![0x5a; 16]).unwrap())
            .unwrap();
        tex.push_mip(IrTextureMip::new(1, 1, vec![0xab; 4]).unwrap())
            .unwrap();
        convert_texture(Path::new("Tex.utx"), &tex, "ue45")
            .unwrap()
            .body_bytes
    }

    fn convert_tex(
        source: &Path,
        name: Option<&str>,
        dest: &Path,
        report: Option<&Path>,
    ) -> anyhow::Result<()> {
        run(
            source,
            name,
            "ue45",
            dest,
            report,
            &[],
            &[],
            &[],
            &ConvertOptions::default(),
            false,
        )
    }

    #[test]
    fn ue45_preserves_input_package() {
        let dir = test_dir("source");
        let source = dir.join("Tex.uasset");
        let bytes = texture_package();
        std::fs::write(&source, &bytes).unwrap();
        let err = convert_tex(&source, Some("Tex"), &source, None).unwrap_err();
        assert!(err.to_string().contains("source file"), "{err:#}");
        assert_eq!(std::fs::read(&source).unwrap(), bytes);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn report_conflicts_rejected_before_writes() {
        let dir = test_dir("report");
        let source = dir.join("Tex.uasset");
        let bytes = texture_package();
        std::fs::write(&source, &bytes).unwrap();
        let dest = dir.join("out.uasset");
        for report in [&source, &dest] {
            assert!(convert_tex(&source, None, &dest, Some(report)).is_err());
            assert_eq!(std::fs::read(&source).unwrap(), bytes);
            assert!(!dest.exists());
        }
        for name in ["RiggedGuy.gltf", "RiggedGuy.bin", "closure.json"] {
            let report = dir.join(name);
            let outputs = Outputs::new(&source, Some(&report)).unwrap();
            let err = write_gltf_closure_dir(
                &source,
                None,
                rigged_closure(),
                &dir,
                outputs,
                &ConvertOptions::default(),
                false,
                false,
            )
            .unwrap_err();
            assert!(err.to_string().contains("two outputs"), "{err:#}");
            assert!(!dir.join("RiggedGuy.gltf").exists());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn ue45_report_records_completed_write() {
        let dir = test_dir("written");
        let source = dir.join("Tex.uasset");
        let dest = dir.join("output.uasset");
        let report = dir.join("report.json");
        std::fs::write(&source, texture_package()).unwrap();
        convert_tex(&source, None, &dest, Some(&report)).unwrap();
        let data: serde_json::Value =
            serde_json::from_slice(&std::fs::read(report).unwrap()).unwrap();
        assert_eq!(
            data["needs_editor_steps"][1],
            format!("written: {}", dest.display())
        );
        assert!(dest.is_file());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn ue45_keeps_external_top_mip() {
        use unrealizer_core::package::Package;
        let dir = test_dir("ubulk");
        let source = dir.join("Tex.uasset");
        let mut body = texture_package();
        // Move the top mip to offset zero in .ubulk, leaving the small mip inline.
        let start = body.windows(16).position(|w| w == [0x5a; 16]).unwrap();
        body[start - 20..start - 16].copy_from_slice(&0x10100u32.to_le_bytes());
        body[start - 8..start].fill(0);
        body.copy_within(start + 16.., start);
        std::fs::write(&source, body).unwrap();
        std::fs::write(source.with_extension("ubulk"), [0x5a; 16]).unwrap();
        let dest = dir.join("out.uasset");
        for name in [None, Some("Tex")] {
            convert_tex(&source, name, &dest, None).unwrap();
            let data = std::fs::read(&dest).unwrap();
            let pkg = Package::parse(&data).unwrap();
            let decoded = unrealizer_core::assets::read_texture(&data, &pkg, 0).unwrap();
            assert_eq!(decoded.mips.len(), 2);
            assert_eq!((decoded.width, decoded.height), (2, 2));
            assert_eq!(decoded.mips[0].pixels, [0x5a; 16]);
            assert_eq!(decoded.mips[1].pixels, [0xab; 4]);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn ue45_refuses_to_drop_texture_layers() {
        use unrealizer_core::ir::{IrTexture, IrTextureMip, TextureKind};
        let mut tex = IrTexture::new("Faces");
        tex.kind = TextureKind::Array2D;
        for i in 0..2 {
            tex.push_layer(vec![IrTextureMip::new(1, 1, vec![i; 4]).unwrap()])
                .unwrap();
        }
        assert!(check_texture_layers(&tex)
            .unwrap_err()
            .to_string()
            .contains("export-texture"));
    }

    #[test]
    fn explicit_skin_directory_extends_ue3_search() {
        use unrealizer_core::convert::map::PackageSearch;
        let dir = test_dir("skins");
        let skin = dir.join("Skins.upk");
        std::fs::write(
            &skin,
            unrealizer_core::package::fixtures::minimal_ue3_package(868, "Material", "Skin"),
        )
        .unwrap();
        let first = dir.join("default");
        let mut dirs = vec![first.clone()];
        assert!(PackageSearch::new(dirs.clone()).get("Skins").is_none());
        append_skin_dirs(&mut dirs, &[skin, "Other.upk".into()]);
        assert_eq!(dirs, [first, dir.clone(), ".".into()]);
        assert!(PackageSearch::new(dirs).get("Skins").is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn fbx_reexport_clears_obsolete_rates() {
        let dir = test_dir("rates");
        let source = dir.join("RiggedGuy.psk");
        let rates = dir.join("RiggedGuy_Anims/unreal_import_rates.json");
        for rate in [35.0, 30.0] {
            let mut closure = rigged_closure();
            let seq = &mut closure.character.animations[0];
            seq.rate = rate;
            seq.num_frames = 2;
            let track = &mut seq.tracks[0];
            track.times.push(1.0 / rate);
            track.translations.push([1.0, 0.0, 0.0]);
            track.rotations.push([0.0, 0.0, 0.0, 1.0]);
            write_gltf_closure_dir(
                &source,
                None,
                closure,
                &dir,
                Outputs::new(&source, None).unwrap(),
                &ConvertOptions::default(),
                false,
                true,
            )
            .unwrap();
            assert_eq!(rates.exists(), rate == 35.0);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn standalone_fbx_writes_requested_report() {
        let dir = test_dir("fbx-report");
        let source = dir.join("RiggedGuy.psk");
        let report = dir.join("report.json");
        let outputs = Outputs::new(&source, Some(&report)).unwrap();
        write_mesh_fbx_dir(
            &source,
            &rigged_closure().character.mesh,
            &dir,
            ExportScaleMode::Physical,
            false,
            outputs,
        )
        .unwrap();
        let actual: serde_json::Value =
            serde_json::from_slice(&std::fs::read(report).unwrap()).unwrap();
        assert_eq!(
            actual,
            serde_json::json!({"source":source,"asset":"RiggedGuy","target":"fbx","output":dir.join("RiggedGuy.fbx"),"status":"ok"})
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn umap_respects_explicit_asset() {
        let dir = test_dir("asset");
        let source = dir.join("City.umap");
        std::fs::write(
            &source,
            unrealizer_core::package::fixtures::minimal_ue4_5_package(
                -7,
                522,
                0,
                "Level",
                "PersistentLevel",
            ),
        )
        .unwrap();
        let out = dir.join("out");
        let report = dir.join("report.json");
        let convert = |name| {
            run(
                &source,
                Some(name),
                "gltf",
                &out,
                Some(&report),
                &[],
                &[],
                &[],
                &ConvertOptions::default(),
                name == "City",
            )
        };
        let err = convert("DoesNotExist").unwrap_err();
        assert!(err.to_string().contains("DoesNotExist"), "{err:#}");
        assert!(!out.exists());
        for name in ["PersistentLevel", "City"] {
            convert(name).unwrap();
            assert!(out.join("map.json").is_file());
            let summary: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&report).unwrap()).unwrap();
            assert_eq!(summary["asset"], "City");
            assert_eq!(summary["status"], "ok");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn supported_targets_lists_the_v1_targets() {
        let names: Vec<_> = supported_targets().iter().map(|(t, _)| *t).collect();
        assert!(names.contains(&"gltf"));
        assert!(names.contains(&"fbx"));
        assert!(names.contains(&"ue45"));
        assert!(names.contains(&"png"));
    }

    #[test]
    fn auto_skins_finds_the_install_skin_package() {
        let root = test_dir("autoskins");
        std::fs::create_dir_all(root.join("Animations")).unwrap();
        std::fs::create_dir_all(root.join("Textures")).unwrap();
        std::fs::write(root.join("Textures/PlayerSkins.utx"), b"").unwrap();
        let found = auto_skins(&root.join("Animations/HumanMaleA.ukx"));
        assert_eq!(found, vec![root.join("Textures/PlayerSkins.utx")]);
        assert!(auto_skins(&root.join("Animations/Weapons.ukx")).is_empty());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn describe_target_rejects_unknown() {
        let err = describe_target("ue5").unwrap_err();
        assert!(err.contains("unknown target `ue5`"));
        assert!(err.contains("png"));
    }

    #[test]
    fn pick_static_mesh_defaults_when_package_has_no_skeletal_mesh() {
        use unrealizer_core::package::EngineGeneration;

        let usx_like = vec![
            ("CancerTrims", "StaticMesh".to_string()),
            ("OtherProp", "StaticMesh".to_string()),
        ];
        assert_eq!(
            choose_static_mesh(EngineGeneration::Ue2, &usx_like, None),
            Some(("CancerTrims", 1))
        );
        // Case-insensitive `--asset` returns the export's canonical casing.
        assert_eq!(
            choose_static_mesh(EngineGeneration::Ue2, &usx_like, Some("cancertrims")),
            Some(("CancerTrims", 0))
        );
        let two = ["Rock", "ROCK"].map(|name| (name, "StaticMesh".to_string()));
        assert_eq!(
            choose_static_mesh(EngineGeneration::Ue2, &two, Some("ROCK")),
            Some(("ROCK", 0))
        );
        // Packages holding SkeletalMesh keep character/weapon routing unless `--asset` names a StaticMesh.
        let ukx_like = vec![
            ("MercFemaleA", "SkeletalMesh".to_string()),
            ("PropA", "StaticMesh".to_string()),
        ];
        assert_eq!(
            choose_static_mesh(EngineGeneration::Ue2, &ukx_like, None),
            None
        );
        assert_eq!(
            choose_static_mesh(EngineGeneration::Ue2, &ukx_like, Some("propa")),
            Some(("PropA", 0))
        );
        // UE1 never routes through UE2/UE3 StaticMesh.
        assert_eq!(
            choose_static_mesh(EngineGeneration::Ue1, &usx_like, None),
            None
        );
    }

    #[test]
    fn bake_closure_vertex_to_skeletal_converts_morphs_and_records_report() {
        use unrealizer_core::convert::vertex_to_skeletal::SkeletalBakePreset;
        use unrealizer_core::ir::closure::{CharacterClosure, CharacterSource};
        use unrealizer_core::ir::{
            IrCharacter, IrMeshMaterial, IrMeshSection, IrMorphSequence, IrMorphTarget,
            IrSkeletalMesh, IrVertex,
        };

        // Build a minimal 2-triangle animated box mesh in UE1 Z-up coordinates.
        let pts = [
            [-5.0f32, -5.0, 0.0],
            [5.0, -5.0, 0.0],
            [5.0, 5.0, 0.0],
            [-5.0, 5.0, 0.0],
            [-5.0, -5.0, 50.0],
            [5.0, -5.0, 50.0],
            [5.0, 5.0, 50.0],
            [-5.0, 5.0, 50.0],
        ];
        let mut mesh = IrSkeletalMesh::new("BoxGuy".to_string());
        for &p in &pts {
            mesh.vertices.push(IrVertex {
                position: p,
                normal: [0.0, 0.0, 1.0],
                uv: [0.5, 0.5],
                influences: Vec::new(),
            });
        }
        mesh.indices = vec![
            0, 1, 2, 0, 2, 3, // bottom
            4, 5, 6, 4, 6, 7, // top
            0, 1, 5, 0, 5, 4, // front
            2, 3, 7, 2, 7, 6, // back
        ];
        mesh.sections.push(IrMeshSection {
            material_index: 0,
            first_index: 0,
            index_count: 24,
        });
        mesh.materials.push(IrMeshMaterial {
            skin_index: 0,
            texture_ref: 0,
            poly_flags: 0,
        });
        mesh.morph_targets.push(IrMorphTarget {
            name: "frame_1".into(),
            position_deltas: vec![[1.0, 0.0, 0.0]; pts.len()],
        });
        mesh.morph_sequences.push(IrMorphSequence {
            name: "Idle".into(),
            start_frame: 0,
            num_frames: 2,
            rate: 15.0,
        });

        let mut ch = IrCharacter::new("BoxGuy");
        ch.mesh = mesh;
        let mut closure = CharacterClosure::new(
            CharacterSource::Ue1VertexMesh {
                data_path: "BoxGuy_d.3d".into(),
                anim_path: "BoxGuy_a.3d".into(),
                object_name: Some("BoxGuy".into()),
            },
            ch,
        );

        let options = ConvertOptions {
            scale: ExportScaleMode::Physical,
            preset: Some(SkeletalBakePreset::GameReady),
            ref_rig: None,
            inpaint_weights: false,
            max_bones: Some(0),
        };
        bake_closure_vertex_to_skeletal(
            &mut closure,
            SkeletalBakePreset::GameReady,
            &options,
            false,
        )
        .expect("bake should succeed");

        assert!(closure.character.skeleton.bone_count() > 0);
        assert!(!closure.character.animations.is_empty());
        assert!(closure.character.mesh.morph_targets.is_empty());
        assert!(closure
            .report
            .decisions
            .iter()
            .any(|d| d.message.contains("baked vertex->skeletal (game-ready)")));
        assert!(closure
            .report
            .decisions
            .iter()
            .any(|d| d.message.starts_with("--max-bones 0 not met: the rig has ")));
    }

    #[test]
    fn reference_rig_is_the_biggest_mesh_in_the_package() {
        use unrealizer_core::package::{fixtures::minimal_compact_package, Package};
        let data = minimal_compact_package(69, false, "SkeletalMesh", "Hero_Head");
        let mut pkg = Package::parse(&data).unwrap();
        for (name, more) in [("Hero_Body", 900), ("Hero_Arm", 90), ("Hero_Body2", 900)] {
            let mut e = pkg.exports[0].clone();
            e.object_name = name.into();
            e.serial_size += more;
            pkg.exports.push(e);
        }
        assert_eq!(biggest_skeletal_mesh(&pkg), Some("Hero_Body"));
        pkg.exports.clear();
        assert_eq!(biggest_skeletal_mesh(&pkg), None);
    }

    fn rigged_closure() -> unrealizer_core::ir::CharacterClosure {
        use unrealizer_core::ir::closure::{CharacterClosure, CharacterSource};
        use unrealizer_core::ir::{
            IrAnimSequence, IrBone, IrBoneTrack, IrCharacter, IrInfluence, IrMeshMaterial,
            IrMeshSection, IrMorphTarget, IrSkeletalMesh, IrVertex,
        };

        let mut mesh = IrSkeletalMesh::new("RiggedGuy".to_string());
        mesh.skeleton.add_bone(IrBone::new("Root", -1));
        mesh.skeleton.add_bone(IrBone::new("Spine", 0));
        for p in [[-5.0f32, 0.0, 0.0], [5.0, 0.0, 0.0], [0.0, 5.0, 10.0]] {
            let mut v = IrVertex::new(p, [0.5, 0.5]);
            v.influences.push(IrInfluence {
                bone: 1,
                weight: 1.0,
            });
            mesh.vertices.push(v);
        }
        mesh.indices = vec![0, 1, 2];
        mesh.sections.push(IrMeshSection {
            material_index: 0,
            first_index: 0,
            index_count: 3,
        });
        mesh.materials.push(IrMeshMaterial::default());
        mesh.morph_targets.push(IrMorphTarget {
            name: "Blink".into(),
            position_deltas: vec![[0.0, 0.0, 1.0]; 3],
        });

        let mut ch = IrCharacter::new("RiggedGuy");
        ch.skeleton = mesh.skeleton.clone();
        ch.mesh = mesh;
        ch.animations.push(IrAnimSequence {
            name: "Idle".into(),
            rate: 30.0,
            num_frames: 1,
            tracks: vec![IrBoneTrack {
                bone: 0,
                times: vec![0.0],
                rotations: vec![[0.0, 0.0, 0.0, 1.0]],
                translations: vec![[0.0, 0.0, 0.0]],
                scales: Vec::new(),
            }],
            curves: Vec::new(),
            notifies: Vec::new(),
        });

        CharacterClosure::new(
            CharacterSource::ActorXPsk {
                path: "RiggedGuy.psk".into(),
            },
            ch,
        )
    }

    #[test]
    fn gltf_closure_reports_discarded_joint_weight() {
        use unrealizer_core::ir::{IrBone, IrInfluence};
        let mut closure = rigged_closure();
        let ch = &mut closure.character;
        for i in 2..6 {
            ch.skeleton.add_bone(IrBone::new(format!("Extra{i}"), 0));
        }
        ch.mesh.skeleton = ch.skeleton.clone();
        ch.mesh.vertices[0].influences = [0.30, 0.25, 0.20, 0.15, 0.06, 0.04]
            .into_iter()
            .enumerate()
            .map(|(i, weight)| IrInfluence {
                bone: i as u32,
                weight,
            })
            .collect();
        let out = test_dir("loss");
        let source = Path::new("RiggedGuy.psk");
        let report = out.join("report.json");
        write_gltf_closure_dir(
            source,
            None,
            closure,
            &out,
            Outputs::new(source, Some(&report)).unwrap(),
            &ConvertOptions {
                scale: ExportScaleMode::Physical,
                preset: None,
                ref_rig: None,
                inpaint_weights: false,
                max_bones: None,
            },
            true,
            false,
        )
        .unwrap();
        for path in [report, out.join("closure.json")] {
            let value: serde_json::Value =
                serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            let report = &value["report"];
            assert_eq!(report["decisions"][0]["severity"], "lossy");
            let msg = report["dropped"][0].as_str().unwrap();
            assert!(
                msg.contains("1 of 3 vertices") && msg.contains("10.0000%"),
                "{msg}"
            );
        }
        std::fs::remove_dir_all(out).unwrap();
    }

    #[test]
    fn write_gltf_closure_dir_skips_bake_skeletal_on_already_rigged_mesh() {
        use unrealizer_core::convert::vertex_to_skeletal::SkeletalBakePreset;
        let closure = rigged_closure();
        let out_dir = test_dir("skip-rigged");
        let options = ConvertOptions {
            scale: ExportScaleMode::Physical,
            preset: Some(SkeletalBakePreset::GameReady),
            ref_rig: None,
            inpaint_weights: false,
            max_bones: None,
        };
        write_gltf_closure_dir(
            Path::new("RiggedGuy.psk"),
            Some("RiggedGuy"),
            closure,
            &out_dir,
            Outputs::new(Path::new("RiggedGuy.psk"), None).unwrap(),
            &options,
            true,
            false,
        )
        .expect("rigged mesh export should skip bake without error");

        let closure_json = std::fs::read_to_string(out_dir.join("closure.json")).unwrap();
        assert!(!closure_json.contains("baked vertex->skeletal"));
        let _ = std::fs::remove_dir_all(&out_dir);
    }

    #[test]
    fn load_reference_rig_rejects_single_bone_psk() {
        use unrealizer_core::export::psk::export_psk;
        use unrealizer_core::ir::{
            IrBone, IrInfluence, IrMeshMaterial, IrMeshSection, IrSkeletalMesh, IrVertex,
        };

        let mut mesh = IrSkeletalMesh::new("OneBone");
        mesh.skeleton.add_bone(IrBone::new("Root", -1));
        for p in [[0.0f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]] {
            let mut v = IrVertex::new(p, [0.5, 0.5]);
            v.influences.push(IrInfluence {
                bone: 0,
                weight: 1.0,
            });
            mesh.vertices.push(v);
        }
        mesh.indices = vec![0, 1, 2];
        mesh.sections.push(IrMeshSection {
            material_index: 0,
            first_index: 0,
            index_count: 3,
        });
        mesh.materials.push(IrMeshMaterial::default());

        let bytes = export_psk(&mesh, &["Mat0".into()]).expect("write test psk");
        let dir = test_dir("one-bone");
        let psk_path = dir.join("reference.psk");
        std::fs::write(&psk_path, bytes).unwrap();
        let err = load_reference_rig(&psk_path).unwrap_err();
        std::fs::remove_dir_all(dir).unwrap();
        assert!(err.to_string().contains("at least 2 bones"), "{err:#}");
    }
}
