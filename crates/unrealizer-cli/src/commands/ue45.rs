//! Cooked UE4/UE5 packages for the export commands: from disk, or from
//! inside a game's archives when `--game` is given.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use unrealizer_core::archive::{GameFiles, LoadedPackage};
use unrealizer_core::assets::common::export_class_name;
use unrealizer_core::assets::ue45;
use unrealizer_core::ir::{IrSkeletalMesh, IrTexture};
use unrealizer_core::package::ExportEntry;

static SOURCE: OnceLock<(Option<PathBuf>, Option<String>)> = OnceLock::new();
static GAME: OnceLock<GameFiles> = OnceLock::new();

pub fn set_source(game: Option<PathBuf>, aes_key: Option<String>) {
    let _ = SOURCE.set((game, aes_key));
}

/// The `--game` archives, mounted on first use.
pub fn game() -> Result<Option<&'static GameFiles>> {
    let Some((Some(dir), _)) = SOURCE.get() else {
        return Ok(None);
    };
    if let Some(g) = GAME.get() {
        return Ok(Some(g));
    }
    let g = GameFiles::open(std::slice::from_ref(dir), self::key()?)
        .with_context(|| format!("failed to open the archives in {}", dir.display()))?;
    for (p, why) in &g.skipped {
        eprintln!("skipped {}: {why}", p.display());
    }
    Ok(Some(GAME.get_or_init(|| g)))
}

/// The AES key from `--aes-key` or UNREALIZER_AES_KEY.
pub fn key() -> Result<Option<unrealizer_core::archive::AesKey>> {
    super::unpack::aes_key(SOURCE.get().and_then(|(_, k)| k.as_deref()))
}

pub fn using_game() -> bool {
    matches!(SOURCE.get(), Some((Some(_), _)))
}

/// Loads `package`: a path inside `--game`, else a file on disk.
pub fn load(package: &Path) -> Result<LoadedPackage> {
    match game()? {
        Some(g) => g
            .load_package(&package.to_string_lossy())
            .with_context(|| format!("failed to load {} from the game archives", package.display())),
        None => LoadedPackage::open(package)
            .with_context(|| format!("failed to open {}", package.display())),
    }
}

fn find<'a>(p: &'a LoadedPackage, classes: &[&str]) -> Option<(&'a ExportEntry, String)> {
    p.package.exports.iter().find_map(|e| {
        let c = export_class_name(&p.package, e);
        classes.contains(&c.as_str()).then_some((e, c))
    })
}

/// The package's first StaticMesh or SkeletalMesh.
pub fn read_mesh(p: &LoadedPackage) -> Result<IrSkeletalMesh> {
    let (export, class) =
        find(p, &["StaticMesh", "SkeletalMesh"]).context("no StaticMesh or SkeletalMesh in this package")?;
    let bulk = p.bulk.as_deref();
    if class == "SkeletalMesh" {
        ue45::skeletal_mesh::read_skeletal_mesh(&p.package, export, &p.data, bulk)
    } else {
        ue45::static_mesh::read_static_mesh(&p.package, export, &p.data, bulk)
    }
    .with_context(|| format!("failed to read {class} {} from {}", export.object_name, p.path))
}

/// The named texture export, or the package's first Texture2D.
pub fn read_texture(p: &LoadedPackage, name: Option<&str>) -> Result<IrTexture> {
    let export = match name {
        Some(n) => p
            .package
            .exports
            .iter()
            .enumerate()
            .find(|(i, e)| e.object_name.eq_ignore_ascii_case(n) || i.to_string() == n)
            .map(|(_, e)| e)
            .with_context(|| format!("no export {n:?} in {}", p.path))?,
        None => find(p, &["Texture2D"]).context("no Texture2D in this package")?.0,
    };
    ue45::texture::read_texture(&p.package, export, &p.data, p.bulk.as_deref())
        .with_context(|| format!("failed to decode texture {} from {}", export.object_name, p.path))
}
