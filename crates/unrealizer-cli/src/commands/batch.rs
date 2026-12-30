// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! `batch <dir>`: convert every package under a game install or mod folder.
//!
//! The parent walks the folder, reads each package's header and tables
//! in-process (cheap, and enough to explain unreadable files), then hands
//! each readable package to a `batch-package` child process. A child that
//! crashes or hangs on an odd community package only costs that package;
//! the batch carries on and the report says what happened.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{bail, Context};
use serde::{Deserialize, Serialize};
use unrealizer_core::assets::common::export_class_name;
use unrealizer_core::assets::sound::read_sound_export;
use unrealizer_core::assets::xact;
use unrealizer_core::convert::map::{default_search_dirs, expand_search_dir, PackageSearch};
use unrealizer_core::diagnose::{self, export_kinds, ExportKind, PackageContents, Problem};
use unrealizer_core::files::write_atomic;
use unrealizer_core::games::{header_game, install_search_dirs, Game};
use unrealizer_core::package::{EngineGeneration, Package};

use super::export_sound::{export_xact, is_xact_path, xact_track_names};

const REPORT_FILE: &str = "batch-report.json";

/// Options for [`run`].
pub struct BatchOptions {
    pub check_only: bool,
    pub search: Vec<PathBuf>,
    pub jobs: Option<usize>,
    pub timeout: Duration,
    pub json: bool,
}

#[derive(Serialize)]
struct BatchReport {
    tool_version: &'static str,
    source: String,
    output: String,
    check_only: bool,
    /// What the run was asked to do; `summary` is what it got.
    asked: Asked,
    seconds: f64,
    summary: Summary,
    packages: Vec<PackageReport>,
}

/// The settings a run used, so two reports can be compared.
#[derive(Serialize)]
struct Asked {
    check_only: bool,
    search: Vec<String>,
    jobs: usize,
    timeout_seconds: u64,
}

impl Asked {
    fn of(opts: &BatchOptions, jobs: usize) -> Self {
        Asked {
            check_only: opts.check_only,
            search: opts
                .search
                .iter()
                .map(|p| p.display().to_string())
                .collect(),
            jobs,
            timeout_seconds: opts.timeout.as_secs(),
        }
    }
}

/// Lower-case hex sha256 of a file, or `None` if it can't be read.
fn sha256_file(path: &Path) -> Option<String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Some(
        hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
    )
}

/// Fill in `output_sha256` for every file a package wrote.
fn hash_outputs(output: &Path, packages: &mut [PackageReport]) {
    for p in packages {
        p.output_sha256 = p
            .outputs
            .iter()
            .filter_map(|rel| Some((rel.clone(), sha256_file(&output.join(rel))?)))
            .collect();
    }
}

#[derive(Serialize, Default)]
struct Summary {
    packages: usize,
    converted: usize,
    partial: usize,
    failed: usize,
    unreadable: usize,
    nothing_to_convert: usize,
    readable: usize,
    files_written: usize,
}

#[derive(Serialize)]
struct PackageReport {
    /// Path relative to the scanned folder.
    path: String,
    bytes: u64,
    /// sha256 of the package file (absent inside .pak/.utoc archives).
    #[serde(skip_serializing_if = "Option::is_none")]
    sha256: Option<String>,
    /// `converted`, `partial`, `failed`, `unreadable`, `nothing-to-convert`,
    /// or `readable` (with `--check`).
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    engine: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    contents: Option<PackageContents>,
    /// Packages this one imports that weren't found in the scanned or
    /// `--search` folders.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    missing_dependencies: Vec<String>,
    /// Where to find each missing dependency on Unreal Archive.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    find_online: std::collections::BTreeMap<String, String>,
    /// Files written, relative to the batch output folder.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    outputs: Vec<String>,
    /// sha256 of each file in `outputs`.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    output_sha256: std::collections::BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    problems: Vec<Problem>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    notes: Vec<String>,
}

/// What a `batch-package` child prints as its last stdout line.
#[derive(Serialize, Deserialize, Default)]
struct WorkerResult {
    problems: Vec<WorkerProblem>,
    notes: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct WorkerProblem {
    summary: String,
    technical: Option<String>,
}

pub fn run(source: &Path, output: &Path, opts: &BatchOptions) -> anyhow::Result<()> {
    let started = Instant::now();
    let archive_only =
        super::ue45::using_game() || unrealizer_core::archive::vfs::is_archive(source);
    let files = if archive_only {
        Vec::new()
    } else {
        scan(source)?
    };
    let archives = archive_only || has_archives(source);
    if files.is_empty() && !archives {
        bail!(
            "no Unreal packages found under {} (looked for: {})",
            source.display(),
            diagnose::PACKAGE_EXTENSIONS.join(", ")
        );
    }
    std::fs::create_dir_all(output)
        .with_context(|| format!("failed to create {}", output.display()))?;
    let output = output
        .canonicalize()
        .with_context(|| format!("failed to resolve {}", output.display()))?;
    super::ue45::output_guard(source)?.export(&output.join(REPORT_FILE))?;

    let mut packages = if archives {
        match run_archives(source, &output, opts) {
            Ok(reports) => reports,
            Err(err) if !files.is_empty() => {
                eprintln!("skipped archives: {err:#}");
                Vec::new()
            }
            Err(err) => return Err(err),
        }
    } else {
        Vec::new()
    };
    if files.is_empty() {
        return finish_batch(source, &output, opts, started, 1, packages);
    }

    // Package names available to satisfy imports: everything scanned plus
    // whatever sits in the --search folders.
    let mut known: Vec<String> = files.iter().map(|f| package_name(f)).collect();
    if source.is_file() {
        let local = source
            .canonicalize()
            .unwrap_or_else(|_| source.to_path_buf());
        known.extend(package_names_in(&default_search_dirs(&local, &[])));
    }
    for dir in &opts.search {
        known.extend(package_names_in(&expand_search_dir(dir)));
    }
    known.sort();
    known.dedup();
    // Stock packages of this machine's game installs, which the converters
    // fall back to (`default_search_dirs`), per game.
    let installed: Vec<(Game, Vec<String>)> = [Game::Ut99, Game::Ut2004, Game::Ut3]
        .into_iter()
        .map(|g| {
            let mut names = package_names_in(&install_search_dirs(g));
            names.sort();
            (g, names)
        })
        .collect();

    let jobs = opts
        .jobs
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, |n| n.get()))
        .clamp(1, files.len());
    let exe = std::env::current_exe().context("failed to locate the unrealizer executable")?;
    let total = files.len();
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let reports: Vec<Mutex<Option<PackageReport>>> =
        files.iter().map(|_| Mutex::new(None)).collect();

    eprintln!(
        "{} {} package(s) under {} with {jobs} worker(s)",
        if opts.check_only {
            "Checking"
        } else {
            "Converting"
        },
        total,
        source.display()
    );
    std::thread::scope(|scope| {
        for _ in 0..jobs {
            scope.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(file) = files.get(i) else { break };
                let report = process(&exe, source, file, &output, &known, &installed, opts);
                let n = done.fetch_add(1, Ordering::Relaxed) + 1;
                eprintln!(
                    "[{n:>width$}/{total}] {}",
                    progress_line(&report),
                    width = total.to_string().len()
                );
                *reports[i].lock().unwrap() = Some(report);
            });
        }
    });

    packages.extend(
        reports
            .into_iter()
            .map(|m| m.into_inner().unwrap().expect("every package is processed")),
    );
    finish_batch(source, &output, opts, started, jobs, packages)
}

