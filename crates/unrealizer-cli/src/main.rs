// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
use std::path::PathBuf;

use clap::{Parser, Subcommand};

mod commands;

#[derive(Parser)]
#[command(
    name = "unrealizer",
    version,
    about = "Universal Unreal Engine asset conversion tool",
    long_about = "Converts characters, weapons, maps, textures and sounds from Unreal, UT99, Unreal II, UT2004, \
Unreal Championship 1-2, UT3, UT4 and UE5.\n\nNew here? Start with:  unrealizer scan <any game file or folder>"
)]
struct Cli {
    /// Emit structured JSON to stdout instead of human-oriented text.
    #[arg(long, global = true, hide = true)]
    json: bool,

    /// Engine release for cooked UE4/UE5 files saved without version info
    /// (e.g. 4.15 for UT4, 4.27, 5.1). Also UNREALIZER_UE_VERSION.
    #[arg(long = "ue", global = true, value_name = "X.Y")]
    ue_version: Option<String>,

    /// .usmap mappings for cooked UE5 (and late UE4) games whose properties
    /// are unversioned. Also UNREALIZER_USMAP.
    #[arg(long, global = true, value_name = "FILE")]
    usmap: Option<PathBuf>,

    /// Read UE4/UE5 assets from inside a game's archives: a Content/Paks
    /// folder, a game install, or one .pak/.utoc. Package arguments are then
    /// paths inside it (/Game/..., Content/..., or a unique suffix).
    #[arg(long, global = true, value_name = "DIR|PAK")]
    game: Option<PathBuf>,

