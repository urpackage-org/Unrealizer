// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! `port-ut2004`: one-command mathematically calibrated character porting into
//! UT2004 across UE1–UE5 (UT99, UC1, UC2, Unreal II, UT3, UE4, UE5), with
//! optional built-in `ucc make` compile + `FMeshMaterial.TextureIndex` binary
//! patching + post-compile binary verification.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::Context;
use serde::Serialize;

use unrealizer_core::archive::umod::read_umod;
use unrealizer_core::convert::character::load_ue45_closure_from_loaded;
use unrealizer_core::files::{write_atomic, OutputGuard};
use unrealizer_core::games::ut2004::compile_package;
use unrealizer_core::games::{default_steam_roots, detect_installs, Game, GameInstall};
use unrealizer_core::ir::closure::{CharacterClosure, CharacterSource};
use unrealizer_core::ir::IrCharacter;
use unrealizer_core::package::ue_version::{default_version, set_thread_override, ue, UeVersion};
use unrealizer_core::package::{EngineGeneration, Package};
use unrealizer_core::ut2004_port::port::{
    check_staged_classes, merge_staged_pack, remove_old_voice, staged_order,
};
use unrealizer_core::ut2004_port::team::team_search_paths;
use unrealizer_core::ut2004_port::{
    compare_compiled_to_ir, load_port_source, load_precision_closure,
    load_precision_stock_baseline, load_uc1_source, load_uc2_source, load_unreal2_source,
    load_ut3_source_with_head, load_ut99_source_with, port_bundle_to_ut2004,
    port_character_precision, stage_precision_port_to_ut2004, verify_package_against_install,
    CheckItem, CheckStatus, PortCalibrationSummary, PortOptions, PortVerifyReport,
    PrecisionPortConfig, PrecisionPortMode, PrecisionSourceEngine, PrecisionStageSummary,
};

#[derive(Serialize)]
struct CompileSummary {
    command: String,
    output: PathBuf,
    success: bool,
    patched_meshes: usize,
    post_compile_verification: Option<PortVerifyReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    post_compile_verification_error: Option<String>,
}

#[derive(Serialize)]
struct PortCliJson<'a, S: Serialize> {
    #[serde(flatten)]
    summary: &'a S,
    #[serde(skip_serializing_if = "Option::is_none")]
    compile: Option<&'a CompileSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    export_glb: Option<&'a Path>,
}