fn finish_batch(
    source: &Path,
    output: &Path,
    opts: &BatchOptions,
    started: Instant,
    jobs: usize,
    mut packages: Vec<PackageReport>,
) -> anyhow::Result<()> {
    hash_outputs(output, &mut packages);
    let mut summary = Summary {
        packages: packages.len(),
        ..Summary::default()
    };
    for p in &packages {
        summary.files_written += p.outputs.len();
        match p.status {
            "converted" => summary.converted += 1,
            "partial" => summary.partial += 1,
            "failed" => summary.failed += 1,
            "unreadable" => summary.unreadable += 1,
            "nothing-to-convert" => summary.nothing_to_convert += 1,
            _ => summary.readable += 1,
        }
    }
    let report = BatchReport {
        tool_version: env!("CARGO_PKG_VERSION"),
        source: source.display().to_string(),
        output: output.display().to_string(),
        check_only: opts.check_only,
        asked: Asked::of(opts, jobs),
        seconds: (started.elapsed().as_secs_f64() * 10.0).round() / 10.0,
        summary,
        packages,
    };
    let report_path = output.join(REPORT_FILE);
    super::write_json_atomic(&report_path, &report)?;

    if opts.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print_summary(&report, &report_path);
    }
    Ok(())
}

fn has_archives(root: &Path) -> bool {
    if root.is_file() {
        return unrealizer_core::archive::vfs::is_archive(root);
    }
    let mut stack = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() && depth < 8 {
                stack.push((p, depth + 1));
            } else if unrealizer_core::archive::vfs::is_archive(&p) {
                return true;
            }
        }
    }
    false
}

/// `batch` over UE4/UE5 archives (`--game`, or a folder holding .pak/.utoc):
/// convert each mesh, texture and sound in process, mirroring package
/// paths under `output`.
fn run_archives(
    source: &Path,
    output: &Path,
    opts: &BatchOptions,
) -> anyhow::Result<Vec<PackageReport>> {
    let prev_ver = unrealizer_core::package::ue_version::default_version();
    let opened;
    let g = match super::ue45::game()? {
        Some(g) => g,
        None => {
            opened = unrealizer_core::archive::GameFiles::open(
                &[source.to_path_buf()],
                super::ue45::key()?,
            )
            .with_context(|| format!("failed to open the archives under {}", source.display()))?;
            warn_skipped_archives(&opened, std::io::stderr().lock())?;
            if prev_ver.is_none() && opened.detect_ut4() {
                unrealizer_core::package::ue_version::set_default(Some(
                    unrealizer_core::package::ue_version::UT4,
                ));
            }
            &opened
        }
    };
    let res = run_archives_inner(source, g, output, opts);
    unrealizer_core::package::ue_version::set_default(prev_ver);
    res
}

fn warn_skipped_archives(
    g: &unrealizer_core::archive::GameFiles,
    mut out: impl std::io::Write,
) -> std::io::Result<()> {
    for (path, reason) in &g.skipped {
        writeln!(out, "skipped {}: {reason}", path.display())?;
    }
    Ok(())
}

fn run_archives_inner(
    source: &Path,
    g: &unrealizer_core::archive::GameFiles,
    output: &Path,
    opts: &BatchOptions,
) -> anyhow::Result<Vec<PackageReport>> {
    // With `--game`, naming the archives themselves still means everything.
    let packages = if super::ue45::using_game() && !has_archives(source) {
        g.select_packages(&source.to_string_lossy())?
    } else {
        g.packages()
    };
    let mut used = HashSet::new();
    eprintln!(
        "{} {} package(s) in {} archive(s) under {}",
        if opts.check_only {
            "Checking"
        } else {
            "Converting"
        },
        packages.len(),
        g.archive_count(),
        source.display()
    );
    let total = packages.len();
    let mut reports = Vec::with_capacity(total);
    for (n, path) in packages.iter().enumerate() {
        let mut rep = PackageReport {
            path: path.to_string(),
            bytes: 0,
            sha256: None,
            status: "nothing-to-convert",
            engine: Some("UE4/UE5".into()),
            contents: None,
            missing_dependencies: Vec::new(),
            find_online: Default::default(),
            outputs: Vec::new(),
            output_sha256: Default::default(),
            problems: Vec::new(),
            notes: Vec::new(),
        };
        let loaded = match catch_unwind(AssertUnwindSafe(|| g.load_package(path))) {
            Ok(Ok(p)) => p,
            Ok(Err(e)) => {
                rep.status = "unreadable";
                rep.notes.push(e.to_string());
                reports.push(rep);
                continue;
            }
            Err(_) => {
                rep.status = "unreadable";
                rep.notes.push("the reader crashed on this package".into());
                reports.push(rep);
                continue;
            }
        };
        rep.bytes = loaded.data.len() as u64;
        if opts.check_only {
            rep.contents = Some(PackageContents::of(&loaded.package));
            rep.status = "readable";
        } else {
            let mut result = WorkerResult::default();
            let Some(safe_path) = unrealizer_core::archive::sanitize_archive_path(path) else {
                rep.status = "failed";
                rep.notes.push(format!("unsafe archive path `{path}`"));
                reports.push(rep);
                continue;
            };
            let stem = &safe_path[..safe_path.rfind('.').unwrap_or(safe_path.len())];
            let mut counts = [0; 3];
            for (index, export) in loaded.package.exports.iter().enumerate() {
                if export.object_name.starts_with("Default__") {
                    continue;
                }
                let class = export_class_name(&loaded.package, export);
                let kind = match class.as_str() {
                    "StaticMesh" | "SkeletalMesh" => 0,
                    "Texture2D" => 1,
                    "SoundWave" => 2,
                    _ => continue,
                };
                let name = &export.object_name;
                let base = if counts[kind] == 0 {
                    stem.to_owned()
                } else {
                    format!("{stem}_{}", safe_name(name))
                };
                counts[kind] += 1;
                item(&mut result, &format!("{class} {name}"), || {
                    use unrealizer_core::assets::ue45;
                    let pkg = &loaded.package;
                    let data = &loaded.data;
                    let bulk = loaded.bulk.as_deref();
                    let mut write = |path: &Path, bytes: &[u8]| -> anyhow::Result<()> {
                        std::fs::create_dir_all(path.parent().unwrap_or(output))?;
                        write_atomic(path, bytes)?;
                        rep.outputs
                            .push(path.strip_prefix(output)?.display().to_string());
                        Ok(())
                    };
                    match class.as_str() {
                        "Texture2D" => {
                            let t = loaded.read_texture(export)?;
                            let png = unique_output(&mut used, output, &base, ".png");
                            write(&png, &unrealizer_core::export::encode_texture_png(&t)?)
                        }
                        "SoundWave" => {
                            let sound = read_sound_export(pkg, index, data, bulk)?;
                            let ext = format!(".{}", sound.format.extension());
                            write(&unique_output(&mut used, output, &base, &ext), &sound.data)
                        }
                        _ => {
                            let mesh = if class == "SkeletalMesh" {
                                ue45::skeletal_mesh::read_skeletal_mesh(pkg, export, data, bulk)?
                            } else {
                                ue45::static_mesh::read_static_mesh(pkg, export, data, bulk)?
                            };
                            let resolved =
                                ue45::material::resolve_mesh_materials(&loaded, &mesh, &mut |p| {
                                    g.load_package(p)
                                });
                            rep.notes.extend(resolved.warnings.iter().cloned());
                            let bin = unique_output(&mut used, output, &base, ".bin");
                            let loss = write_archive_mesh(
                                &loaded.path,
                                mesh,
                                resolved,
                                &bin,
                                &mut used,
                                write,
                            )?;
                            rep.notes.extend(loss);
                            Ok(())
                        }
                    }
                });
            }
            finish_worker(&mut rep, Ok(result));
        }
        eprintln!(
            "[{:>width$}/{total}] {} {}",
            n + 1,
            rep.status,
            rep.path,
            width = total.to_string().len()
        );
        reports.push(rep);
    }
    Ok(reports)
}