    /// AES-256 key for encrypted .pak/.utoc (hex or base64). Also
    /// UNREALIZER_AES_KEY.
    #[arg(long, global = true, value_name = "KEY")]
    aes_key: Option<String>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Start here: say which game a file or folder is from, what it holds, and how to convert it
    #[command(visible_alias = "what")]
    Scan {
        /// Any game file (.u, .utx, .ukx, .upk, .umod, ...) or folder (a whole install works)
        path: PathBuf,
    },
    /// What converts for each Unreal game, plus known per-game quirks
    Support {
        /// Game id (unreal, ut99, ut99ps2, ut2003, unreal2, ut2004, uc1, uc2, ut3, udk, ut4, ue5); omit for the table
        #[arg(id = "support_game", value_name = "GAME")]
        game: Option<String>,
        /// Print the page as Markdown (this is docs/games.md)
        #[arg(long)]
        markdown: bool,
    },
    /// Unpack a .umod / .ut4mod / .umd container, or UE4/UE5 .pak / .utoc
    /// archives (a file or a whole Paks folder), into a folder
    Unpack {
        container: PathBuf,
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Only list the files inside
        #[arg(long)]
        list: bool,
        /// .pak/.utoc only: keep paths containing this text
        #[arg(long)]
        filter: Option<String>,
    },
    /// Dump package header metadata
    Info { package: PathBuf },
    /// List package exports
    List { package: PathBuf },
    /// Inspect Unreal II Golem scripts and agent source (use --json for all actions)
    GolemAgent {
        #[arg(value_name = "FILE.gem")]
        file: PathBuf,
        /// Extract the embedded GAL source
        #[arg(long, value_name = "PATH.gal")]
        source_out: Option<PathBuf>,
    },
    /// Browse a package: structured summary + per-export metadata
    Browse {
        /// Path to any .u/.ukx/.upk/.uasset/.utx package
        package: PathBuf,
        /// Export name or index to inspect in detail (optional)
        #[arg(long)]
        object: Option<String>,
    },
    /// Convert an asset to another format or engine package
    Convert {
        /// Path to the source package
        source: PathBuf,
        /// What to convert (auto-detected from the package when omitted)
        #[arg(long)]
        asset: Option<String>,
        /// Target format/engine (gltf, ue45; default gltf)
        #[arg(long, default_value = "gltf")]
        to: String,
        /// glTF/FBX units: physical uses the asset scale, raw treats each Unreal unit as 1 cm
        #[arg(long, value_enum, default_value = "physical")]
        scale: ScaleModeArg,
        /// Output path (default: a folder named after the asset, in the current folder)
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Emit a machine-readable conversion report alongside the output
        #[arg(long)]
        report: Option<PathBuf>,
        /// Extra package(s) to resolve slot textures from (e.g. PlayerSkins.utx); `--to gltf` only
        #[arg(long)]
        skins: Vec<PathBuf>,
        /// Directory to search for packages a map imports (Textures/, System/, StaticMeshes/...); repeatable. `--to gltf` maps only
        #[arg(long)]
        search: Vec<PathBuf>,
        /// UE4/UE5 `AnimSequence` package(s) to bake into `--to gltf` character animations; repeatable
        #[arg(long)]
        anim: Vec<PathBuf>,
        /// Bake UE1 vertex animation (morph frames) into a skeletal rig + bone animations before exporting to `gltf` or `fbx`
        #[arg(long = "bake-skeletal", value_enum, value_name = "PRESET")]
        bake_skeletal: Option<BakeSkeletalPreset>,
        /// Optional reference skeletal mesh (.psk, .ukx, .u, .upk) to guide `--bake-skeletal`
        #[arg(long = "ref-rig", value_name = "PATH")]
        ref_rig: Option<PathBuf>,
        /// With `--ref-rig`: fill in weights where the reference has no close match instead of taking the nearest bone (in testing)
        #[arg(long = "inpaint-weights", requires = "ref_rig")]
        inpaint_weights: bool,
        /// Optional bone count cap (1-256) for `--bake-skeletal`
        #[arg(
            long = "max-bones",
            value_name = "N",
            value_parser = clap::builder::RangedU64ValueParser::<usize>::new().range(1..=256)
        )]
        max_bones: Option<usize>,
    },
    /// Export a character (skeletal mesh + skeleton + animation) to glTF 2.0
    Export {
        package: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
    },
    /// Export a standalone mesh (UE1 vertex mesh, UE2/UE3 StaticMesh, or UE4/UE5 mesh) to FBX 7.4 or glTF 2.0
    ExportMesh {
        package: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        /// Mesh export name (defaults to the first mesh)
        #[arg(long)]
        asset: Option<String>,
    },
    /// Export a UE1 vertex mesh (*_d.3d + *_a.3d, 1995 DATAnn.3d + ANIVnn.3d, or its .mac import script) to glTF 2.0
    ExportMesh3d {
        data: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
    },
    /// Export sounds/music (UAX, UMX, Xbox XACT XWB, UE3 SoundNodeWave, UE4/5 SoundWave)
    ExportSound {
        package: PathBuf,
        /// Sound or music object name, or an XACT cue or track name (default: the first one)
        object: Option<String>,
        /// Output file, or folder with --all
        #[arg(short, long)]
        output: PathBuf,
        /// Export every sound and music track into the output folder
        #[arg(long)]
        all: bool,
        /// Decode to WAV (Ogg via built-in decoder; tracker music via openmpt123/ffmpeg)
        #[arg(long)]
        wav: bool,
    },
    /// Pack WAV/OGG files into a UT99 or UT2004 .uax sound package
    PackSound {
        /// Input .wav / .ogg files (object name = file name)
        inputs: Vec<PathBuf>,
        /// Target game: ut99 or ut2004
        #[arg(long)]
        to: String,
        /// Optional group (sounds become Package.Group.Name)
        #[arg(long)]
        group: Option<String>,
        /// Output .uax (its file name is the package name)
        #[arg(short, long)]
        output: PathBuf,
    },
    /// Convert every package under a game install or mod folder, with a report
    Batch {
        /// Game install, mod folder, or a single package
        dir: PathBuf,
        /// Output folder (mirrors the source layout; batch-report.json goes here)
        #[arg(short, long)]
        output: PathBuf,
        /// Only check which files can be read and what they hold; convert nothing
        #[arg(long)]
        check: bool,
        /// Extra folders holding packages the converted ones depend on; repeatable
        #[arg(long)]
        search: Vec<PathBuf>,
        /// Packages to convert at once (default: one per CPU core)
        #[arg(short, long)]
        jobs: Option<usize>,
        /// Seconds before giving up on one package
        #[arg(long, default_value_t = 600)]
        timeout: u64,
    },
    /// Internal: convert one package for `batch` (runs as a child process)
    #[command(hide = true)]
    BatchPackage {
        package: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        search: Vec<PathBuf>,
    },
    /// Export a texture from a package to PNG, TGA, or EXR
    ExportTexture {
        package: PathBuf,
        object: Option<String>,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        all: bool,
        #[arg(long, default_value_t = 0)]
        mip: usize,
    },
    /// Build a character or weapon from parts of others (docs/character-mixer.md, docs/weapon-mixer.md)
    Mix {
        /// Recipe file (*.recipe.json, docs/recipes/README.md) or bare mix recipe JSON (character or weapon)
        recipe: PathBuf,
        /// Output folder for the glTF, textures and mix-report.json
        #[arg(short, long)]
        output: PathBuf,
        /// Also install into this game folder or UE5 project
        #[arg(long)]
        install: Option<PathBuf>,
        /// Game install folder for `ut2004:`-style paths when Steam detection misses it (repeatable)
        #[arg(long = "game-dir")]
        game_dirs: Vec<PathBuf>,
        /// Replace files that already exist in the install
        #[arg(long)]
        overwrite: bool,
        /// Also compile UT2004 installs into System/<Name>.u via ucc make
        #[arg(long)]
        compile: bool,
    },
    /// Build a map from a map project JSON (see docs/map-builder.md): writes
    /// an UnrealEd .t3d for UT99/UT2004 and a glTF scene
    BuildMap {
        /// Map project JSON (as saved by the viewer's Map Builder)
        project: Option<PathBuf>,
        /// Start from the starter arena with this map name instead (e.g. DM-MyMap)
        #[arg(long, conflicts_with = "project")]
        starter: Option<String>,
        /// Output folder for <Map>.t3d, <Map>.map.json and the glTF scene
        #[arg(short, long)]
        output: PathBuf,
    },
    /// Showcase render of an asset to PNG: pose, camera shot, background,
    /// lighting, effects and text (see docs/viewer/photo-mode.md)
    Render(Box<commands::render::RenderArgs>),
    /// Movies: Matinee scenes from maps, shot files, video renders (docs/movie.md). New, still in testing
    #[command(subcommand)]
    Movie(commands::movie::MovieCommand),
    /// Show how the weapon mixer splits a weapon into parts, and its fire modes
    WeaponInfo {
        /// Package with the weapon mesh or class
        package: PathBuf,
        /// Mesh export name
        #[arg(long)]
        asset: Option<String>,
        /// Weapon script class (UE1/UE2: supplies the mesh)
        #[arg(long)]
        class: Option<String>,
        /// Which mesh of the class: first-person, third-person, pickup
        #[arg(long, default_value = "first-person")]
        view: String,
    },
    /// 3D print any character (posed), weapon, mesh, map or mixed character: STL / 3MF / OBJ
    Print(commands::print::PrintArgs),
    /// Check shareable recipe files, or build a gallery page from a folder of them
    Recipe {
        #[command(subcommand)]
        action: RecipeAction,
    },
    /// List detected game installs (Steam + given folders) and character install support
    Games {
        /// Extra install or UE5 project folders to check
        paths: Vec<PathBuf>,
    },
    /// UnrealScript: extract source from .u packages, outline classes, explain errors
    #[command(subcommand)]
    Script(ScriptCommand),
    /// Run an MCP (Model Context Protocol) stdio server for LLM and AI agent integrations
    Mcp(commands::mcp::McpArgs),
    /// Verify a built UT2004 character package against stock UT2004 (still in testing)
    VerifyUt2004 {
        /// Built UT2004 character package (.ukx or .u)
        package: PathBuf,
        /// SkeletalMesh export name inside the package (default: first mesh)
        #[arg(long)]
        mesh: Option<String>,
        /// External animation set (Package.MeshAnimation) when not embedded
        #[arg(long)]
        anim: Option<String>,
        /// Path to an installed UT2004 folder (auto-detected if omitted)
        #[arg(long)]
        ut2004: Option<PathBuf>,
        /// Extra folders to search for external animation or sibling pack packages
        #[arg(long)]
        search: Vec<PathBuf>,
        /// Optional .upl roster file to check for retail 3369 lock keys and name clashes
        #[arg(long)]
        upl: Option<PathBuf>,
        /// Exit with code 1 if any check fails
        #[arg(long)]
        strict: bool,
    },
    /// UT2004 Karma ragdoll (.ka) for a .psk skeleton, fitted from a source game's own ragdoll
    Ragdoll {
        /// Source ragdoll: UT2004/UC2 .ka, UE3 package (PhysicsAsset) or Unreal II .gem (GemRagdoll)
        source: PathBuf,
        /// Ragdoll asset in the source (e.g. Male2, SK_CH_BaseMale_Physics, SkaarjLightRagdoll)
        #[arg(long)]
        asset: String,
        /// Skeleton to fit it to (ActorX .psk)
        #[arg(long)]
        psk: PathBuf,
        /// Name of the new ragdoll (the UPL's Ragdoll=)
        #[arg(long)]
        name: String,
        /// The mesh's import scale (#exec MESH / MESHMAP SCALE)
        #[arg(long, default_value_t = 1.0)]
        mesh_scale: f64,
        /// Unreal II: .gem with the skeleton the ragdoll was made for (default: the ragdoll's own file)
        #[arg(long)]
        skeleton: Option<PathBuf>,
        /// First bone of an extra chain that flops on death (hair, cloth); repeatable
        #[arg(long)]
        chain: Vec<String>,
        /// Output .ka (an existing file keeps its other ragdolls)
        #[arg(short, long)]
        output: PathBuf,
    },
    /// Copy skin weights from one .psk onto another mesh and give it the same skeleton.
    /// Fills armpits, legs and loose clothing smoothly. Still in testing
    TransferWeights {
        /// Rigged mesh to copy weights from (.psk)
        source: PathBuf,
        /// Mesh to receive the weights (.psk, already lined up with the source)
        target: PathBuf,
        /// Output .psk
        #[arg(short, long)]
        output: PathBuf,
        /// Furthest a match may be, as a fraction of the target's size
        #[arg(long, default_value_t = 0.05)]
        max_distance: f32,
        /// Largest angle in degrees between the two surfaces for a match
        #[arg(long, default_value_t = 45.0)]
        max_angle: f32,
        /// Also match surfaces that face the opposite way (meshes with flipped faces)
        #[arg(long)]
        allow_flipped: bool,
        /// Most bones per vertex
        #[arg(long, default_value_t = 4)]
        max_influences: usize,
    },
    /// Port a character into UT2004 build sources (.psk/.psa/.tga/.uc/.upl).
    /// Still in testing: check each port in game before you share it
    PortUt2004 {
        /// Source character package (.u, .ukx, .gem, .upk, .xxx, .uasset) or container (UC1 XBoxGame.umd)
        source: PathBuf,
        /// Source game adapter: auto, ut99 (ue1), uc1, uc2, unreal2 (u2), ut3, ue4, ue5 (default: auto)
        #[arg(long)]
        from: Option<String>,
        /// Internal package name when reading from a UMOD/UMD container (e.g. HumanFemaleA.ukx)
        #[arg(long)]
        package: Option<String>,
        /// Body SkeletalMesh or LodMesh name inside the source package (default: first character mesh)
        #[arg(long)]
        asset: Option<String>,
        /// Companion Head SkeletalMesh name to merge (UC2 auto-pairs *_Body with *_Head by default)
        #[arg(long)]
        head: Option<String>,
        /// Do not auto-merge a companion UC2 *_Head mesh
        #[arg(long)]
        no_auto_head: bool,
        /// Target UT2004 character & package name (default: source mesh name)
        #[arg(long)]
        name: Option<String>,
        /// Extra skin texture packages (e.g. T_CharacterSkins.utx, PlayerSkins.utx, Male1Skins.utx)
        #[arg(long)]
        skins: Vec<PathBuf>,
        /// Folder of team skins as images, `<SlotTexture>_Red|Blue|Green|Gold.png` (or `.tga`), for a character the source game has none for
        #[arg(long = "team-skins")]
        team_skins: Option<PathBuf>,
        /// Extra animation packages (e.g. UT3 CH_AnimHuman.upk / CH_AnimKrall.upk, Unreal II *Anims.gem)
        #[arg(long = "anim-pkg")]
        anim_pkgs: Vec<PathBuf>,
        /// Path to an installed UT2004 folder for live stock baseline calibration (auto-detected if omitted)
        #[arg(long)]
        ut2004: Option<PathBuf>,
        /// Output directory where UT2004 build sources and port_report.json are written
        #[arg(short, long, default_value = "ut2004_port_out")]
        output: PathBuf,
        /// Bake Unreal II Golem agent actions and write <Name>.bake_report.json under -o
        #[arg(long, conflicts_with_all = ["precision", "retarget_mode", "export_glb"])]
        golem_bake: bool,
        /// Borrow movement and combat from a biped agent (MercFem or *AnimsAgent.gem)
        #[arg(long, requires = "golem_bake", value_name = "AGENT")]
        golem_donor_agent: Option<PathBuf>,
        /// Stage U2AnimRuntime and its mesh rules (also built by --compile)
        #[arg(long, requires = "golem_bake")]
        golem_rules_uc: bool,
        /// Use the unified UE1-UE5 mathematical precision solver (auto-enabled for `--from ue4|ue5` or `.uasset` files)
        #[arg(long)]
        precision: bool,
        /// Precision retargeting strategy: auto, rebind (B1), or preserve (B2) (implies `--precision`)
        #[arg(long = "retarget-mode", value_name = "MODE")]
        retarget_mode: Option<String>,
        /// Optional `.glb` visual proof export path (implies `--precision`)
        #[arg(long = "export-glb", value_name = "PATH")]
        export_glb: Option<PathBuf>,
        /// Stage directly into the UT2004 install, run `ucc make`, patch FMeshMaterial indices, and verify the built .u binary
        #[arg(long)]
        compile: bool,
        /// Exit with code 1 if any mathematical verification check fails
        #[arg(long)]
        strict: bool,
        /// Keep the source's own hand pose in rifle stance clips instead of moving the hands onto the stock UT2004 grip
        #[arg(long)]
        keep_source_grip: bool,
        /// Keep every source movement clip (run, walk, dodge...) sped up to UT2004's pace, even where stock's would fit better (always on for Unreal II)
        #[arg(long)]
        keep_source_clips: bool,
        /// UT99 PC characters (Soldier, SGirl, Commando, FCommando, Boss, Skaarj): play Epic's
        /// PS2 animations instead of the PC ones. They are different moves; the default keeps the PC animation
        #[arg(long)]
        ps2_clips: bool,
        /// Move idle, walk, run and turn clips onto stock UT2004's footing frame by frame
        /// (default: on, except UT99, which keeps its own footing)
        #[arg(long)]
        stock_footing: bool,
        /// Give the port its own voice (taunts, orders, pain, death, jumps) from a voice spec JSON
        /// (`scripts/port_voice_spec.py` writes one per source character)
        #[arg(long)]
        voice: Option<PathBuf>,
    },
}

