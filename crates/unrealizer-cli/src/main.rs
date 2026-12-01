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
    /// Export the first embedded WAV from a .uax sound package
    ExportSound {
        package: PathBuf,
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
    /// Build a character or weapon from parts of others (docs/character-mixer.md, docs/weapon-mixer.md)
    Mix {
        /// Recipe JSON: name, base source, part picks, source packages (weapons: also fire modes + projectiles)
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
        Command::ExportSound { package, output } => commands::export_sound::run(&package, &output),
        Command::Batch { dir, output } => commands::batch::run(&dir, &output),
        Command::Mix {
            recipe,
            output,
            install,
            overwrite,
        } => commands::mix::run(&recipe, &output, install.as_deref(), overwrite, cli.json),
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