fn write_archive_mesh(
    source: &str,
    mesh: unrealizer_core::ir::IrSkeletalMesh,
    resolved: unrealizer_core::assets::ue45::material::ResolvedMeshMaterials,
    bin: &Path,
    used: &mut HashSet<PathBuf>,
    mut write: impl FnMut(&Path, &[u8]) -> anyhow::Result<()>,
) -> anyhow::Result<Option<String>> {
    use unrealizer_core::export::{encode_texture_png, gltf};
    use unrealizer_core::ir::{closure::CharacterSource, CharacterClosure, IrCharacter};

    let dir = bin.parent().context("missing mesh folder")?;
    let bin_uri = bin
        .file_name()
        .context("missing mesh filename")?
        .to_string_lossy();
    let stem = gltf::sanitize_file_stem(bin_uri.strip_suffix(".bin").unwrap_or(&bin_uri), "mesh");
    let mut character = IrCharacter::new(mesh.name.clone());
    character.skeleton = mesh.skeleton.clone();
    character.mesh = mesh;
    let package = Path::new(source).file_stem().unwrap_or_default();
    let src = CharacterSource::Ue45Package {
        path: source.to_owned(),
        package_name: package.to_string_lossy().into_owned(),
        object_name: Some(character.name.clone()),
    };
    let mut closure = CharacterClosure::new(src, character);
    closure.materials = resolved.materials.into_iter().map(Some).collect();
    closure.textures = resolved.diffuse_textures;
    closure.normal_textures = resolved.normal_textures;
    closure.emissive_textures = resolved.emissive_textures;
    let maps = gltf::TextureFileAllocator::new().alloc_slot_maps(
        closure.materials.len(),
        &closure.textures,
        &closure.normal_textures,
        &closure.emissive_textures,
    );
    // Each mesh owns its texture folder. An archive may also contain loose pages there.
    let texture_dir = loop {
        let path = unique_output(used, dir, &stem, "_textures");
        if !maps
            .iter()
            .any(|(name, _)| used.contains(&output_key(&path.join(name))))
        {
            break path;
        }
    };
    let uri = texture_dir
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    let doc = if closure.character.skeleton.bones.is_empty() {
        gltf::export_mesh_with_materials(
            &closure.character.mesh,
            &closure.materials,
            &closure.textures,
            &closure.normal_textures,
            &closure.emissive_textures,
            &bin_uri,
            &uri,
        )?
    } else {
        gltf::export_closure(&closure, &bin_uri, &uri)?
    };
    for (name, texture) in maps {
        let path = texture_dir.join(name);
        used.insert(output_key(&path));
        write(&path, &encode_texture_png(texture)?)?;
    }
    write(bin, &doc.bin)?;
    write(&bin.with_extension("gltf"), doc.json.as_bytes())?;
    Ok(doc.stats.skin_loss_message())
}

/// Every package file under `root` (or `root` itself), sorted.
fn scan(root: &Path) -> anyhow::Result<Vec<PathBuf>> {
    if root.is_file() {
        return Ok(vec![root.to_path_buf()]);
    }
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if dir != root => {
                eprintln!(
                    "warning: skipping unreadable directory {}: {e}",
                    dir.display()
                );
                continue;
            }
            Err(e) => {
                return Err(e).with_context(|| format!("failed to read {}", dir.display()));
            }
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                stack.push(path);
            } else if diagnose::is_package_path(&path) || is_xact_path(&path) {
                found.push(path);
            }
        }
    }
    found.sort();
    Ok(found)
}

/// `Textures/Foo.utx.uz2` -> `foo`.
fn package_name(path: &Path) -> String {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    name.split('.').next().unwrap_or(name).to_ascii_lowercase()
}

/// Names of the package files directly in each of `dirs`.
fn package_names_in(dirs: &[PathBuf]) -> Vec<String> {
    dirs.iter()
        .filter_map(|d| std::fs::read_dir(d).ok())
        .flat_map(|entries| entries.flatten().map(|e| e.path()))
        .filter(|p| diagnose::is_package_path(p))
        .map(|p| package_name(&p))
        .collect()
}

fn relative(root: &Path, file: &Path) -> PathBuf {
    match file.strip_prefix(root) {
        Ok(rel) if !rel.as_os_str().is_empty() => rel.to_path_buf(),
        _ => PathBuf::from(file.file_name().unwrap_or_default()),
    }
}

fn process(
    exe: &Path,
    root: &Path,
    file: &Path,
    output: &Path,
    known: &[String],
    installed: &[(Game, Vec<String>)],
    opts: &BatchOptions,
) -> PackageReport {
    let rel = relative(root, file);
    let mut report = PackageReport {
        path: rel.display().to_string(),
        bytes: std::fs::metadata(file).map(|m| m.len()).unwrap_or(0),
        sha256: sha256_file(file),
        status: "unreadable",
        engine: None,
        contents: None,
        missing_dependencies: Vec::new(),
        find_online: Default::default(),
        outputs: Vec::new(),
        output_sha256: Default::default(),
        problems: Vec::new(),
        notes: Vec::new(),
    };

    let opened = catch_unwind(AssertUnwindSafe(|| {
        if is_xact_path(file) {
            let bytes = std::fs::read(file).map_err(unrealizer_core::error::ParseError::from);
            return bytes
                .and_then(|bytes| {
                    let bank = xact::WaveBank::parse(&bytes)?;
                    let contents = PackageContents {
                        sounds: xact_track_names(file, &bank)
                            .into_iter()
                            .filter_map(|names| names.into_iter().next())
                            .collect(),
                        ..PackageContents::default()
                    };
                    Ok((
                        contents,
                        Vec::new(),
                        format!("Xbox XACT v{}", bank.version),
                        None,
                    ))
                })
                .map_err(|error| Problem {
                    summary: "Couldn't read the XACT wave bank.".into(),
                    hint: None,
                    technical: Some(error.to_string()),
                });
        }
        diagnose::open_package(file).map(|(pkg, _)| {
            let contents = PackageContents::of(&pkg);
            let deps = if matches!(
                pkg.header.generation,
                EngineGeneration::Ue1 | EngineGeneration::Ue2 | EngineGeneration::Ue3
            ) {
                diagnose::dependencies(&pkg)
            } else {
                Vec::new()
            };
            let engine = format!(
                "{} v{}{}",
                pkg.header.generation,
                pkg.header.version,
                if pkg.header.licensee_version != 0 {
                    format!("/{}", pkg.header.licensee_version)
                } else {
                    String::new()
                }
            );
            let game = header_game(&pkg.header);
            (contents, deps, engine, game)
        })
    }));
    let (contents, deps, engine, game) = match opened {
        Ok(Ok(x)) => x,
        Ok(Err(problem)) => {
            // The way out (e.g. `unrealizer unpack` for a UMOD) goes in the
            // notes too, so the JSON says what to do without the console.
            let umod = file.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                ["umod", "ut4mod", "ut2mod"]
                    .iter()
                    .any(|u| e.eq_ignore_ascii_case(u))
            });
            if umod {
                report.notes.push(format!(
                    "UMOD installer: run `unrealizer unpack \"{}\" -o <dir>`, then batch that folder.",
                    file.display()
                ));
            } else if let Some(hint) = &problem.hint {
                report.notes.push(hint.clone());
            }
            report.problems.push(problem);
            return report;
        }
        Err(_) => {
            report.problems.push(crash_problem("reading this package"));
            return report;
        }
    };
    let own = package_name(file);
    let stock: &[String] = installed
        .iter()
        .find(|(g, _)| Some(*g) == game)
        .map_or(&[], |(_, names)| names);
    report.missing_dependencies = deps
        .into_iter()
        .filter(|d| {
            let d = d.to_ascii_lowercase();
            d != own && known.binary_search(&d).is_err() && stock.binary_search(&d).is_err()
        })
        .collect();
    if !report.missing_dependencies.is_empty() {
        report.find_online = report
            .missing_dependencies
            .iter()
            .map(|d| {
                (
                    d.clone(),
                    unrealizer_core::games::unreal_archive::package_url(game, d),
                )
            })
            .collect();
        report.notes.push(
            "Some packages this one needs weren't found; textures or meshes from them may be missing. Point --search at the game's folders to fix that, or get them from Unreal Archive (links under find_online)."
                .to_string(),
        );
    }
    report.engine = Some(engine);
    let convertible = has_convertible(&contents);
    if !opts.check_only && !convertible {
        skipped_content_notes(
            &mut report.notes,
            contents.music.len(),
            contents.procedural_textures,
        );
    }
    report.contents = Some(contents);

    if opts.check_only {
        report.status = "readable";
        return report;
    }
    if !convertible {
        report.status = "nothing-to-convert";
        return report;
    }

    let dest = output.join(&rel);
    let worker = run_worker(exe, file, &dest, &opts.search, opts.timeout);
    report.outputs = list_files(&dest)
        .into_iter()
        .filter_map(|p| p.strip_prefix(output).ok().map(|r| r.display().to_string()))
        .collect();
    finish_worker(&mut report, worker);
    report
}