#[derive(clap::ValueEnum, Clone, Copy, Debug, Default)]
enum ScaleModeArg {
    #[default]
    Physical,
    Raw,
}

impl From<ScaleModeArg> for unrealizer_core::ir::scale::ExportScaleMode {
    fn from(value: ScaleModeArg) -> Self {
        match value {
            ScaleModeArg::Physical => Self::Physical,
            ScaleModeArg::Raw => Self::RawUu,
        }
    }
}

#[derive(clap::ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
enum BakeSkeletalPreset {
    GameReady,
    HighFidelity,
    Lossless,
}

impl From<BakeSkeletalPreset> for unrealizer_core::convert::vertex_to_skeletal::SkeletalBakePreset {
    fn from(value: BakeSkeletalPreset) -> Self {
        match value {
            BakeSkeletalPreset::GameReady => Self::GameReady,
            BakeSkeletalPreset::HighFidelity => Self::HighFidelity,
            BakeSkeletalPreset::Lossless => Self::Lossless,
        }
    }
}

#[derive(Subcommand)]
enum ScriptCommand {
    /// Write each class's source to <out>/<Package>/Classes/<Class>.uc
    Extract {
        package: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
    },
    /// List a class's variables, functions and states with line numbers
    Outline {
        /// A .uc file or a .u package
        path: PathBuf,
        /// Only this class (for packages)
        #[arg(long)]
        class: Option<String>,
    },
    /// Explain a compiler error message in plain language
    Explain { message: String },
}