#[allow(clippy::too_many_arguments)]
pub fn run(
    source: &Path,
    from: Option<&str>,
    package_in_umod: Option<&str>,
    asset: Option<&str>,
    head: Option<&str>,
    no_auto_head: bool,
    name: Option<&str>,
    skins: &[PathBuf],
    team_skins: Option<&Path>,
    anim_pkgs: &[PathBuf],
    ut2004: Option<&Path>,
    output: &Path,
    golem_bake: bool,
    golem_donor_agent: Option<PathBuf>,
    golem_rules_uc: bool,
    precision: bool,
    retarget_mode: Option<&str>,
    export_glb: Option<&Path>,
    compile: bool,
    strict: bool,
    keep_source_grip: bool,
    keep_source_clips: bool,
    ps2_clips: bool,
    stock_footing: bool,
    voice: Option<&Path>,
    json: bool,
) -> anyhow::Result<()> {
    let ut2004_install = resolve_ut2004_install_optional(ut2004)?;
    let ut2004_root = ut2004_install.as_ref().map(|i| i.root.clone());

    let mut extra_paths: Vec<PathBuf> = Vec::with_capacity(skins.len() + anim_pkgs.len());
    extra_paths.extend_from_slice(skins);
    extra_paths.extend_from_slice(anim_pkgs);

    if let Some(glb) = export_glb {
        let mut guard = OutputGuard::new(&extra_paths);
        guard.protect(source);
        for path in team_skins.into_iter().chain(voice) {
            guard.protect(path);
        }
        guard.export(glb)?;
    }

    let from_lower_owned = from.map(|s| s.trim().to_ascii_lowercase());
    let from_lower = from_lower_owned.as_deref();
    let use_precision = should_use_precision(
        source,
        from_lower,
        precision,
        retarget_mode,
        export_glb,
        super::ue45::using_game(),
    );

    if golem_bake
        && (use_precision
            || !matches!(from_lower, None | Some("auto" | "unreal2" | "u2"))
            || source_ext_lower(source) != "gem")
    {
        anyhow::bail!("--golem-bake requires an Unreal II .gem source");
    }

    if use_precision {
        return run_precision(
            source,
            from_lower,
            package_in_umod,
            asset,
            head,
            no_auto_head,
            name,
            skins,
            team_skins,
            &extra_paths,
            ut2004_install.as_ref(),
            ut2004_root.as_deref(),
            output,
            retarget_mode,
            export_glb,
            compile,
            strict,
            keep_source_clips,
            voice,
            json,
        );
    }

    let mut opts = PortOptions::new(name.unwrap_or_default());
    opts.ut2004_root = ut2004_root.clone();
    opts.golem_donor_agent = golem_donor_agent;
    opts.golem_rules_uc = golem_rules_uc;
    opts.align_weapon_hold = !keep_source_grip;
    opts.keep_source_clips = keep_source_clips;
    if stock_footing {
        opts.stock_footing = Some(true);
    }
    opts.team_search_paths = team_search_paths(source, skins);
    opts.team_search_paths
        .splice(0..0, team_skins.map(Path::to_path_buf));
    opts.voice = voice
        .map(unrealizer_core::ut2004_port::voice::VoiceSpec::load)
        .transpose()?;

    let mut result = if golem_bake {
        unrealizer_core::ut2004_port::golem_bake::port(source, asset, &extra_paths, opts)?
    } else {
        let bundle = match from_lower {
            Some("ut99") | Some("ue1") => load_ut99_source_with(
                source,
                asset,
                &extra_paths,
                ut2004_root.as_deref(),
                ps2_clips,
            )?,
            Some("uc1") => load_uc1_source(source, package_in_umod, asset, &extra_paths)?,
            Some("uc2") => load_uc2_source(source, asset, head, no_auto_head, &extra_paths)?,
            Some("unreal2") | Some("u2") => load_unreal2_source(source, asset, &extra_paths)?,
            Some("ut3") => load_ut3_source_with_head(source, asset, head, &extra_paths)?,
            None | Some("auto") if auto_ps2_source(source, ps2_clips) => {
                load_ut99_source_with(source, asset, &extra_paths, ut2004_root.as_deref(), true)?
            }
            None | Some("auto") => load_port_source(
                source,
                package_in_umod,
                asset,
                head,
                no_auto_head,
                &extra_paths,
                ut2004_root.as_deref(),
            )?,
            Some(other) => {
                anyhow::bail!(
                    "unsupported --from `{other}` (supported: auto, ut99/ue1, uc1, uc2, unreal2/u2, ut3, ue4, ue5)"
                )
            }
        };

        if name.is_none() {
            opts.name = bundle.closure.character.name.clone();
        }
        port_bundle_to_ut2004(bundle, &opts)?
    };

    // When `--compile --strict` is set, validate pre-compile gates BEFORE touching
    // the live UT2004 install directory or invoking `ucc make`.
    let stage_root = resolve_stage_root(
        compile,
        ut2004_install.as_ref(),
        output,
        &result.summary.package_name,
    )?;
    let pre_compile_ok = !strict
        || result
            .summary
            .verification
            .as_ref()
            .is_some_and(|v| !v.has_failures());
    if compile && strict && !pre_compile_ok {
        if json {
            emit_legacy_output(true, &result.summary, result.files.len(), stage_root, None)?;
        } else {
            report_preflight_failure(std::io::stderr(), result.summary.verification.as_ref())?;
        }
        enforce_strict(strict, None, result.summary.verification.as_ref(), true)?;
    }

    if compile {
        check_compiler(
            ut2004_install.as_ref().unwrap(),
            &result.summary.package_name,
        )?;
    }

    // --compile redirects package sources to the install. Keep per-character
    // bake reports in the requested output directory in both modes.
    if golem_bake {
        check_staged_classes(stage_root, &result.files)?;
        if golem_rules_uc {
            check_rules_collision(stage_root, &result.files)?;
        }
        write_bake_report(
            output,
            ut2004_root.as_deref(),
            &result.summary.package_name,
            &mut result.files,
        )?;
    }
    // Write staged UT2004 package sources (.psk, .psa, .tga, .uc, .upl, port_report.json).
    write_staged_files(stage_root, &result.files)?;

    let compile_summary = if compile {
        let install = ut2004_install
            .as_ref()
            .expect("checked above when compile is true");
        if golem_bake && golem_rules_uc {
            // UCC skips existing .u files. Rebuild the shared rules package
            // even on the second and subsequent characters in this tree.
            use unrealizer_core::script::compile;
            let plan = compile::plan(install, "U2AnimRuntime").map_err(anyhow::Error::msg)?;
            anyhow::ensure!(plan.can_run(), "{}", plan.problems.join("; "));
            let runtime = compile::run_registered(&plan)?;
            anyhow::ensure!(
                runtime.success,
                "U2AnimRuntime compile failed:\n{}",
                runtime.log
            );
        }
        Some(run_compile_and_verify(
            install,
            &result.summary.package_name,
            &result.character,
        )?)
    } else {
        None
    };

    emit_legacy_output(
        json,
        &result.summary,
        result.files.len(),
        stage_root,
        compile_summary.as_ref(),
    )?;

    enforce_strict(
        strict,
        compile_summary.as_ref(),
        result.summary.verification.as_ref(),
        true,
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_precision(
    source: &Path,
    from_lower: Option<&str>,
    package_in_umod: Option<&str>,
    asset: Option<&str>,
    head: Option<&str>,
    no_auto_head: bool,
    name: Option<&str>,
    skins: &[PathBuf],
    team_skins: Option<&Path>,
    extra_paths: &[PathBuf],
    ut2004_install: Option<&GameInstall>,
    ut2004_root: Option<&Path>,
    output: &Path,
    retarget_mode: Option<&str>,
    export_glb: Option<&Path>,
    compile: bool,
    strict: bool,
    keep_source_clips: bool,
    voice: Option<&Path>,
    json: bool,
) -> anyhow::Result<()> {
    let mode = match retarget_mode {
        Some(raw) => PrecisionPortMode::parse(raw).ok_or_else(|| {
            anyhow::anyhow!(
                "unsupported --retarget-mode `{raw}` (supported: auto, rebind/b1/rebind-to-target, preserve/b2/preserve-source-rig)"
            )
        })?,
        None => PrecisionPortMode::Auto,
    };

    let (mut engine, probe_ue4) = match from_lower {
        Some(f) if f != "auto" => {
            let eng = PrecisionSourceEngine::parse(f).ok_or_else(|| {
                anyhow::anyhow!(
                    "unsupported --from `{f}` (supported: auto, ut99/ue1, uc1, uc2, unreal2/u2, ut3, ue4, ue5)"
                )
            })?;
            (eng, false)
        }
        _ => detect_precision_engine(source)?,
    };

    let Some(root) = ut2004_root else {
        anyhow::bail!(
            "precision character porting requires a UT2004 install for stock calibration (pass --ut2004 <dir> or install UT2004)"
        );
    };

    let mut team_paths = team_search_paths(source, skins);
    team_paths.splice(0..0, team_skins.map(Path::to_path_buf));

    let mut load_extras = extra_paths.to_vec();
    if engine == PrecisionSourceEngine::Ue3 {
        for p in &team_paths {
            if p != source && p.is_file() && !load_extras.contains(p) {
                load_extras.push(p.clone());
            }
        }
    }

    let source_closure = if super::ue45::using_game()
        && matches!(
            engine,
            PrecisionSourceEngine::Ue4 | PrecisionSourceEngine::Ue5
        ) {
        load_precision_from_game_archive(source, asset, &mut engine, probe_ue4)?
    } else {
        match load_precision_closure(
            engine,
            source,
            package_in_umod,
            asset,
            head,
            no_auto_head,
            &load_extras,
        ) {
            Ok(closure) => closure,
            Err(ue5_err) if probe_ue4 && engine == PrecisionSourceEngine::Ue5 => {
                match load_precision_closure(
                    PrecisionSourceEngine::Ue4,
                    source,
                    package_in_umod,
                    asset,
                    head,
                    no_auto_head,
                    &load_extras,
                ) {
                    Ok(closure) => {
                        engine = PrecisionSourceEngine::Ue4;
                        closure
                    }
                    Err(ue4_err) => {
                        anyhow::bail!(
                            "{}: failed to load as UE5 ({ue5_err}) or UE4 ({ue4_err})",
                            source.display()
                        );
                    }
                }
            }
            Err(err) => return Err(err.into()),
        }
    };

    let char_name = name
        .map(String::from)
        .unwrap_or_else(|| source_closure.character.name.clone());
    let package = unrealizer_core::games::sanitize_name(&char_name);
    let stage_root = resolve_stage_root(compile, ut2004_install, output, &package)?;
    if compile {
        check_compiler(ut2004_install.unwrap(), &package)?;
    }
    let (stock_label, stock_char) =
        load_precision_stock_baseline(root, &source_closure.character, Some(&char_name))?;

    let config = PrecisionPortConfig {
        mode,
        export_glb_path: export_glb.map(Path::to_path_buf),
        ..PrecisionPortConfig::default()
    };
    let ported = port_character_precision(&source_closure.character, engine, &stock_char, &config)?;

    let mut staged = stage_precision_port_to_ut2004(
        ported,
        Some(&source_closure),
        &char_name,
        Some(root),
        Some(&stock_label),
        Some(&stock_char),
        &team_paths,
    )?;
    if voice.is_some() || keep_source_clips {
        precision_option_notes(
            &mut staged.summary.notes,
            voice.is_some(),
            keep_source_clips,
        );
        if let Ok(bytes) = serde_json::to_vec_pretty(&staged.summary) {
            staged
                .files
                .insert(PathBuf::from("port_report.json"), bytes);
        }
    }

    let pre_compile_ok = !strict
        || (staged.summary.precision_report.passed
            && staged
                .summary
                .verification
                .as_ref()
                .is_some_and(|v| !v.has_failures()));
    if compile && strict && !pre_compile_ok {
        if json {
            emit_precision_output(
                true,
                &staged.summary,
                staged.files.len(),
                stage_root,
                export_glb,
                None,
            )?;
        } else {
            report_preflight_failure(std::io::stderr(), staged.summary.verification.as_ref())?;
        }
        enforce_strict(
            strict,
            None,
            staged.summary.verification.as_ref(),
            staged.summary.precision_report.passed,
        )?;
    }

    write_staged_files(stage_root, &staged.files)?;

    let compile_summary = if compile {
        let install = ut2004_install.expect("checked above when compile is true");
        Some(run_compile_and_verify(
            install,
            &staged.summary.package_name,
            &staged.character,
        )?)
    } else {
        None
    };

    emit_precision_output(
        json,
        &staged.summary,
        staged.files.len(),
        stage_root,
        export_glb,
        compile_summary.as_ref(),
    )?;

    enforce_strict(
        strict,
        compile_summary.as_ref(),
        staged.summary.verification.as_ref(),
        staged.summary.precision_report.passed,
    )?;
    Ok(())
}

const LEGACY_PACKAGE_EXTS: &[&str] = &[
    "u", "ukx", "usx", "gem", "upk", "xxx", "umd", "umod", "ut4mod",
];

fn source_ext_lower(source: &Path) -> String {
    source
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn should_use_precision(
    source: &Path,
    from_lower: Option<&str>,
    precision: bool,
    retarget_mode: Option<&str>,
    export_glb: Option<&Path>,
    using_game: bool,
) -> bool {
    if precision
        || retarget_mode.is_some()
        || export_glb.is_some()
        || matches!(from_lower, Some("ue4") | Some("ue5"))
    {
        return true;
    }
    if !matches!(from_lower, None | Some("auto")) {
        return false;
    }
    let ext = source_ext_lower(source);
    if ext == "uasset" {
        return true;
    }
    if LEGACY_PACKAGE_EXTS.contains(&ext.as_str()) {
        return false;
    }
    using_game
}

struct ThreadUeVersionGuard;

impl ThreadUeVersionGuard {
    fn set(ver: UeVersion) -> Self {
        set_thread_override(Some(ver));
        Self
    }
}

impl Drop for ThreadUeVersionGuard {
    fn drop(&mut self) {
        set_thread_override(None);
    }
}

fn is_valid_loaded_character(ch: &IrCharacter) -> bool {
    !ch.mesh.vertices.is_empty()
        && !ch.skeleton.bones.is_empty()
        && ch
            .mesh
            .vertices
            .iter()
            .all(|v| v.position.iter().all(|x| x.is_finite()))
}

fn load_precision_from_game_archive_once(
    source: &Path,
    asset: Option<&str>,
) -> anyhow::Result<CharacterClosure> {
    let loaded = super::ue45::load(source)?;
    let pkg_stem = source
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Character")
        .to_string();
    let char_src = CharacterSource::Ue45Package {
        path: loaded.path.clone(),
        package_name: pkg_stem,
        object_name: asset.map(String::from),
    };
    let mut closure = load_ue45_closure_from_loaded(char_src, &loaded, asset, |pkg_path| {
        super::ue45::load_relative(pkg_path, None).map_err(|e| {
            unrealizer_core::error::ParseError::InvalidData {
                offset: 0,
                message: e.to_string(),
            }
        })
    })?;
    closure.character.sync_mesh_skeleton();
    Ok(closure)
}

fn load_precision_from_game_archive(
    source: &Path,
    asset: Option<&str>,
    engine: &mut PrecisionSourceEngine,
    probe_ue4: bool,
) -> anyhow::Result<CharacterClosure> {
    let initial_err = match load_precision_from_game_archive_once(source, asset) {
        Ok(closure) if is_valid_loaded_character(&closure.character) => return Ok(closure),
        Ok(closure) => anyhow::anyhow!(
            "{}: loaded character has invalid geometry/skeleton (verts={}, bones={})",
            source.display(),
            closure.character.mesh.vertices.len(),
            closure.character.skeleton.bones.len()
        ),
        Err(err) => err,
    };

    if default_version().is_some() {
        return Err(initial_err);
    }

    let ue4_fallbacks = [
        (ue(4, 18), PrecisionSourceEngine::Ue4),
        (ue(4, 27), PrecisionSourceEngine::Ue4),
        (ue(4, 25), PrecisionSourceEngine::Ue4),
        (ue(4, 22), PrecisionSourceEngine::Ue4),
        (ue(4, 15), PrecisionSourceEngine::Ue4),
    ];
    let ue5_fallbacks = [
        (ue(5, 1), PrecisionSourceEngine::Ue5),
        (ue(5, 3), PrecisionSourceEngine::Ue5),
        (ue(5, 4), PrecisionSourceEngine::Ue5),
        (ue(5, 7), PrecisionSourceEngine::Ue5),
    ];
    let mut fallbacks: Vec<(UeVersion, PrecisionSourceEngine)> = Vec::new();
    match *engine {
        PrecisionSourceEngine::Ue4 => fallbacks.extend_from_slice(&ue4_fallbacks),
        PrecisionSourceEngine::Ue5 => {
            fallbacks.extend_from_slice(&ue5_fallbacks);
            if probe_ue4 {
                fallbacks.extend_from_slice(&ue4_fallbacks);
            }
        }
        _ => {}
    }
    let mut tried = Vec::with_capacity(fallbacks.len());
    for (ver, target_engine) in fallbacks {
        tried.push(ver.to_string());
        let _guard = ThreadUeVersionGuard::set(ver);
        if let Ok(closure) = load_precision_from_game_archive_once(source, asset) {
            if is_valid_loaded_character(&closure.character) {
                *engine = target_engine;
                return Ok(closure);
            }
        }
    }

    anyhow::bail!(
        "{}: failed to load archive character (tried fallback versions [{}]): {initial_err}",
        source.display(),
        tried.join(", ")
    );
}

fn detect_precision_engine(source: &Path) -> anyhow::Result<(PrecisionSourceEngine, bool)> {
    detect_precision_engine_inner(source, super::ue45::using_game())
}

fn detect_precision_engine_inner(
    source: &Path,
    using_game: bool,
) -> anyhow::Result<(PrecisionSourceEngine, bool)> {
    let ext = source_ext_lower(source);
    // Check explicit UE1-UE3 extensions before `--game` archive heuristics.
    if ext == "gem" {
        return Ok((PrecisionSourceEngine::Ue2, false));
    }
    if ext == "upk" || ext == "xxx" {
        return Ok((PrecisionSourceEngine::Ue3, false));
    }
    if ext == "umd" || ext == "umod" || ext == "ut4mod" {
        if let Ok(umod_bytes) = std::fs::read(source) {
            if let Ok(archive) = read_umod(&umod_bytes) {
                for entry in &archive.entries {
                    let lower = entry.name.to_ascii_lowercase();
                    if !(lower.ends_with(".u") || lower.ends_with(".ukx")) {
                        continue;
                    }
                    let start = entry.offset as usize;
                    let end = start.saturating_add(entry.size as usize);
                    if let Some(slice) = umod_bytes.get(start..end) {
                        if let Ok(pkg) = Package::parse(slice) {
                            if pkg.header.generation == EngineGeneration::Ue1 {
                                return Ok((PrecisionSourceEngine::Ue1, false));
                            }
                            return Ok((PrecisionSourceEngine::Ue2, false));
                        }
                    }
                }
            }
        }
        return Ok((PrecisionSourceEngine::Ue2, false));
    }
    if !matches!(ext.as_str(), "u" | "ukx" | "usx") && (ext == "uasset" || using_game) {
        if let Some(ver) = default_version() {
            let eng = if ver.major <= 4 {
                PrecisionSourceEngine::Ue4
            } else {
                PrecisionSourceEngine::Ue5
            };
            return Ok((eng, false));
        }
        if ext == "uasset" {
            if let Ok((pkg, _)) = Package::open(source) {
                if pkg.header.version != 0 {
                    return match pkg.header.generation {
                        EngineGeneration::Ue4 => Ok((PrecisionSourceEngine::Ue4, true)),
                        EngineGeneration::Ue5 => Ok((PrecisionSourceEngine::Ue5, true)),
                        _ => Ok((PrecisionSourceEngine::Ue5, true)),
                    };
                }
            }
        }
        return Ok((PrecisionSourceEngine::Ue5, true));
    }
    let raw = std::fs::read(source)
        .with_context(|| format!("reading source package {}", source.display()))?;
    let data = Package::decompress_if_compressed(raw)?;
    let pkg = Package::parse(&data)?;
    if pkg.header.is_early_ue3_proto() || pkg.header.generation == EngineGeneration::Ue3 {
        return Ok((PrecisionSourceEngine::Ue3, false));
    }
    match pkg.header.generation {
        EngineGeneration::Ue1 => Ok((PrecisionSourceEngine::Ue1, false)),
        EngineGeneration::Ue2 => Ok((PrecisionSourceEngine::Ue2, false)),
        EngineGeneration::Ue3 => Ok((PrecisionSourceEngine::Ue3, false)),
        EngineGeneration::Ue4 => Ok((PrecisionSourceEngine::Ue4, false)),
        EngineGeneration::Ue5 => Ok((PrecisionSourceEngine::Ue5, false)),
    }
}

fn auto_ps2_source(source: &Path, ps2_clips: bool) -> bool {
    ps2_clips
        && !matches!(source_ext_lower(source).as_str(), "umd" | "umod")
        && matches!(
            detect_precision_engine_inner(source, false),
            Ok((PrecisionSourceEngine::Ue1, _))
        )
}

fn precision_option_notes(notes: &mut Vec<String>, voice: bool, keep_source_clips: bool) {
    if keep_source_clips {
        notes.push("precision mode ignores --keep-source-clips".into());
    }
    if voice {
        notes.push(
            "precision mode ignores --voice (custom voice packs are only wired on the legacy path)"
                .into(),
        );
    }
}

fn report_preflight_failure(
    mut out: impl Write,
    verification: Option<&PortVerifyReport>,
) -> std::io::Result<()> {
    writeln!(
        out,
        "--strict: preflight failed. No package files were written."
    )?;
    if let Some(ver) = verification {
        print_verify_block("verify", ver);
    }
    Ok(())
}

fn check_compiler(install: &GameInstall, package: &str) -> anyhow::Result<()> {
    let plan =
        unrealizer_core::script::compile::plan(install, package).map_err(anyhow::Error::msg)?;
    anyhow::ensure!(plan.can_run(), "{}", plan.problems.join("; "));
    Ok(())
}

fn resolve_stage_root<'a>(
    compile: bool,
    ut2004_install: Option<&'a GameInstall>,
    output: &'a Path,
    package: &str,
) -> anyhow::Result<&'a Path> {
    unrealizer_core::ut2004_port::port::check_port_name(package)?;
    let root = if compile {
        let Some(inst) = ut2004_install else {
            anyhow::bail!("--compile requires a UT2004 install (pass --ut2004 <dir>)");
        };
        inst.root.as_path()
    } else {
        output
    };
    // Staging a voice pack can replace System/<package>.int before UCC runs.
    if compile
        || ut2004_install.is_some_and(|i| i.root == root)
        || unrealizer_core::games::identify(root) == Some(Game::Ut2004)
    {
        unrealizer_core::script::compile::check_package_name(package)
            .map_err(anyhow::Error::msg)?;
        unrealizer_core::script::compile::check_package_owner(root, package)
            .map_err(anyhow::Error::msg)?;
    }
    Ok(root)
}

// Unreal class names are case-insensitive even on case-sensitive build hosts.
// Check before writing sidecars or replacing any shared package sources.
fn check_rules_collision(root: &Path, files: &HashMap<PathBuf, Vec<u8>>) -> anyhow::Result<()> {
    let classes = Path::new("U2AnimRuntime/Classes");
    let dir = root.join(classes);
    if !dir.try_exists()? {
        return Ok(());
    }
    let generated = files
        .keys()
        .filter(|p| p.parent() == Some(classes))
        .filter_map(|p| p.file_name())
        .find(|n| n.to_string_lossy().starts_with("U2AnimRules_"))
        .context("missing generated Golem rules class")?;
    for entry in std::fs::read_dir(dir)? {
        if entry?.file_name().eq_ignore_ascii_case(generated) {
            anyhow::bail!(
                "duplicate Golem rules class {}",
                generated.to_string_lossy()
            );
        }
    }
    Ok(())
}

fn write_bake_report(
    output: &Path,
    install: Option<&Path>,
    name: &str,
    files: &mut HashMap<PathBuf, Vec<u8>>,
) -> anyhow::Result<()> {
    std::fs::create_dir_all(output)?;
    let root = output.canonicalize()?;
    if install.map(Path::canonicalize).transpose()?.as_ref() == Some(&root)
        || unrealizer_core::games::identify(&root) == Some(Game::Ut2004)
    {
        anyhow::bail!(
            "--golem-bake requires an output directory separate from the UT2004 install root"
        );
    }
    let path = PathBuf::from(format!("{name}.bake_report.json"));
    let bytes = files.remove(&path).context("missing Golem bake report")?;
    let mut sidecars = HashMap::from([(path, bytes)]);
    let rules = PathBuf::from(format!("{name}.anim_rules.json"));
    if let Some(data) = files.remove(&rules) {
        sidecars.insert(rules, data);
    }
    write_staged_files(output, &sidecars)
}

fn write_staged_files(stage_root: &Path, files: &HashMap<PathBuf, Vec<u8>>) -> anyhow::Result<()> {
    std::fs::create_dir_all(stage_root)
        .with_context(|| format!("creating output dir {}", stage_root.display()))?;
    let stage_real = stage_root.canonicalize()?;
    let mut packs = HashMap::new();
    for (rel, bytes) in files {
        if rel.is_absolute()
            || rel
                .components()
                .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            anyhow::bail!("refusing unsafe staged relative path `{}`", rel.display());
        }
        let dest = stage_root.join(rel);
        if let Some(parent) = dest.parent() {
            // Check existing ancestors before creating any missing directories.
            let mut ancestor = parent;
            while !ancestor.try_exists()? {
                ancestor = ancestor.parent().context("missing stage root")?;
            }
            if !ancestor.canonicalize()?.starts_with(&stage_real) {
                anyhow::bail!(
                    "refusing to write {}: its folder links outside {}",
                    dest.display(),
                    stage_root.display()
                );
            }
        }
        if let Ok(meta) = std::fs::symlink_metadata(&dest) {
            if meta.file_type().is_symlink() {
                anyhow::bail!("refusing to write through symlink {}", dest.display());
            }
        }
        if let Some(pack) = merge_staged_pack(stage_root, rel, bytes)? {
            packs.insert(rel, pack);
        }
    }
    check_staged_classes(stage_root, files)?;
    for (rel, bytes) in staged_order(files) {
        let dest = stage_root.join(rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        write_atomic(&dest, packs.get(rel).unwrap_or(bytes))
            .with_context(|| format!("writing {}", dest.display()))?;
    }
    remove_old_voice(&stage_real, files)?;
    Ok(())
}

fn add_roundtrip_check(report: &mut PortVerifyReport, item: CheckItem) {
    report.overall = report.overall.worst(item.status);
    report.checks.push(item);
}

fn run_compile_and_verify(
    install: &GameInstall,
    package_name: &str,
    character: &IrCharacter,
) -> anyhow::Result<CompileSummary> {
    if !install.root.join("System").is_dir() {
        anyhow::bail!(
            "--compile target does not look like a UT2004 install (missing System/ folder): {}",
            install.root.display()
        );
    }
    let outcome = compile_package(install, package_name)?;
    let (post_verify, post_verify_err) = if outcome.success && outcome.output.is_file() {
        let mesh_name = format!("{package_name}Mesh");
        match verify_package_against_install(
            &outcome.output,
            Some(&mesh_name),
            None,
            &install.root,
            &[],
        ) {
            Ok(mut rep) => {
                let mut readback_err = None;
                match compare_compiled_to_ir(
                    &outcome.output,
                    Some(&mesh_name),
                    &install.root,
                    character,
                ) {
                    Ok(item) => add_roundtrip_check(&mut rep, item),
                    Err(e) => {
                        readback_err = Some(format!("compiled read-back failed: {e}"));
                    }
                }
                (Some(rep), readback_err)
            }
            Err(e) => (None, Some(e.to_string())),
        }
    } else {
        (None, None)
    };
    Ok(CompileSummary {
        command: outcome.command,
        output: outcome.output,
        success: outcome.success,
        patched_meshes: outcome.patched_meshes,
        post_compile_verification: post_verify,
        post_compile_verification_error: post_verify_err,
    })
}

fn emit_legacy_output(
    json: bool,
    s: &PortCalibrationSummary,
    file_count: usize,
    stage_root: &Path,
    compile_summary: Option<&CompileSummary>,
) -> anyhow::Result<()> {
    if json {
        let payload = PortCliJson {
            summary: s,
            compile: compile_summary,
            export_glb: None,
        };
        serde_json::to_writer_pretty(std::io::stdout(), &payload)?;
        std::io::stdout().write_all(b"\n")?;
        return Ok(());
    }
    println!(
        "Ported {} ({:?}) -> {} ({file_count} files written to {})",
        s.display_name,
        s.source_game,
        s.package_name,
        stage_root.display()
    );
    println!(
        "  scale/floor  source {:.2} UU -> target {:.2} UU (scale {:.4}, floor {:.2} UU)",
        s.scale_floor.source_height,
        s.scale_floor.target_height,
        s.scale_floor.scale_factor,
        s.scale_floor.measured_floor_z
    );
    if let Some(q) = &s.quat_audit {
        println!(
            "  quaternions  {} sequences, {} sign flips fixed ({} non-unit normalized)",
            q.sequences_checked, q.flips_fixed, q.non_unit_fixed
        );
    }
    if s.grounded_clips_shifted > 0 {
        println!(
            "  grounding    {} grounded clip(s) anchored (max shift {:.2} UU)",
            s.grounded_clips_shifted, s.max_clip_floor_shift_uu
        );
    }
    for note in &s.notes {
        println!("  note         {note}");
    }
    if let Some(ver) = &s.verification {
        print_verify_block("verify", ver);
    }
    if let Some(c) = compile_summary {
        print_compile_summary(c);
    }
    Ok(())
}

fn emit_precision_output(
    json: bool,
    summary: &PrecisionStageSummary,
    file_count: usize,
    stage_root: &Path,
    export_glb: Option<&Path>,
    compile_summary: Option<&CompileSummary>,
) -> anyhow::Result<()> {
    if json {
        let payload = PortCliJson {
            summary,
            compile: compile_summary,
            export_glb,
        };
        serde_json::to_writer_pretty(std::io::stdout(), &payload)?;
        std::io::stdout().write_all(b"\n")?;
    } else {
        print_precision_summary(summary, file_count, stage_root, export_glb);
        if let Some(c) = compile_summary {
            print_compile_summary(c);
        }
    }
    Ok(())
}

fn print_precision_summary(
    s: &PrecisionStageSummary,
    file_count: usize,
    stage_root: &Path,
    export_glb: Option<&Path>,
) {
    println!(
        "Ported {} ({}, {}) -> {} ({file_count} files written to {})",
        s.display_name,
        s.engine,
        s.mode_used,
        s.package_name,
        stage_root.display()
    );
    println!(
        "  calibration  scale {:.4}, folded {} bone(s), {} clip(s), weapon_grip={}",
        s.scale_applied, s.folded_bones, s.retargeted_clips, s.weapon_grip_solved
    );
    let r = &s.precision_report;
    let bdot = r
        .barrel_dot
        .map_or_else(|| "none".into(), |d| format!("{d:.4}"));
    println!(
        "  precision    passed={} bind_flips={} anim_p99={:.3} seam_tear={:.6} xlimb={} qflips={} loop_seam={:.2}deg barrel_dot={bdot}",
        r.passed,
        r.bind_flip_count,
        r.anim_p99_edge_stretch,
        r.seam_tear_max_uu,
        r.cross_limb_violations,
        r.quat_flips,
        r.max_loop_seam_deg
    );
    if let Some(glb) = export_glb {
        println!("  glb          {}", glb.display());
    }
    for note in &s.notes {
        println!("  note         {note}");
    }
    if let Some(ver) = &s.verification {
        print_verify_block("verify", ver);
    }
}

fn print_compile_summary(c: &CompileSummary) {
    println!(
        "  compile      {} -> {} (patched {} mesh material table(s))",
        if c.success { "OK" } else { "FAILED" },
        c.output.display(),
        c.patched_meshes
    );
    if let Some(ref pv) = c.post_compile_verification {
        print_verify_block("binary verify", pv);
    }
    if let Some(ref err) = c.post_compile_verification_error {
        println!("  binary verify FAILED to run: {err}");
    }
}

fn enforce_strict(
    strict: bool,
    compile_summary: Option<&CompileSummary>,
    verification: Option<&PortVerifyReport>,
    precision_passed: bool,
) -> anyhow::Result<()> {
    if let Some(c) = compile_summary.filter(|c| !c.success) {
        anyhow::bail!("ucc make failed for {}", c.output.display());
    }
    if !strict {
        return Ok(());
    }
    if let Some(c) = compile_summary {
        if let Some(ref err) = c.post_compile_verification_error {
            anyhow::bail!("--strict: post-compile binary verification failed: {err}");
        }
        match c.post_compile_verification.as_ref() {
            None => anyhow::bail!(
                "--strict: post-compile binary verification did not complete (compiled package missing)"
            ),
            Some(pv) if pv.has_failures() => {
                anyhow::bail!("--strict: post-compile binary verification reported failures");
            }
            Some(_) => {}
        }
    }
    if !precision_passed {
        anyhow::bail!("--strict: precision mathematical verification gate did not pass");
    }
    match verification {
        None => anyhow::bail!(
            "--strict requires a UT2004 install for mathematical verification (pass --ut2004 <dir>)"
        ),
        Some(v) if v.has_failures() => {
            anyhow::bail!("--strict: stock UT2004 verification reported failures");
        }
        Some(_) => Ok(()),
    }
}

fn print_verify_block(label: &str, ver: &PortVerifyReport) {
    println!("  {label} ({}) -> {:?}", ver.stock_reference, ver.overall);
    for item in &ver.checks {
        let tag = match item.status {
            CheckStatus::Pass => "PASS",
            CheckStatus::Warn => "WARN",
            CheckStatus::Fail => "FAIL",
            CheckStatus::Skip => "SKIP",
        };
        println!("    [{tag}] {:<18} {}", item.name, item.summary);
    }
}

fn resolve_ut2004_install_optional(explicit: Option<&Path>) -> anyhow::Result<Option<GameInstall>> {
    if let Some(p) = explicit {
        if !p.is_dir() {
            anyhow::bail!("UT2004 folder does not exist: {}", p.display());
        }
        let installs = detect_installs(&[], &[p.to_path_buf()]);
        if let Some(inst) = installs.into_iter().find(|i| i.game == Game::Ut2004) {
            return Ok(Some(inst));
        }
        return Ok(Some(GameInstall {
            game: Game::Ut2004,
            root: p.to_path_buf(),
        }));
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_default();
    let installs = detect_installs(&default_steam_roots(&home), &[]);
    Ok(installs.into_iter().find(|i| i.game == Game::Ut2004))
}

#[cfg(test)]
mod tests {
    use super::*;
    use unrealizer_core::ut2004_port::ka;

    fn temp_root(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("port-{label}-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        root
    }

    #[test]
    fn staging_refuses_handwritten_species_before_writes() {
        let root = temp_root("species");
        let species = PathBuf::from("Hero/Classes/HeroSpecies.uc");
        let entry = PathBuf::from("Hero/Classes/Hero.uc");
        std::fs::create_dir_all(root.join("Hero/Classes")).unwrap();
        std::fs::write(root.join(&species), "handwritten").unwrap();
        let files = HashMap::from([
            (PathBuf::from("System/Hero.upl"), b"Player=()".to_vec()),
            (species.clone(), b"// Generated by Unrealizer.\n".to_vec()),
            (entry.clone(), b"// Generated by Unrealizer.\n".to_vec()),
        ]);
        assert!(write_staged_files(&root, &files).is_err());
        assert!(!root.join(&entry).exists());
        assert!(!root.join("System").exists());
        assert_eq!(std::fs::read(root.join(&species)).unwrap(), b"handwritten");
        // An older runtime source from an earlier port is simply replaced.
        let runtime = PathBuf::from("U2AnimRuntime/Classes/U2AnimDriver.uc");
        std::fs::create_dir_all(root.join(&runtime).parent().unwrap()).unwrap();
        std::fs::write(root.join(&runtime), "old").unwrap();
        check_staged_classes(&root, &HashMap::from([(runtime, b"new".to_vec())])).unwrap();
        std::fs::write(root.join(&entry), &files[&entry]).unwrap();
        write_staged_files(&root, &files).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn staging_leaves_someone_elses_models_alone() {
        let root = temp_root("models");
        let model = PathBuf::from("Hero/Models/HeroMesh.psk");
        let entry = PathBuf::from("Hero/Classes/Hero.uc");
        let files = HashMap::from([
            (PathBuf::from("System/Hero.upl"), b"Player=()".to_vec()),
            (PathBuf::from("Hero/Animations/Hero.psa"), b"new".to_vec()),
            (model.clone(), b"new".to_vec()),
            (entry.clone(), b"// Generated by Unrealizer.\n".to_vec()),
        ]);
        assert_eq!(staged_order(&files)[0].0, &entry);
        std::fs::create_dir_all(root.join("Hero/Models")).unwrap();
        std::fs::write(root.join(&model), "handmade").unwrap();
        let err = write_staged_files(&root, &files).unwrap_err().to_string();
        assert!(err.contains("did not make the package Hero"), "{err}");
        assert_eq!(std::fs::read(root.join(&model)).unwrap(), b"handmade");
        assert!(!root.join(&entry).exists());
        // Several files in the way: the message names the same one every time.
        std::fs::create_dir_all(root.join("Hero/Textures")).unwrap();
        let mut many = files.clone();
        for i in 0..9 {
            let skin = PathBuf::from(format!("Hero/Textures/Skin{i}.tga"));
            std::fs::write(root.join(&skin), "handmade").unwrap();
            many.insert(skin, b"new".to_vec());
        }
        let err = write_staged_files(&root, &many).unwrap_err().to_string();
        assert!(err.contains("HeroMesh.psk"), "{err}");
        // The same content is fine, and so is a package we made.
        std::fs::write(root.join(&model), "new").unwrap();
        write_staged_files(&root, &files).unwrap();
        std::fs::write(root.join(&model), "older port").unwrap();
        write_staged_files(&root, &files).unwrap();
        assert_eq!(std::fs::read(root.join(&model)).unwrap(), b"new");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn staging_preserves_shared_karma_pack() {
        let root = temp_root("pack");
        let path = PathBuf::from("KarmaData/Hero.ka");
        std::fs::create_dir(root.join("KarmaData")).unwrap();
        std::fs::write(
            root.join(&path),
            r#"<KARMA><ASSET id="Guest"/><ASSET id="Hero"/></KARMA>"#,
        )
        .unwrap();
        let files = HashMap::from([(
            path.clone(),
            br#"<KARMA><ASSET id="Hero"><PART id="head"/></ASSET></KARMA>"#.to_vec(),
        )]);
        write_staged_files(&root, &files).unwrap();
        let doc = ka::parse(&std::fs::read_to_string(root.join(path)).unwrap());
        assert!(ka::find_asset(&doc, "Guest").is_some());
        assert_eq!(ka::find_asset(&doc, "Hero").unwrap().children.len(), 1);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn staging_replaces_hard_links_without_touching_original() {
        let root = temp_root("hardlink");
        let old = root.join("original");
        std::fs::write(&old, b"old").unwrap();
        std::fs::hard_link(&old, root.join("port_report.json")).unwrap();
        let files = HashMap::from([(PathBuf::from("port_report.json"), b"new".to_vec())]);
        write_staged_files(&root, &files).unwrap();
        assert_eq!(std::fs::read(old).unwrap(), b"old");
        assert_eq!(
            std::fs::read(root.join("port_report.json")).unwrap(),
            b"new"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn voiceless_rebuild_only_removes_generated_voice() {
        let root = temp_root("rebuild");
        let spec = serde_json::from_str(r#"{"voice_name":"Demo","sounds":{}}"#).unwrap();
        let voice =
            unrealizer_core::ut2004_port::voice::build_voice(&spec, "Hero", "Species", false, None)
                .unwrap();
        write_staged_files(&root, &voice.files).unwrap();
        let files = HashMap::from([(PathBuf::from("System/Hero.upl"), b"Player=()".to_vec())]);
        let paths = [
            "Hero/Classes/HeroVoice.uc",
            "Hero/Classes/HeroSoundGroup.uc",
            "System/Hero.int",
        ];
        write_staged_files(&root, &files).unwrap();
        for path in paths {
            assert!(!root.join(path).exists(), "{path}");
            std::fs::write(root.join(path), "handwritten").unwrap();
        }
        assert!(root.join("Hero/Classes/HeroSpecies.uc").exists());
        write_staged_files(&root, &files).unwrap();
        for path in paths {
            assert_eq!(std::fs::read(root.join(path)).unwrap(), b"handwritten");
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn invalid_compile_target_rejects_staging() {
        let root = temp_root("ucc");
        let install = GameInstall {
            game: Game::Ut2004,
            root: root.clone(),
        };
        let report = root.join("port_report.json");
        std::fs::write(&report, "original").unwrap();
        assert!(check_compiler(&install, "Hero")
            .unwrap_err()
            .to_string()
            .contains("UCC"));
        assert_eq!(std::fs::read(report).unwrap(), b"original");
        assert!(!root.join("System").exists());
        assert!(!root.join("Hero").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn glb_export_protects_the_source() {
        let root = temp_root("glb");
        let source = root.join("Hero.ukx");
        std::fs::write(&source, b"original").unwrap();
        let err = run(
            &source,
            None,
            None,
            None,
            None,
            false,
            None,
            &[],
            None,
            &[],
            Some(&root),
            &root,
            false,
            None,
            false,
            true,
            None,
            Some(&source),
            false,
            false,
            false,
            false,
            false,
            false,
            None,
            false,
        )
        .unwrap_err();
        assert!(err.to_string().contains("refusing to overwrite"), "{err}");
        assert_eq!(std::fs::read(source).unwrap(), b"original");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn auto_uc2_skins_join_team_search() {
        let root = temp_root("team");
        let anim = root.join("Animations");
        std::fs::create_dir(&anim).unwrap();
        std::fs::create_dir(root.join("Textures")).unwrap();
        let src = anim.join("Player.ukx");
        let skin = anim.join("../Textures/T_CharacterSkins.utx");
        std::fs::write(&skin, []).unwrap();
        assert_eq!(team_search_paths(&src, &[]), [src.clone(), skin]);
        let sibling = anim.join("T_CharacterSkins.utx");
        std::fs::write(&sibling, []).unwrap();
        assert_eq!(team_search_paths(&src, &[]), [src.clone(), sibling]);
        let explicit = root.join("chosen.utx");
        assert_eq!(
            team_search_paths(&src, std::slice::from_ref(&explicit)),
            [src, explicit]
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn bare_ut3_source_finds_siblings() {
        // Keep the other parallel tests in their original working directory.
        if std::env::var_os("UNREALIZER_BARE_UPK_TEST").is_some() {
            let paths = team_search_paths(Path::new("CH_Test_Cine.upk"), &[]);
            assert_eq!(paths.len(), 2);
            assert!(paths[1].ends_with("CH_Test_Male.upk"));
            return;
        }
        let root = temp_root("siblings");
        for name in ["CH_Test_Cine.upk", "CH_Test_Male.upk"] {
            std::fs::write(root.join(name), []).unwrap();
        }
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("bare_ut3_source_finds_siblings")
            .env("UNREALIZER_BARE_UPK_TEST", "1")
            .current_dir(&root)
            .status()
            .unwrap();
        std::fs::remove_dir_all(root).unwrap();
        assert!(status.success());
    }

    #[test]
    fn precision_reports_ignored_source_clips() {
        let mut notes = Vec::new();
        precision_option_notes(&mut notes, false, true);
        assert_eq!(notes, ["precision mode ignores --keep-source-clips"]);
    }

    #[test]
    fn failed_preflight_does_not_claim_writes() {
        let mut buf = Vec::new();
        report_preflight_failure(&mut buf, None).unwrap();
        let text = String::from_utf8(buf).unwrap();
        assert!(text.contains("No package files were written"));
        assert!(!text.contains("files written to"));
    }

    #[test]
    fn auto_ps2_clips_only_for_ue1() {
        let root = temp_root("ps2");
        let path = root.join("Hero.u");
        let pkg =
            unrealizer_core::package::fixtures::minimal_compact_package(69, false, "Mesh", "Hero");
        std::fs::write(&path, pkg).unwrap();
        assert!(auto_ps2_source(&path, true));
        assert!(!auto_ps2_source(&path, false));
        assert!(!auto_ps2_source(Path::new("Hero.upk"), true));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn staging_protects_stock_files_but_allows_rebuilding_custom_packages() {
        let tmp = std::env::temp_dir().join(format!("port-stock-{}", std::process::id()));
        let install = GameInstall {
            game: Game::Ut2004,
            root: tmp.join("install"),
        };
        let system = install.root.join("System");
        std::fs::create_dir_all(&system).unwrap();
        std::fs::write(system.join("UT2004.ini"), []).unwrap();
        std::fs::write(system.join("XGame.int"), b"stock").unwrap();
        std::fs::write(system.join("Hero.u"), b"previous build").unwrap();
        let stage = |name: &str| -> anyhow::Result<()> {
            let root = resolve_stage_root(true, Some(&install), &tmp, name)?;
            write_staged_files(
                root,
                &HashMap::from([(
                    PathBuf::from(format!("System/{name}.int")),
                    b"voice".to_vec(),
                )]),
            )
        };
        assert!(stage("XGame")
            .unwrap_err()
            .to_string()
            .contains("stock game package"));
        assert!(resolve_stage_root(false, None, &install.root, "xGAME").is_err());
        assert_eq!(std::fs::read(system.join("XGame.int")).unwrap(), b"stock");
        // A third-party Hero.u with no generated source is left alone.
        assert!(stage("Hero")
            .unwrap_err()
            .to_string()
            .contains("Refusing to overwrite"));
        let classes = install.root.join("Hero/Classes");
        std::fs::create_dir_all(&classes).unwrap();
        std::fs::write(classes.join("Hero.uc"), "// Generated by Unrealizer.\n").unwrap();
        stage("Hero").unwrap();
        std::fs::write(system.join("Other.upl"), b"theirs").unwrap();
        assert!(stage("Other").is_err());
        assert_eq!(std::fs::read(system.join("Hero.int")).unwrap(), b"voice");
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn duplicate_rules_are_rejected_case_insensitively() {
        let tmp = std::env::temp_dir().join(format!("rules-{}", std::process::id()));
        let dir = tmp.join("U2AnimRuntime/Classes");
        std::fs::create_dir_all(&dir).unwrap();
        let files = HashMap::from([(
            PathBuf::from("U2AnimRuntime/Classes/U2AnimRules_Demo.uc"),
            vec![],
        )]);
        std::fs::write(dir.join("U2AnimRules_Other.uc"), []).unwrap();
        check_rules_collision(&tmp, &files).unwrap();
        std::fs::write(dir.join("u2animrules_DEMO.uc"), []).unwrap();
        assert!(check_rules_collision(&tmp, &files).is_err());
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn flag_off_marine_port_hashes_if_installed() {
        use sha2::{Digest, Sha256};
        let Some(home) = std::env::home_dir() else {
            return;
        };
        let Some(root) = default_steam_roots(&home)
            .into_iter()
            .map(|p| p.join("steamapps/common"))
            .find(|p| {
                p.join(
                    "Unreal II The Awakening/Meshes/Characters/MarineMedium/MarineMediumBody.gem",
                )
                .is_file()
                    && p.join("Unreal Tournament 2004/Animations/HumanMaleA.ukx")
                        .is_file()
            })
        else {
            return;
        };
        let source = root
            .join("Unreal II The Awakening/Meshes/Characters/MarineMedium/MarineMediumBody.gem");
        let mut opts = PortOptions::new("MarineMedium");
        opts.ut2004_root = Some(root.join("Unreal Tournament 2004"));
        opts.team_search_paths = team_search_paths(&source, &[]);
        let bundle = load_unreal2_source(&source, None, &[]).unwrap();
        let output = port_bundle_to_ut2004(bundle, &opts).unwrap();
        assert_eq!(output.files.len(), 7);
        for (ext, expected) in [
            (
                "psa",
                "74b4bcad69a75a227366e7d713f6182022f1d9edb210d879ad0363ab167e685a",
            ),
            (
                "psk",
                "4e4ae6b38d996e1263fdff0363bd0925e3d88402b2a503096686f345daa198c3",
            ),
        ] {
            let path = PathBuf::from(format!("MarineMedium/Models/MarineMedium.{ext}"));
            let digest: String = Sha256::digest(&output.files[&path])
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            assert_eq!(digest, expected);
        }
    }

    #[test]
    fn compile_keeps_named_bake_reports_out_of_install() {
        let tmp = std::env::temp_dir().join(format!("bake-stage-{}", std::process::id()));
        let install = tmp.join("sandbox");
        let output = tmp.join("out");
        std::fs::create_dir_all(&install).unwrap();
        for name in ["Marine", "Aida"] {
            let report = format!("{name}.bake_report.json");
            let mut files = HashMap::from([
                (PathBuf::from(&report), name.as_bytes().to_vec()),
                (PathBuf::from(format!("{name}.anim_rules.json")), vec![]),
                (
                    PathBuf::from(format!("U2AnimRuntime/Classes/U2AnimRules_{name}Mesh.uc")),
                    vec![],
                ),
                (PathBuf::from("port_report.json"), vec![]),
            ]);
            assert!(
                write_bake_report(&install.join("."), Some(&install), name, &mut files).is_err()
            );
            write_bake_report(&output, Some(&install), name, &mut files).unwrap();
            write_staged_files(&install, &files).unwrap();
            assert!(!install.join(report).exists());
            let sidecar = format!("{name}.anim_rules.json");
            assert!(output.join(&sidecar).exists());
            assert!(!install.join(sidecar).exists());
            assert!(install
                .join(format!("U2AnimRuntime/Classes/U2AnimRules_{name}Mesh.uc"))
                .is_file());
        }
        assert!(install.join("port_report.json").exists());
        std::fs::create_dir_all(install.join("System")).unwrap();
        std::fs::write(install.join("System/UT2004.ini"), []).unwrap();
        let mut files = HashMap::from([(PathBuf::from("Aida.bake_report.json"), vec![])]);
        assert!(write_bake_report(&install, None, "Aida", &mut files).is_err());
        assert_eq!(
            std::fs::read(output.join("Marine.bake_report.json")).unwrap(),
            b"Marine"
        );
        assert_eq!(
            std::fs::read(output.join("Aida.bake_report.json")).unwrap(),
            b"Aida"
        );
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn routing_prefers_explicit_ue1_to_ue3_extensions_over_using_game() {
        for ext in [
            "u", "ukx", "usx", "gem", "upk", "xxx", "umd", "umod", "ut4mod",
        ] {
            let p = PathBuf::from(format!("Char.{ext}"));
            assert!(
                !should_use_precision(&p, None, false, None, None, true),
                "{ext} must stay legacy when --game is active"
            );
            assert!(
                !should_use_precision(&p, Some("auto"), false, None, None, true),
                "{ext} with --from auto must stay legacy when --game is active"
            );
        }
        assert!(should_use_precision(
            Path::new("Char.uasset"),
            None,
            false,
            None,
            None,
            false
        ));
        assert!(should_use_precision(
            Path::new("Content/Chars/Hero"),
            None,
            false,
            None,
            None,
            true
        ));
        assert!(should_use_precision(
            Path::new("pakchunk0.pak"),
            Some("auto"),
            false,
            None,
            None,
            true
        ));
        assert!(should_use_precision(
            Path::new("Char.upk"),
            Some("ut3"),
            true,
            None,
            None,
            true
        ));
    }

    #[test]
    fn detect_precision_engine_checks_legacy_extensions_before_using_game() {
        assert_eq!(
            detect_precision_engine_inner(Path::new("Bot.gem"), true).unwrap(),
            (PrecisionSourceEngine::Ue2, false)
        );
        assert_eq!(
            detect_precision_engine_inner(Path::new("CH_Krall.upk"), true).unwrap(),
            (PrecisionSourceEngine::Ue3, false)
        );
        assert_eq!(
            detect_precision_engine_inner(Path::new("Char.xxx"), true).unwrap(),
            (PrecisionSourceEngine::Ue3, false)
        );
    }

    fn compile_summary() -> CompileSummary {
        CompileSummary {
            command: "ucc make".into(),
            output: PathBuf::from("System/Test.ukx"),
            success: true,
            patched_meshes: 0,
            post_compile_verification: Some(PortVerifyReport {
                subject: "Test".into(),
                stock_reference: "HumanMaleA.MercMaleD".into(),
                overall: CheckStatus::Pass,
                checks: Vec::new(),
            }),
            post_compile_verification_error: None,
        }
    }

    #[test]
    fn failed_compile_is_an_error_without_strict() {
        let mut cs = compile_summary();
        cs.success = false;
        let err = enforce_strict(false, Some(&cs), None, true).unwrap_err();
        assert!(err.to_string().contains("ucc make failed"));
    }

    #[test]
    fn strict_rejects_failed_compiled_roundtrip() {
        let mut cs = compile_summary();
        let report = cs.post_compile_verification.as_mut().unwrap();
        let stock = report.clone();
        add_roundtrip_check(
            report,
            CheckItem {
                name: "compiled_roundtrip".into(),
                status: CheckStatus::Fail,
                summary: "missing animation".into(),
                details: serde_json::Value::Null,
            },
        );
        assert_eq!(report.overall, CheckStatus::Fail);
        assert!(enforce_strict(true, Some(&cs), Some(&stock), true).is_err());
        assert!(enforce_strict(false, Some(&cs), Some(&stock), true).is_ok());
    }

    #[test]
    fn enforce_strict_fails_on_readback_error() {
        let mut cs = compile_summary();
        cs.post_compile_verification_error = Some("compiled read-back failed: bad".into());
        let ver = PortVerifyReport {
            subject: "Test".into(),
            stock_reference: "HumanMaleA.MercMaleD".into(),
            overall: CheckStatus::Pass,
            checks: Vec::new(),
        };
        let err = enforce_strict(true, Some(&cs), Some(&ver), true).unwrap_err();
        assert!(
            err.to_string()
                .contains("post-compile binary verification failed"),
            "{err}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn write_staged_files_rejects_leaf_symlink() {
        let tmp =
            std::env::temp_dir().join(format!("unrealizer-port-symlink-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let stage = tmp.join("stage");
        std::fs::create_dir_all(&stage).unwrap();
        let target = tmp.join("sensitive.txt");
        std::fs::write(&target, b"keep-me").unwrap();
        std::os::unix::fs::symlink(&target, stage.join("port_report.json")).unwrap();

        let mut files = HashMap::new();
        files.insert(PathBuf::from("port_report.json"), b"overwrite".to_vec());
        let err = write_staged_files(&stage, &files).unwrap_err();
        assert!(err.to_string().contains("symlink"), "{err}");
        assert_eq!(std::fs::read(&target).unwrap(), b"keep-me");
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