fn finish_worker(report: &mut PackageReport, worker: Result<WorkerResult, Problem>) {
    match worker {
        Ok(result) => {
            report.notes.extend(result.notes);
            report
                .problems
                .extend(result.problems.into_iter().map(|p| Problem {
                    summary: p.summary,
                    hint: None,
                    technical: p.technical,
                }));
        }
        Err(problem) => report.problems.push(problem),
    }
    // Each failed item and why, in the notes as well as `problems`.
    for p in &report.problems {
        report.notes.push(match &p.technical {
            Some(why) => format!("{} Reason: {why}", p.summary),
            None => p.summary.clone(),
        });
    }
    report.status = match (report.outputs.is_empty(), report.problems.is_empty()) {
        (false, true) => "converted",
        (false, false) => "partial",
        (true, false) => "failed",
        // Everything in it was skipped as unsupported; the notes say why.
        (true, true) => "nothing-to-convert",
    };
}

fn has_convertible(c: &PackageContents) -> bool {
    !(c.maps.is_empty()
        && c.skeletal_meshes.is_empty()
        && c.vertex_meshes.is_empty()
        && c.static_meshes.is_empty()
        && c.textures.is_empty()
        && c.sounds.is_empty())
}

fn crash_problem(what: &str) -> Problem {
    Problem {
        summary: format!(
            "Unrealizer crashed while {what}. This is a bug in Unrealizer, not your file."
        ),
        hint: Some(
            "Open an issue on the Unrealizer repository with the game name and this report.".into(),
        ),
        technical: None,
    }
}

/// Run `batch-package` on one file in a child process, with a time limit.
fn run_worker(
    exe: &Path,
    file: &Path,
    dest: &Path,
    search: &[PathBuf],
    timeout: Duration,
) -> Result<WorkerResult, Problem> {
    let mut cmd = Command::new(exe);
    cmd.arg("batch-package").arg(file).arg("-o").arg(dest);
    for dir in search {
        cmd.arg("--search").arg(dir);
    }
    if let Some(ue) = unrealizer_core::package::ue_version::default_version() {
        cmd.env("UNREALIZER_UE_VERSION", ue.to_string());
    }
    if let Some(usmap) = unrealizer_core::assets::ue45::usmap::default_path() {
        cmd.env("UNREALIZER_USMAP", usmap);
    }
    cmd.env("RUST_BACKTRACE", "0")
        .env("RUST_LIB_BACKTRACE", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| Problem {
        summary: "Couldn't start a converter process.".into(),
        hint: None,
        technical: Some(e.to_string()),
    })?;
    let drain = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut text = String::new();
            if let Some(mut pipe) = pipe {
                let mut bytes = Vec::new();
                let _ = pipe.read_to_end(&mut bytes);
                text = String::from_utf8_lossy(&bytes).into_owned();
            }
            text
        })
    };
    let stdout = drain(
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let stderr = drain(
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );

    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if started.elapsed() >= timeout => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => break None,
        }
    };
    let stdout = stdout.join().unwrap_or_default();
    let stderr = stderr.join().unwrap_or_default();

    let Some(status) = status else {
        return Err(Problem {
            summary: format!(
                "Converting this package took longer than {} seconds, so it was stopped.",
                timeout.as_secs()
            ),
            hint: Some(
                "Re-run with a larger --timeout, or report the file if it never finishes.".into(),
            ),
            technical: None,
        });
    };
    if let Some(result) = stdout
        .lines()
        .rev()
        .find(|l| l.starts_with('{'))
        .and_then(|l| serde_json::from_str::<WorkerResult>(l).ok())
    {
        return Ok(result);
    }
    let technical = error_text(&stderr);
    if status.success() {
        Ok(WorkerResult::default())
    } else if stderr.contains("panicked") || status.code().is_none() {
        Err(Problem {
            technical,
            ..crash_problem("converting this package")
        })
    } else {
        Err(Problem {
            summary: "Converting this package failed.".into(),
            hint: None,
            technical,
        })
    }
}

/// The useful part of a child's stderr: the error and its causes, or the
/// panic message, on one line.
fn error_text(stderr: &str) -> Option<String> {
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|l| {
            !l.is_empty()
                && *l != "Caused by:"
                && !l.starts_with("note: ")
                && !l.starts_with("Stack backtrace")
        })
        .collect();
    let start = lines
        .iter()
        .position(|l| l.starts_with("Error: ") || l.contains("panicked"))
        .unwrap_or(0);
    let text = lines[start..].join(" / ");
    (!text.is_empty()).then(|| {
        text.trim_start_matches("Error: ")
            .chars()
            .take(1000)
            .collect()
    })
}

