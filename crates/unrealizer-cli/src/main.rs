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
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Dump package header metadata
    Info { package: PathBuf },
    /// List package exports
    List { package: PathBuf },
    /// Export a character (skeletal mesh + skeleton + animation) to glTF 2.0
    Export {
        /// Path to a .u/.ukx/.upk/.uasset package containing a character
        package: PathBuf,
        /// Output .gltf path (a sibling .bin buffer is written alongside)
        #[arg(short, long)]
        output: PathBuf,
    },
    /// Export a standalone mesh (UE2 StaticMesh) to FBX 7.4
    ExportMesh {
        /// Path to a .ukx/.un2 package containing a StaticMesh
        package: PathBuf,
        /// Output .fbx path
        #[arg(short, long)]
        output: PathBuf,
    },
    /// Export a UE1 vertex mesh (*_d.3d + *_a.3d) to glTF 2.0
    ExportMesh3d {
        /// Path to the *_d.3d data file (the sibling *_a.3d is read alongside)
        data: PathBuf,
        /// Output .gltf path (a sibling .bin buffer is written alongside)
        #[arg(short, long)]
        output: PathBuf,
    },
    /// Export a texture from a package to PNG, TGA, or EXR
    ExportTexture {
        /// Path to a .utx/.u/.upk/.uasset package containing a texture
        package: PathBuf,
        /// Export name (as shown by `list`) or export index; defaults to the
        /// first texture for UE1/UE2
        object: Option<String>,
        /// Output path (or output directory when --all is set); the extension
        /// selects the format (.png, .tga, .exr)
        #[arg(short, long)]
        output: PathBuf,
        /// Export every texture in the package, writing <name>.png per export
        /// (UE1/UE2 only)
        #[arg(long)]
        all: bool,
        /// Mip level to export (0 = full resolution)
        #[arg(long, default_value_t = 0)]
        mip: usize,
    },
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();

    let cli = Cli::parse();
    match cli.command {
        Command::Info { package } => commands::info::run(&package),
        Command::List { package } => commands::list::run(&package),
        Command::Export { package, output } => commands::export::run(&package, &output),
        Command::ExportMesh { package, output } => commands::export_mesh::run(&package, &output),
        Command::ExportMesh3d { data, output } => commands::export_mesh3d::run(&data, &output),
        Command::ExportTexture {
            package,
            object,
            output,
            all,
            mip,
        } => commands::export_texture::run(&package, object.as_deref(), &output, all, mip),
    }
}