#[derive(Subcommand)]
enum RecipeAction {
    /// Report anything that would stop someone else from using these recipes
    Check { files: Vec<PathBuf> },
    /// Write a static HTML gallery of every *.recipe.json under a folder
    Gallery {
        dir: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
    },
}

fn main() -> anyhow::Result<()> {
    // Clap's derive parser and the larger commands keep big values on the
    // stack; Windows gives the main thread only 1 MiB, which overflows. Run
    // on a thread with the same 8 MiB stack Linux gives by default.
    std::thread::Builder::new()
        .name("main".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(real_main)?
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

fn real_main() -> anyhow::Result<()> {
    // Rust ignores SIGPIPE, so `unrealizer list pkg | head` would panic with
    // "failed printing to stdout" once head exits. Restore the default: the
    // command just ends when its reader goes away.
    #[cfg(unix)]
    // SAFETY: called once, before any other thread exists.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }

    let cli = Cli::parse();
    if matches!(cli.command, Some(Command::Mcp(_))) {
        // Keep MCP stdio stdout strictly reserved for JSON-RPC 2.0 frames.
        tracing_subscriber::fmt()
            .with_writer(std::io::stderr)
            .init();
    } else {
        tracing_subscriber::fmt().init();
    }
    if let Some(v) = &cli.ue_version {
        let v: unrealizer_core::package::ue_version::UeVersion =
            v.parse().map_err(|e: String| anyhow::anyhow!(e))?;
        unrealizer_core::package::ue_version::set_default(Some(v));
    }
    if let Some(p) = &cli.usmap {
        unrealizer_core::assets::ue45::usmap::set_default_path(p.clone());
    }
    commands::ue45::set_source(cli.game.clone(), cli.aes_key.clone());
    let Some(command) = cli.command else {
        print_start();
        return Ok(());
    };
    match command {
        Command::Scan { path } => commands::scan::run(&path, cli.json),
        Command::Support { game, markdown } => {
            commands::support::run(game.as_deref(), markdown, cli.json)
        }
        Command::Unpack {
            container,
            output,
            list,
            filter,
        } => {
            let output = output.unwrap_or_else(|| {
                let stem = container
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("unpacked");
                PathBuf::from(format!("{stem}_files"))
            });
            if container.is_dir() || unrealizer_core::archive::vfs::is_archive(&container) {
                let key = commands::unpack::aes_key(cli.aes_key.as_deref())?;
                commands::unpack::run_archives(
                    std::slice::from_ref(&container),
                    &output,
                    list,
                    filter.as_deref(),
                    key,
                )
            } else {
                commands::unpack::run(&container, &output, list)
            }
        }
        Command::Info { package } => commands::info::run(&package, cli.json),
        Command::List { package } => commands::list::run(&package, cli.json),
        Command::GolemAgent { file, source_out } => {
            commands::golem_agent::run(&file, source_out.as_deref(), cli.json)
        }
        Command::Browse { package, object } => {
            commands::browse::run(&package, object.as_deref(), cli.json)
        }
        Command::Convert {
            scale,
            source,
            asset,
            to,
            output,
            report,
            skins,
            search,
            anim,
            bake_skeletal,
            ref_rig,
            inpaint_weights,
            max_bones,
        } => {
            let output = output.unwrap_or_else(|| {
                let name = asset.clone().unwrap_or_else(|| {
                    source
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("out")
                        .to_string()
                });
                PathBuf::from(format!("{name}_{to}"))
            });
            let options = commands::convert::ConvertOptions {
                scale: scale.into(),
                preset: bake_skeletal.map(Into::into),
                ref_rig: ref_rig.as_deref(),
                inpaint_weights,
                max_bones,
            };
            commands::convert::run(
                &source,
                asset.as_deref(),
                &to,
                &output,
                report.as_deref(),
                &skins,
                &search,
                &anim,
                &options,
                cli.json,
            )
        }
        Command::Export { package, output } => commands::export::run(&package, &output),
        Command::ExportMesh {
            package,
            output,
            asset,
        } => commands::export_mesh::run(&package, &output, asset.as_deref()),
        Command::ExportMesh3d { data, output } => commands::export_mesh3d::run(&data, &output),
        Command::ExportSound {
            package,
            object,
            output,
            all,
            wav,
        } => commands::export_sound::run(&package, object.as_deref(), &output, all, wav),
        Command::PackSound {
            inputs,
            to,
            group,
            output,
        } => commands::pack_sound::run(&inputs, &to, group.as_deref(), &output),
        Command::Batch {
            dir,
            output,
            check,
            search,
            jobs,
            timeout,
        } => commands::batch::run(
            &dir,
            &output,
            &commands::batch::BatchOptions {
                check_only: check,
                search,
                jobs,
                timeout: std::time::Duration::from_secs(timeout),
                json: cli.json,
            },
        ),
        Command::BatchPackage {
            package,
            output,
            search,
        } => commands::batch::run_package(&package, &output, &search),
        Command::Mix {
            recipe,
            output,
            install,
            game_dirs,
            overwrite,
            compile,
        } => commands::mix::run(
            &recipe,
            &output,
            install.as_deref(),
            &game_dirs,
            overwrite,
            compile,
            cli.json,
        ),
        Command::Recipe { action } => match action {
            RecipeAction::Check { files } => commands::recipe::check(&files, cli.json),
            RecipeAction::Gallery { dir, output } => commands::recipe::gallery(&dir, &output),
        },
        Command::WeaponInfo {
            package,
            asset,
            class,
            view,
        } => {
            let view = match view.as_str() {
                "first-person" => unrealizer_core::mixer::weapon::WeaponView::FirstPerson,
                "third-person" => unrealizer_core::mixer::weapon::WeaponView::ThirdPerson,
                "pickup" => unrealizer_core::mixer::weapon::WeaponView::Pickup,
                other => {
                    eprintln!("unknown --view {other} (first-person, third-person, pickup)");
                    std::process::exit(2);
                }
            };
            commands::mix_weapon::info(&package, asset.as_deref(), class.as_deref(), view, cli.json)
        }
        Command::Print(args) => commands::print::run(&args, cli.json),
        Command::Games { paths } => commands::games::run(&paths, cli.json),
        Command::BuildMap {
            project,
            starter,
            output,
        } => commands::build_map::run(
            project.as_deref(),
            starter.as_deref(),
            cli.game.as_deref().and_then(|p| p.to_str()),
            &output,
            cli.json,
        ),
        Command::Render(args) => commands::render::run(&args),
        Command::Movie(cmd) => commands::movie::run(&cmd),
        Command::Script(ScriptCommand::Extract { package, output }) => {
            commands::script::extract(&package, &output)
        }
        Command::Script(ScriptCommand::Outline { path, class }) => {
            commands::script::outline_cmd(&path, class.as_deref())
        }
        Command::Script(ScriptCommand::Explain { message }) => commands::script::explain(&message),
        Command::ExportTexture {
            package,
            object,
            output,
            all,
            mip,
        } => commands::export_texture::run(&package, object.as_deref(), &output, all, mip),
        Command::Mcp(args) => commands::mcp::run(&args, cli.json),
        Command::VerifyUt2004 {
            package,
            mesh,
            anim,
            ut2004,
            search,
            upl,
            strict,
        } => commands::verify_ut2004::run(
            &package,
            mesh.as_deref(),
            anim.as_deref(),
            ut2004.as_deref(),
            &search,
            upl.as_deref(),
            strict,
            cli.json,
        ),
        Command::TransferWeights {
            source,
            target,
            output,
            max_distance,
            max_angle,
            allow_flipped,
            max_influences,
        } => commands::transfer_weights::run(
            &source,
            &target,
            &output,
            &unrealizer_core::convert::weight_transfer::TransferOptions {
                max_distance_ratio: max_distance,
                max_normal_angle_deg: max_angle,
                allow_flipped_normals: allow_flipped,
                max_influences,
            },
        ),
        Command::Ragdoll {
            source,
            asset,
            psk,
            name,
            mesh_scale,
            skeleton,
            chain,
            output,
        } => commands::ragdoll::run(
            &source,
            &asset,
            &psk,
            &name,
            mesh_scale,
            skeleton.as_deref(),
            &chain,
            &output,
            cli.json,
        ),
        Command::PortUt2004 {
            source,
            from,
            package,
            asset,
            head,
            no_auto_head,
            name,
            skins,
            team_skins,
            anim_pkgs,
            ut2004,
            output,
            golem_bake,
            golem_donor_agent,
            golem_rules_uc,
            precision,
            retarget_mode,
            export_glb,
            compile,
            strict,
            keep_source_grip,
            keep_source_clips,
            ps2_clips,
            stock_footing,
            voice,
        } => commands::port_ut2004::run(
            &source,
            from.as_deref(),
            package.as_deref(),
            asset.as_deref(),
            head.as_deref(),
            no_auto_head,
            name.as_deref(),
            &skins,
            team_skins.as_deref(),
            &anim_pkgs,
            ut2004.as_deref(),
            &output,
            golem_bake,
            golem_donor_agent,
            golem_rules_uc,
            precision,
            retarget_mode.as_deref(),
            export_glb.as_deref(),
            compile,
            strict,
            keep_source_grip,
            keep_source_clips,
            ps2_clips,
            stock_footing,
            voice.as_deref(),
            cli.json,
        ),
    }
}

fn print_start() {
    println!(
        "Unrealizer {}: convert Unreal game assets (Unreal, UT99, Unreal II, UT2004, UC1, UC2, UT3, UT4, UE5)

Three steps:
  1. unrealizer scan <file or folder>      which game it is, what is inside, the command to convert it
  2. unrealizer convert <file> --asset <Name>   character, weapon or map -> a glTF folder (Blender, UE5)
  3. unrealizer-viewer <that folder>      look at it (or open the .gltf in Blender)

Also useful:
  unrealizer support             what converts for each game
  unrealizer support ut2004      details and known quirks for one game
  unrealizer games               game installs found on this computer
  unrealizer unpack <x.umod>     unpack a .umod / .ut4mod / .umd container
  unrealizer --help              every command",
        env!("CARGO_PKG_VERSION")
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn convert_scale_defaults_to_physical_and_accepts_raw() {
        use unrealizer_core::ir::scale::ExportScaleMode;
        let parse = |args: &[&str]| {
            let cli = Cli::try_parse_from(
                ["unrealizer", "convert", "mesh.usx"]
                    .into_iter()
                    .chain(args.iter().copied()),
            )
            .unwrap();
            let Some(Command::Convert { scale, .. }) = cli.command else {
                panic!("expected convert")
            };
            ExportScaleMode::from(scale)
        };
        assert!(matches!(parse(&[]), ExportScaleMode::Physical));
        assert!(matches!(
            parse(&["--scale", "physical"]),
            ExportScaleMode::Physical
        ));
        assert!(matches!(parse(&["--scale", "raw"]), ExportScaleMode::RawUu));
    }

    #[test]
    fn cli_definition_is_valid() {
        <Cli as clap::CommandFactory>::command().debug_assert();
        assert!(Cli::try_parse_from(["unrealizer", "support", "ut4"]).is_ok());
        assert!(Cli::try_parse_from([
            "unrealizer",
            "build-map",
            "--starter",
            "DM-Test",
            "--game",
            "ut2004",
            "-o",
            "out",
        ])
        .is_ok());
        assert!(Cli::try_parse_from(["unrealizer", "mcp", "--timeout", "30"]).is_ok());
        assert!(Cli::try_parse_from(["unrealizer", "mcp", "setup", "--client", "cursor"]).is_ok());
        assert!(Cli::try_parse_from([
            "unrealizer",
            "verify-ut2004",
            "Char.ukx",
            "--mesh",
            "Hero",
            "--strict",
        ])
        .is_ok());
        assert!(Cli::try_parse_from([
            "unrealizer",
            "port-ut2004",
            "K_Female.ukx",
            "--asset",
            "lauren_body",
            "--name",
            "LaurenUC2",
            "-o",
            "out",
        ])
        .is_ok());
        assert!(Cli::try_parse_from([
            "unrealizer",
            "port-ut2004",
            "female_common.uasset",
            "--from",
            "ue5",
            "--precision",
            "--retarget-mode",
            "rebind",
            "--export-glb",
            "proof.glb",
            "-o",
            "out",
        ])
        .is_ok());
        assert!(Cli::try_parse_from([
            "unrealizer",
            "convert",
            "Botpack.u",
            "--asset",
            "Soldier",
            "--to",
            "gltf",
            "--bake-skeletal",
            "high-fidelity",
            "--ref-rig",
            "ut_ps2_male.PSK",
            "--max-bones",
            "48",
        ])
        .is_ok());
        assert!(Cli::try_parse_from([
            "unrealizer",
            "convert",
            "Botpack.u",
            "--to",
            "fbx",
            "--bake-skeletal",
            "game-ready",
        ])
        .is_ok());
        assert!(Cli::try_parse_from([
            "unrealizer",
            "convert",
            "Botpack.u",
            "--bake-skeletal",
            "lossless",
        ])
        .is_ok());
        assert!(Cli::try_parse_from([
            "unrealizer",
            "convert",
            "Botpack.u",
            "--bake-skeletal",
            "bogus",
        ])
        .is_err());
        assert!(Cli::try_parse_from([
            "unrealizer",
            "convert",
            "Botpack.u",
            "--bake-skeletal",
            "high-fidelity",
            "--max-bones",
            "0",
        ])
        .is_err());
        assert!(Cli::try_parse_from([
            "unrealizer",
            "convert",
            "Botpack.u",
            "--bake-skeletal",
            "high-fidelity",
            "--max-bones",
            "257",
        ])
        .is_err());
        assert!(Cli::try_parse_from([
            "unrealizer",
            "convert",
            "Botpack.u",
            "--bake-skeletal",
            "high-fidelity",
            "--max-bones",
            "256",
        ])
        .is_ok());
    }
}