fn list_files(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

fn progress_line(r: &PackageReport) -> String {
    let detail = match r.status {
        "unreadable" => r
            .problems
            .first()
            .map_or(String::new(), |p| p.summary.clone()),
        "converted" => format!("{} file(s)", r.outputs.len()),
        "partial" => format!(
            "{} file(s), {} problem(s)",
            r.outputs.len(),
            r.problems.len()
        ),
        "failed" => r
            .problems
            .first()
            .map_or(String::new(), |p| p.summary.clone()),
        _ => r
            .contents
            .as_ref()
            .map_or(String::new(), PackageContents::describe),
    };
    format!("{}: {} ({detail})", r.path, r.status)
}

fn print_summary(report: &BatchReport, report_path: &Path) {
    let s = &report.summary;
    println!();
    if report.check_only {
        println!(
            "Checked {} package(s) in {}s: {} readable, {} unreadable.",
            s.packages,
            report.seconds,
            s.readable + s.nothing_to_convert,
            s.unreadable
        );
    } else {
        println!(
            "Converted {} package(s) in {}s: {} fully, {} partly, {} failed, {} unreadable, {} with nothing to convert. {} file(s) written.",
            s.packages, report.seconds, s.converted, s.partial, s.failed, s.unreadable, s.nothing_to_convert, s.files_written
        );
    }
    let troubled: Vec<&PackageReport> = report
        .packages
        .iter()
        .filter(|p| !p.problems.is_empty())
        .collect();
    if !troubled.is_empty() {
        println!("\nFiles with problems:");
        for p in troubled.iter().take(50) {
            println!("  {} ({})", p.path, p.status);
            for problem in p.problems.iter().take(3) {
                println!("    - {}", problem.summary);
                if let Some(hint) = &problem.hint {
                    println!("      What to do: {hint}");
                } else if let Some(why) = &problem.technical {
                    let why: String = why.chars().take(160).collect();
                    println!("      Why: {why}");
                }
            }
            if p.problems.len() > 3 {
                println!("    - ...and {} more", p.problems.len() - 3);
            }
        }
        if troubled.len() > 50 {
            println!("  ...and {} more; see the report.", troubled.len() - 50);
        }
    }
    println!("\nFull report: {}", report_path.display());
}

// ---------------------------------------------------------------------------
// `batch-package`: the per-package worker (run as a child process).
// ---------------------------------------------------------------------------

pub(super) struct TempBatchDir(PathBuf);

impl TempBatchDir {
    pub(super) fn new() -> anyhow::Result<Self> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        for _ in 0..16 {
            let dir = std::env::temp_dir().join(format!(
                "unrealizer-batch-{}-{ts}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            match std::fs::create_dir(&dir) {
                Ok(()) => return Ok(Self(dir)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
        anyhow::bail!("could not create unique temporary batch directory")
    }

    pub(super) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempBatchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Convert everything convertible in one package into `output`, then print a
/// one-line [`WorkerResult`] JSON. Per-item failures are recorded, not fatal.
pub fn run_package(source: &Path, output: &Path, search: &[PathBuf]) -> anyhow::Result<()> {
    if is_xact_path(source) {
        let mut result = WorkerResult::default();
        item(&mut result, "XACT wave bank", || {
            export_xact(source, None, &output.join("sounds"), true)
        });
        println!("{}", serde_json::to_string(&result)?);
        return Ok(());
    }
    // This worker converts every mesh of one package and then exits: let
    // them share the skin packages and textures they all look up.
    unrealizer_core::convert::map::share_search_results();
    super::use_one_thread();
    let (pkg, raw) = diagnose::open_package(source).map_err(|p| anyhow::anyhow!("{p}"))?;
    let contents = PackageContents::of(&pkg);
    let mut result = WorkerResult::default();

    // The convert commands read the file again from disk, so a .uz2 gets a
    // decompressed copy in a RAII temp directory cleaned up on exit/error.
    let _temp_guard;
    let decompressed = if unrealizer_core::compression::uz2::is_uz2_path(source) {
        let raw_stem = source
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("package");
        let name = safe_name(raw_stem);
        let temp_dir = TempBatchDir::new()?;
        let path = temp_dir.path().join(name);
        _temp_guard = Some(temp_dir);
        std::fs::write(&path, &raw)?;
        Some(path)
    } else {
        _temp_guard = None;
        None
    };
    let src = decompressed.as_deref().unwrap_or(source);
    // A decompressed copy sits in a temp folder: keep the original file's
    // own and sibling game folders in the search.
    let mut search = search.to_vec();
    if decompressed.is_some() {
        search.extend(default_search_dirs(source, &[]));
    }
    let search = &search[..];

    let is_ue45 = matches!(
        pkg.header.generation,
        EngineGeneration::Ue4 | EngineGeneration::Ue5
    );
    if !contents.maps.is_empty() {
        // A map pulls in its own textures and meshes.
        item(&mut result, "the map", || {
            if is_ue45 {
                super::ue45::convert_map(src, &output.join("map"))
            } else {
                super::convert_map::run(src, &output.join("map"), None, search, false)
            }
        });
    } else {
        convert_items(&pkg, &raw, src, output, search, &mut result);
    }
    skipped_content_notes(&mut result.notes, contents.music.len(), 0);

    println!("{}", serde_json::to_string(&result)?);
    Ok(())
}

fn output_key(path: &Path) -> PathBuf {
    PathBuf::from(path.to_string_lossy().to_lowercase())
}

/// Reserve names after sanitization, including suffixes other exports already use.
fn unique_output(used: &mut HashSet<PathBuf>, dir: &Path, stem: &str, suffix: &str) -> PathBuf {
    let mut file = format!("{stem}{suffix}");
    let mut n = 1;
    while !used.insert(output_key(&dir.join(&file))) {
        file = format!("{stem}_{n}{suffix}");
        n += 1;
    }
    dir.join(file)
}

fn convert_items(
    pkg: &Package,
    raw: &[u8],
    src: &Path,
    output: &Path,
    search: &[PathBuf],
    result: &mut WorkerResult,
) {
    let generation = pkg.header.generation;
    let is_ue45 = matches!(generation, EngineGeneration::Ue4 | EngineGeneration::Ue5);
    let mesh_capable = matches!(
        generation,
        EngineGeneration::Ue1
            | EngineGeneration::Ue2
            | EngineGeneration::Ue3
            | EngineGeneration::Ue4
            | EngineGeneration::Ue5
    );
    let payload = |ext: &str| {
        is_ue45
            .then(|| std::fs::read(src.with_extension(ext)).ok())
            .flatten()
    };
    let (bulk, optional) = (payload("ubulk"), payload("uptnl"));
    let mut used = HashSet::new();
    let mut mesh_pictures = HashMap::new();
    let mut mesh_names = HashSet::new();
    let mut procedural = 0usize;
    let mut cubemaps = 0usize;
    // Shared by every static mesh, so each texture package loads once.
    let mut package_search: Option<PackageSearch> = None;
    // Exports are addressed by index: a package may hold a Palette and a
    // Texture with the same name.
    for (index, kind) in export_kinds(pkg) {
        let export = &pkg.exports[index];
        let name = export.object_name.as_str();
        let file = safe_name(name);
        let by_name = match kind {
            ExportKind::SkeletalMesh | ExportKind::VertexMesh => true,
            ExportKind::StaticMesh => is_ue45,
            _ => false,
        };
        if by_name && !mesh_names.insert(name.to_ascii_lowercase()) {
            result.notes.push(format!(
                "Multiple meshes are named {name}. The mesh reader selects by name, so separate outputs may contain the same mesh."
            ));
        }
        match kind {
            ExportKind::SkeletalMesh | ExportKind::VertexMesh if !mesh_capable => {
                result.notes.push(format!(
                    "Mesh {name} skipped: {generation} meshes aren't supported yet."
                ));
            }
            ExportKind::SkeletalMesh | ExportKind::VertexMesh => {
                let dest = unique_output(&mut used, &output.join("meshes"), &file, "");
                item(result, &format!("mesh {name}"), || {
                    super::convert::run(
                        src,
                        Some(name),
                        "gltf",
                        &dest,
                        None,
                        &[],
                        search,
                        &[],
                        &super::convert::BakeSkeletalOptions::default(),
                        false,
                    )
                });
            }
            ExportKind::StaticMesh
                if !matches!(
                    generation,
                    EngineGeneration::Ue2
                        | EngineGeneration::Ue3
                        | EngineGeneration::Ue4
                        | EngineGeneration::Ue5
                ) =>
            {
                result.notes.push(format!(
                    "Static mesh {name} skipped: {generation} static meshes aren't supported yet."
                ));
            }
            ExportKind::StaticMesh if is_ue45 => {
                item(result, &format!("static mesh {name}"), || {
                    super::ue45::export_textured_gltf_with_search(
                        src,
                        Some(name),
                        &[],
                        search,
                        &unique_output(&mut used, &output.join("static-meshes"), &file, ""),
                        false,
                        super::convert::Outputs::new(src, None)?,
                    )
                })
            }
            ExportKind::StaticMesh => item(result, &format!("static mesh {name}"), || {
                // Same closure as `convert --asset <Mesh> --to gltf`: slot
                // materials and textures resolved through the search folders.
                let search = package_search
                    .get_or_insert_with(|| PackageSearch::new(default_search_dirs(src, search)));
                // This writer derives both filenames from the original mesh name.
                let mut dir = output.join("static-meshes");
                let stem = super::convert::sanitize_output_stem(name);
                if !used.insert(dir.join(stem.to_lowercase())) {
                    dir.push(format!("duplicate-{index}"));
                }
                super::convert::write_gltf_static_mesh(
                    src,
                    pkg,
                    raw,
                    index,
                    &dir,
                    search,
                    &mut mesh_pictures,
                )?;
                Ok(())
            }),
            // A UE2 `Cubemap` / UE3 `TextureCube` without pixels of its own
            // only points at six face textures, which export by themselves.
            ExportKind::Texture
                if matches!(
                    export_class_name(pkg, export).as_str(),
                    "Cubemap" | "TextureCube"
                ) && !is_ue45
                    && unrealizer_core::assets::read_texture(raw, pkg, index).is_err() =>
            {
                cubemaps += 1;
            }
            ExportKind::Texture => item(result, &format!("texture {name}"), || {
                let texture = if is_ue45 {
                    unrealizer_core::assets::ue45::texture::read_texture_with_optional(
                        pkg,
                        export,
                        raw,
                        bulk.as_deref(),
                        optional.as_deref(),
                    )?
                } else {
                    unrealizer_core::assets::read_texture(raw, pkg, index)?
                };
                let png = unrealizer_core::export::encode_texture_png(&texture)?;
                let dir = output.join("textures");
                std::fs::create_dir_all(&dir)?;
                write_atomic(&unique_output(&mut used, &dir, &file, ".png"), &png)?;
                Ok(())
            }),
            ExportKind::Sound => item(result, &format!("sound {name}"), || {
                let sound = read_sound_export(pkg, index, raw, bulk.as_deref())?;
                let dir = output.join("sounds");
                std::fs::create_dir_all(&dir)?;
                let ext = sound.format.extension();
                write_atomic(
                    &unique_output(&mut used, &dir, &file, &format!(".{ext}")),
                    &sound.data,
                )?;
                Ok(())
            }),
            ExportKind::ProceduralTexture => procedural += 1,
            _ => {}
        }
    }
    if cubemaps > 0 {
        result.notes.push(format!(
            "{cubemaps} cubemap(s) skipped: a cubemap only points at its six face textures, which are exported on their own."
        ));
    }
    skipped_content_notes(&mut result.notes, 0, procedural);
}

fn skipped_content_notes(notes: &mut Vec<String>, music: usize, procedural: usize) {
    if music > 0 {
        notes.push(format!(
            "{music} music track(s) skipped: music export isn't supported yet."
        ));
    }
    if procedural > 0 {
        notes.push(format!(
            "{procedural} procedural texture(s) (fire, water, ice...) skipped: the game generates them while it runs."
        ));
    }
}

fn is_saved_empty_error(e: &anyhow::Error) -> bool {
    e.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<unrealizer_core::ParseError>(),
            Some(unrealizer_core::ParseError::EmptyAsset(_))
        )
    })
}

/// Run one conversion; record a failure or a panic as a problem.
fn item(result: &mut WorkerResult, what: &str, f: impl FnOnce() -> anyhow::Result<()>) {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(())) => {}
        // The package itself holds an empty asset (e.g. a StaticMesh saved
        // with no triangles or a stripped UE4 SoundWave stub): nothing to
        // convert, so record a note, not a problem.
        Ok(Err(e)) if is_saved_empty_error(&e) => result.notes.push(format!(
            "{what} is saved empty in the package (nothing to convert)."
        )),
        Ok(Err(e)) => result.problems.push(WorkerProblem {
            summary: format!("Couldn't convert {what}."),
            technical: Some(format!("{e:#}")),
        }),
        Err(panic) => {
            let message = panic
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()));
            result.problems.push(WorkerProblem {
                summary: format!("Unrealizer crashed while converting {what}. This is a bug in Unrealizer, not your file."),
                technical: message,
            });
        }
    }
}

