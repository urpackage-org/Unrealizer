use std::path::PathBuf;

use clap::{Parser, Subcommand};

mod commands;

#[derive(Parser)]
#[command(
    name = "unrealizer",
    version,
    about = "Universal Unreal Engine asset conversion tool"
)]
struct Cli {
    /// Emit structured JSON to stdout instead of human-oriented text.
    #[arg(long, global = true, hide = true)]
    json: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Dump package header metadata
    Info { package: PathBuf },
    /// List package exports
    List { package: PathBuf },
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
        /// Target format/engine
        #[arg(long)]
        to: String,
        /// Output path (file or directory depending on target)
        #[arg(short, long)]
        output: PathBuf,
        /// Emit a machine-readable conversion report alongside the output
        #[arg(long)]
        report: Option<PathBuf>,
        /// Extra package(s) to resolve slot textures from (e.g. PlayerSkins.utx); `--to gltf` only
        #[arg(long)]
        skins: Vec<PathBuf>,
        /// Directory to search for packages a map imports (Textures/, System/, StaticMeshes/...); repeatable. `--to gltf` maps only
        #[arg(long)]
        search: Vec<PathBuf>,
    },
    /// Export a character (skeletal mesh + skeleton + animation) to glTF 2.0
    Export {
        package: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
    },
    /// Export a standalone mesh (UE2 StaticMesh) to FBX 7.4 or glTF 2.0
    ExportMesh {
        package: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
    },
    /// Export a UE1 vertex mesh (*_d.3d + *_a.3d) to glTF 2.0
    ExportMesh3d {
        data: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
    },
    /// Export sounds/music (UAX, UMX, UE3 SoundNodeWave, UE4/5 SoundWave)
    ExportSound {
        package: PathBuf,
        /// Sound or music object name (default: the first one)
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
    /// Batch-export every .utx in a directory to PNG
    Batch {
        dir: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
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
    /// Build a character from parts of others (see docs/character-mixer.md)
    Mix {
        /// Mix recipe JSON: name, base source, region picks, source packages
        recipe: PathBuf,
        /// Output folder for the glTF, textures and mix-report.json
        #[arg(short, long)]
        output: PathBuf,
        /// Also install into this game folder or UE5 project
        #[arg(long)]
        install: Option<PathBuf>,
        /// Replace files that already exist in the install
        #[arg(long)]
        overwrite: bool,
    },
    /// List detected game installs (Steam + given folders) and character install support
    Games {
        /// Extra install or UE5 project folders to check
        paths: Vec<PathBuf>,
    },
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();

    let cli = Cli::parse();
    match cli.command {
        Command::Info { package } => commands::info::run(&package, cli.json),
        Command::List { package } => commands::list::run(&package, cli.json),
        Command::Browse { package, object } => {
            commands::browse::run(&package, object.as_deref(), cli.json)
        }
        Command::Convert {
            source,
            asset,
            to,
            output,
            report,
            skins,
            search,
        } => commands::convert::run(
            &source,
            asset.as_deref(),
            &to,
            &output,
            report.as_deref(),
            &skins,
            &search,
            cli.json,
        ),
        Command::Export { package, output } => commands::export::run(&package, &output),
        Command::ExportMesh { package, output } => commands::export_mesh::run(&package, &output),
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
        Command::Batch { dir, output } => commands::batch::run(&dir, &output),
        Command::Mix {
            recipe,
            output,
            install,
            overwrite,
        } => commands::mix::run(&recipe, &output, install.as_deref(), overwrite, cli.json),
        Command::Games { paths } => commands::games::run(&paths, cli.json),
        Command::ExportTexture {
            package,
            object,
            output,
            all,
            mip,
        } => commands::export_texture::run(&package, object.as_deref(), &output, all, mip),
    }
}