/// Export names are normally filesystem-safe; replace anything that isn't.
fn safe_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '_' | '-' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let cleaned = unrealizer_core::export::gltf::windows_safe_stem(&cleaned);
    if cleaned.is_empty() {
        "unnamed".into()
    } else {
        cleaned
    }
}

/// A small stored v2 pak. None points past EOF to simulate an unreadable entry.
#[cfg(test)]
pub(super) fn test_pak(files: &[(&str, Option<&[u8]>)]) -> (TempBatchDir, PathBuf) {
    let dir = TempBatchDir::new().unwrap();
    let pak = dir.path().join("test.pak");
    let mut bytes = Vec::new();
    let mut index = vec![0; 4];
    index.extend((files.len() as u32).to_le_bytes());
    for &(name, data) in files {
        let offset = if data.is_some() {
            bytes.len() as u64
        } else {
            u64::MAX
        };
        let data = data.unwrap_or(b"missing");
        let mut header = offset.to_le_bytes().to_vec();
        header.extend((data.len() as u64).to_le_bytes().repeat(2));
        header.extend([0; 24]);
        index.extend((name.len() as u32 + 1).to_le_bytes());
        index.extend(name.as_bytes());
        index.push(0);
        index.extend(&header);
        bytes.extend(header);
        bytes.extend(data);
    }
    let offset = bytes.len() as u64;
    bytes.extend(&index);
    bytes.extend(unrealizer_core::archive::pak::PAK_MAGIC.to_le_bytes());
    bytes.extend(2u32.to_le_bytes());
    bytes.extend(offset.to_le_bytes());
    bytes.extend((index.len() as u64).to_le_bytes());
    bytes.extend([0; 20]);
    std::fs::write(&pak, bytes).unwrap();
    (dir, pak)
}

#[cfg(test)]
mod tests {
    use super::*;

    use unrealizer_core::convert::write::{
        ue45::{materialize_texture, write_package},
        ConvertedPackage,
    };
    use unrealizer_core::ir::{IrTexture, IrTextureMip};

    fn batch_report(source: &Path, output: &Path, check_only: bool) -> serde_json::Value {
        let opts = BatchOptions {
            check_only,
            search: Vec::new(),
            jobs: Some(1),
            timeout: Duration::from_secs(600),
            json: false,
        };
        run(source, output, &opts).unwrap();
        serde_json::from_slice(&std::fs::read(output.join("batch-report.json")).unwrap()).unwrap()
    }

    fn pixel(name: &str, red: u8) -> IrTexture {
        let mut t = IrTexture::new(name);
        t.push_mip(IrTextureMip::new(1, 1, vec![red, 0, 0, 255]).unwrap())
            .unwrap();
        t
    }

    fn pages(names: &[&str]) -> Vec<u8> {
        let mut pkg = ConvertedPackage::default();
        for (i, name) in names.iter().enumerate() {
            let mut t = materialize_texture("src.utx", &pixel(name, i as u8)).unwrap();
            pkg.add_export(t.export_entries.remove(0));
        }
        write_package(&pkg).unwrap()
    }

    #[test]
    fn archive_pages_do_not_overwrite_other_packages() {
        let (dir, pak) = test_pak(&[
            ("Font.uasset", Some(&pages(&["Cover", "Small"]))),
            ("Font_Small.uasset", Some(&pages(&["Other"]))),
        ]);
        let out = dir.path().join("out");
        let report = batch_report(&pak, &out, false);
        assert_eq!(report["summary"]["files_written"], 3);
        for (i, file, red) in [(0usize, "Font_Small.png", 1), (1, "Font_Small_1.png", 0)] {
            let path = out.join(file);
            assert_eq!(
                std::fs::read(&path).unwrap(),
                unrealizer_core::export::encode_texture_png(&pixel("page", red)).unwrap()
            );
            assert_eq!(
                report["packages"][i]["output_sha256"][file],
                sha256_file(&path).unwrap()
            );
        }
    }

    // Retarget a UE4.27 class import's ObjectName to an existing name.
    fn set_import_name(data: &mut [u8], import: usize, name: &str) {
        let parsed = Package::parse(data).unwrap();
        let index = parsed.names.iter().position(|n| n.name == name).unwrap();
        let offset = parsed.header.import_offset as usize + import * 28 + 20;
        data[offset..offset + 4].copy_from_slice(&(index as i32).to_le_bytes());
    }

    #[test]
    fn archive_exports_both_sounds_and_texture() {
        use unrealizer_core::convert::write::ExportEntry;
        let mut pkg = materialize_texture("src.utx", &pixel("Cover", 0)).unwrap();
        let wav = unrealizer_core::codecs::audio::write_pcm_wav(1, 22050, 16, &[0, 0]);
        for name in ["SoundWave", "Second"] {
            pkg.add_export(ExportEntry {
                class_name: "Material".into(),
                object_name: name.into(),
                path_name: name.into(),
                serialized_bytes: wav.clone(),
            });
        }
        let mut data = write_package(&pkg).unwrap();
        set_import_name(&mut data, 2, "SoundWave");
        let (dir, pak) = test_pak(&[("Mixed.uasset", Some(&data))]);
        let out = dir.path().join("out");
        let report = batch_report(&pak, &out, false);
        assert_eq!(report["summary"]["files_written"], 3);
        assert!(out.join("Mixed.png").is_file());
        for file in ["Mixed.wav", "Mixed_Second.wav"] {
            assert_eq!(std::fs::read(out.join(file)).unwrap(), wav);
        }
    }

    #[test]
    fn archive_keeps_pages_around_a_failure() {
        let (dir, pak) = test_pak(&[("Font.uasset", Some(&pages(&["Cover", "Bad", "Last"])))]);
        let out = dir.path().join("out");
        std::fs::create_dir_all(out.join("Font_Bad.png")).unwrap();
        let report = batch_report(&pak, &out, false);
        assert_eq!(report["summary"]["partial"], 1);
        let pkg = &report["packages"][0];
        assert_eq!(
            pkg["outputs"],
            serde_json::json!(["Font.png", "Font_Last.png"])
        );
        assert_eq!(pkg["problems"].as_array().unwrap().len(), 1);
        assert!(pkg["problems"][0]["summary"]
            .as_str()
            .unwrap()
            .contains("Bad"));
    }

    #[test]
    fn archive_uses_numeric_page_pixels() {
        let (dir, pak) = test_pak(&[("Font.uasset", Some(&pages(&["Cover", "0"])))]);
        let out = dir.path().join("out");
        batch_report(&pak, &out, false);
        for (path, red) in [("Font.png", 0), ("Font_0.png", 1)] {
            assert_eq!(
                std::fs::read(out.join(path)).unwrap(),
                unrealizer_core::export::encode_texture_png(&pixel("page", red)).unwrap()
            );
        }
    }

    #[test]
    fn archive_check_lists_contents() {
        let (dir, pak) = test_pak(&[("Font.uasset", Some(&pages(&["Cover", "Small"])))]);
        let out = dir.path().join("out");
        let report = batch_report(&pak, &out, true);
        assert_eq!(
            report["packages"][0]["contents"]["textures"],
            serde_json::json!(["Cover", "Small"])
        );
        assert!(!out.join("Font.png").exists());
    }

    fn triangle_files(
        skinned: bool,
    ) -> (std::collections::BTreeMap<PathBuf, Vec<u8>>, Option<String>) {
        use unrealizer_core::assets::ue45::material::ResolvedMeshMaterials;
        use unrealizer_core::ir::{
            material::IrMaterial, IrBone, IrInfluence, IrMeshMaterial, IrMeshSection,
            IrSkeletalMesh, IrVertex,
        };
        let mut mesh = IrSkeletalMesh::new("Tri");
        for pos in [[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]] {
            mesh.vertices.push(IrVertex::new(pos, [0.; 2]));
        }
        if skinned {
            for bone in 0..5 {
                mesh.skeleton
                    .add_bone(IrBone::new(format!("Joint{bone}"), -1));
                mesh.vertices[0]
                    .influences
                    .push(IrInfluence { bone, weight: 0.2 });
            }
        }
        mesh.indices = vec![0, 1, 2];
        mesh.materials.push(IrMeshMaterial::default());
        mesh.sections.push(IrMeshSection {
            material_index: 0,
            first_index: 0,
            index_count: 3,
        });
        let resolved = ResolvedMeshMaterials {
            materials: vec![IrMaterial::new("Wall")],
            diffuse_textures: vec![Some(pixel("Brick", 127))],
            ..Default::default()
        };
        let mut files = std::collections::BTreeMap::new();
        let loss = write_archive_mesh(
            "Tri.uasset",
            mesh,
            resolved,
            Path::new("Out/Tri.bin"),
            &mut HashSet::new(),
            |path, bytes| {
                files.insert(path.to_owned(), bytes.to_vec());
                Ok(())
            },
        )
        .unwrap();
        (files, loss)
    }

    #[test]
    fn archive_mesh_references_written_texture() {
        let (files, _) = triangle_files(false);
        let doc: serde_json::Value =
            serde_json::from_slice(&files[Path::new("Out/Tri.gltf")]).unwrap();
        assert_eq!(
            doc["materials"][0]["pbrMetallicRoughness"]["baseColorTexture"]["index"],
            0
        );
        let png = Path::new("Out").join(doc["images"][0]["uri"].as_str().unwrap());
        assert_eq!(
            files[&png],
            unrealizer_core::export::encode_texture_png(&pixel("Brick", 127)).unwrap()
        );
    }

    #[test]
    fn archive_mesh_records_bin() {
        let (files, loss) = triangle_files(false);
        assert!(loss.is_none());
        let doc: serde_json::Value =
            serde_json::from_slice(&files[Path::new("Out/Tri.gltf")]).unwrap();
        assert_eq!(doc["buffers"][0]["uri"], "Tri.bin");
        assert!(!files[Path::new("Out/Tri.bin")].is_empty());
    }

    #[test]
    fn archive_mesh_reports_discarded_joint_weights() {
        let (_, loss) = triangle_files(true);
        let loss = loss.unwrap();
        assert!(loss.contains("1 of 3 vertices"));
        assert!(loss.contains("20.0000%"));
    }

    #[test]
    fn single_file_check_finds_neighbor() {
        use unrealizer_core::convert::write::uax::{write_uax, UaxTarget};
        let dir = TempBatchDir::new().unwrap();
        let src = dir.path().join("Example.uax");
        let mut data = write_uax(UaxTarget::Ut99, None, &[]).unwrap();
        let pos = data.windows(6).position(|w| w == b"Engine").unwrap();
        data[pos..pos + 6].copy_from_slice(b"QzSide");
        std::fs::write(&src, data).unwrap();
        let out = dir.path().join("out");
        let absent = batch_report(&src, &out, true);
        assert!(absent["packages"][0]["find_online"]["QzSide"].is_string());
        std::fs::write(dir.path().join("QzSide.u"), pages(&["Other"])).unwrap();
        let present = batch_report(&src, &out, true);
        assert!(present["packages"][0]["find_online"]["QzSide"].is_null());
    }

    #[test]
    fn skipped_only_package_explains_music() {
        use unrealizer_core::convert::write::uax::{write_uax, UaxSound, UaxTarget};
        let dir = TempBatchDir::new().unwrap();
        let src = dir.path().join("Test.umx");
        let wav = unrealizer_core::codecs::audio::write_pcm_wav(1, 22050, 16, &[0, 0]);
        let mut data = write_uax(
            UaxTarget::Ut99,
            None,
            &[UaxSound {
                name: "Track",
                wav: &wav,
            }],
        )
        .unwrap();
        let pos = data.windows(5).position(|w| w == b"Sound").unwrap();
        data[pos..pos + 5].copy_from_slice(b"Music");
        std::fs::write(&src, data).unwrap();
        let report = batch_report(&src, &dir.path().join("out"), false);
        let pkg = &report["packages"][0];
        assert_eq!(pkg["status"], "nothing-to-convert");
        assert!(pkg["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n.as_str().unwrap().contains("1 music track")));
    }

    #[test]
    fn skipped_only_package_explains_procedural_textures() {
        let dir = TempBatchDir::new().unwrap();
        let src = dir.path().join("Test.uasset");
        let mut data = pages(&["FireTexture", "Steam"]);
        set_import_name(&mut data, 0, "FireTexture");
        std::fs::write(&src, data).unwrap();
        let report = batch_report(&src, &dir.path().join("out"), false);
        let pkg = &report["packages"][0];
        assert_eq!(pkg["status"], "nothing-to-convert");
        assert!(pkg["notes"][0]
            .as_str()
            .unwrap()
            .contains("2 procedural texture"));
    }

    #[test]
    fn checks_loose_and_archived_packages_together() {
        let (dir, _) = test_pak(&[("Packed.uasset", Some(&pages(&["A"])))]);
        std::fs::write(dir.path().join("Loose.uasset"), pages(&["B"])).unwrap();
        let report = batch_report(dir.path(), &dir.path().join("out"), true);
        assert_eq!(report["summary"]["readable"], 2);
        assert_eq!(report["packages"][0]["path"], "Packed.uasset");
        assert_eq!(report["packages"][1]["path"], "Loose.uasset");
    }

    #[test]
    fn warns_about_skipped_archives() {
        let (dir, _) = test_pak(&[("ok.txt", Some(b"x"))]);
        std::fs::write(dir.path().join("bad.pak"), b"broken").unwrap();
        let game =
            unrealizer_core::archive::GameFiles::open(&[dir.path().to_owned()], None).unwrap();
        let mut out = Vec::new();
        warn_skipped_archives(&game, &mut out).unwrap();
        let warning = String::from_utf8(out).unwrap();
        assert!(warning.contains("bad.pak"));
        assert!(warning.contains(&game.skipped[0].1));
    }

    #[test]
    fn package_name_strips_every_extension() {
        assert_eq!(package_name(Path::new("a/Textures/Foo.utx.uz2")), "foo");
        assert_eq!(package_name(Path::new("Bar.u")), "bar");
    }

    #[test]
    fn error_text_keeps_error_and_causes() {
        let stderr = "Error: failed to load mesh closure\n\nCaused by:\n    bad bone count\n";
        assert_eq!(
            error_text(stderr).unwrap(),
            "failed to load mesh closure / bad bone count"
        );
    }

    #[test]
    fn saved_empty_assets_are_notes_not_problems() {
        assert!(is_saved_empty_error(&anyhow::Error::new(
            unrealizer_core::ParseError::EmptyAsset(
                "empty static mesh: UE2 StaticMesh Empty (saved empty, nothing to convert)".into()
            )
        )));
        assert!(is_saved_empty_error(&anyhow::Error::new(
            unrealizer_core::ParseError::EmptyAsset(
                "SoundWave contains no inline or .ubulk audio payload (saved empty)".into()
            )
        )));
        // A plain error whose message happens to mention "saved empty" (e.g. a path) must NOT match.
        assert!(!is_saved_empty_error(&anyhow::anyhow!(
            "missing /tmp/saved empty/foo.uasset"
        )));

        let mut result = WorkerResult::default();
        item(&mut result, "static mesh Empty", || {
            Err(unrealizer_core::ParseError::EmptyAsset(
                "empty static mesh: UE2 StaticMesh Empty (saved empty, nothing to convert)".into(),
            )
            .into())
        });
        item(&mut result, "sound EmptyWave", || {
            Err(unrealizer_core::ParseError::EmptyAsset(
                "SoundWave contains no inline or .ubulk audio payload (saved empty)".into(),
            )
            .into())
        });
        item(&mut result, "static mesh Broken", || {
            anyhow::bail!("bad layout")
        });
        assert_eq!(result.notes.len(), 2, "{:?}", result.notes);
        assert!(result.notes[0].contains("static mesh Empty"));
        assert!(result.notes[1].contains("sound EmptyWave"));
        assert_eq!(result.problems.len(), 1);
        assert_eq!(
            result.problems[0].summary,
            "Couldn't convert static mesh Broken."
        );
    }

    #[test]
    fn batch_names_reserve_suffixes_per_directory_and_extension() {
        let mut used = HashSet::new();
        let sounds = Path::new("sounds");
        for (name, expected) in [
            ("Wind", "Wind.wav"),
            ("Wind_1", "Wind_1.wav"),
            ("Wind", "Wind_2.wav"),
            ("wind", "wind_3.wav"),
        ] {
            assert_eq!(
                unique_output(&mut used, sounds, name, ".wav"),
                sounds.join(expected)
            );
        }
        assert_eq!(
            unique_output(&mut used, sounds, "Wind", ".ogg"),
            sounds.join("Wind.ogg")
        );
        for dir in ["meshes", "static-meshes"] {
            let dir = Path::new(dir);
            assert_eq!(unique_output(&mut used, dir, "Tree", ""), dir.join("Tree"));
        }
        let textures = Path::new("textures");
        for (name, expected) in [("A/B", "A_B.png"), ("A:B", "A_B_1.png")] {
            assert_eq!(
                unique_output(&mut used, textures, &safe_name(name), ".png"),
                textures.join(expected)
            );
        }
    }

    #[test]
    fn safe_name_blocks_path_tricks() {
        assert_eq!(safe_name("../evil"), ".._evil");
        assert_eq!(safe_name(".."), "unnamed");
        assert_eq!(safe_name(""), "unnamed");
        assert_eq!(safe_name("nul"), "_nul");
        assert_eq!(safe_name("Rock.."), "Rock");
    }

    #[cfg(unix)]
    #[test]
    fn scan_skips_unreadable_subdirectory() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempBatchDir::new().unwrap();
        let locked = tmp.path().join("Logs");
        let good = tmp.path().join("Textures");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::create_dir_all(&good).unwrap();
        let good_pkg = good.join("Test.utx");
        std::fs::write(&good_pkg, b"").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read_dir(&locked).is_ok() {
            // Root or CAP_DAC_OVERRIDE bypasses mode 0000; skip meaningfully.
            let _ = std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755));
            return;
        }

        let scanned = scan(tmp.path());
        let _ = std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755));
        assert_eq!(scanned.unwrap(), vec![good_pkg]);
    }
}
