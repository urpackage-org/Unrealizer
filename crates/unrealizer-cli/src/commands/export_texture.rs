// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
use std::path::Path;

use anyhow::{anyhow, bail, Context};
use unrealizer_core::assets;
use unrealizer_core::codecs::texture::pvr;
use unrealizer_core::export::texture as texture_export;
use unrealizer_core::files::OutputGuard;
use unrealizer_core::ir::{IrTexture, IrTextureMip, TextureKind};
use unrealizer_core::package::{EngineGeneration, Package};

/// Export a texture from a package to PNG/TGA/EXR.
///
/// Without `object`, export the first texture (the first readable one for UE3).
/// UE4/UE5 mips can come from a sibling `.ubulk`. Standalone Dreamcast
/// `.pvr` images are decoded directly. With `--all`, every texture export is written as
/// `<name>.png` into the `output` directory (UE1-UE5). `--mip` selects
/// which mip level to write (0 = base).
pub fn run(
    package_path: &Path,
    object: Option<&str>,
    output: &Path,
    all: bool,
    mip: usize,
) -> anyhow::Result<()> {
    let guard = &mut super::ue45::output_guard(package_path)?;
    if super::ue45::using_game() {
        let lp = super::ue45::load(package_path)?;
        if all {
            return export_all_ue45(&lp, output, mip, guard);
        }
        let texture = super::ue45::read_texture(&lp, object)?;
        return write_mip(&texture, output, mip, guard);
    }
    if assets::linear::is_ps2_linear_path(package_path) {
        let data = std::fs::read(package_path)
            .with_context(|| format!("failed to read {}", package_path.display()))?;
        let textures = assets::linear::read_ps2_linear_textures(package_path, &data)?;
        if textures.is_empty() {
            bail!(
                "no embedded PS2 textures found in {}",
                package_path.display()
            );
        }
        if !all {
            let texture = textures
                .iter()
                .find(|t| object.is_none_or(|name| t.texture.name.eq_ignore_ascii_case(name)))
                .ok_or_else(|| {
                    anyhow!(
                        "texture {:?} not found in {}",
                        object,
                        package_path.display()
                    )
                })?;
            return write_mip(&texture.texture, output, mip, guard);
        }
        return write_all_mips(textures.iter().map(|t| &t.texture), output, mip, guard);
    }
    if sniff_header(package_path, 64).is_some_and(|h| pvr::is_pvr(&h)) {
        if all {
            bail!("--all applies to packages, not standalone .pvr images");
        }
        let data = std::fs::read(package_path)
            .with_context(|| format!("failed to read {}", package_path.display()))?;
        let (width, height, pixels) = pvr::decode_pvr(&data)
            .with_context(|| format!("failed to decode {}", package_path.display()))?;
        let name = package_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("texture");
        let mut texture = IrTexture::new(name.to_string());
        texture.push_mip(IrTextureMip {
            width,
            height,
            pixels,
        })?;
        return write_mip(&texture, output, mip, guard);
    }
    if sniff_header(package_path, 4).is_some_and(|h| assets::ue2::xpr::is_xpr1(&h)) {
        let data = std::fs::read(package_path)
            .with_context(|| format!("failed to read {}", package_path.display()))?;
        let textures = assets::ue2::xpr::read_xpr_textures(&data).with_context(|| {
            format!(
                "failed to decode XPR1 textures from {}",
                package_path.display()
            )
        })?;
        if textures.is_empty() {
            bail!("no textures found in {}", package_path.display());
        }
        if !all {
            let chosen = if let Some(target) = object {
                textures
                    .iter()
                    .find(|(n, _)| n.eq_ignore_ascii_case(target))
                    .map(|(_, t)| t)
                    .ok_or_else(|| {
                        anyhow!("texture `{target}` not found in {}", package_path.display())
                    })?
            } else {
                &textures[0].1
            };
            return write_mip(chosen, output, mip, guard);
        }
        std::fs::create_dir_all(output)
            .with_context(|| format!("failed to create {}", output.display()))?;
        let mut used_names = std::collections::HashSet::new();
        for (index, (name, tex)) in textures.iter().enumerate() {
            let stem = unique_stem(name, index, tex, &mut used_names);
            write_mip(tex, &output.join(format!("{stem}.png")), mip, guard)?;
        }
        println!(
            "Exported {} texture(s) to {}",
            textures.len(),
            output.display()
        );
        return Ok(());
    }
    if assets::ue1::unreal_resource::is_unreal_resource_path(package_path) {
        // 1995 "Unreal Resource" file: 8-bit textures on the demo's one palette.
        let textures = assets::ue1::unreal_resource::load_resource_textures(
            package_path,
            object.filter(|_| !all),
        )
        .with_context(|| format!("failed to read textures from {}", package_path.display()))?;
        if !all {
            return write_mip(&textures[0], output, mip, guard);
        }
        std::fs::create_dir_all(output)
            .with_context(|| format!("failed to create {}", output.display()))?;
        let mut used_names = std::collections::HashSet::new();
        for (index, tex) in textures.iter().enumerate() {
            let stem = unique_stem(&tex.name, index, tex, &mut used_names);
            write_mip(tex, &output.join(format!("{stem}.png")), 0, guard)?;
        }
        println!(
            "Exported {} texture(s) to {}",
            textures.len(),
            output.display()
        );
        return Ok(());
    }
    let (package, raw) = Package::open(package_path)
        .with_context(|| format!("failed to open {}", package_path.display()))?;

    if all {
        return match package.header.generation {
            // UE1 and UE2 share the `UTexture` reader.
            EngineGeneration::Ue1 | EngineGeneration::Ue2 => {
                export_all(&package, &raw, output, mip, guard)
            }
            EngineGeneration::Ue3 => export_all_ue3(&package, &raw, output, mip, guard),
            EngineGeneration::Ue4 | EngineGeneration::Ue5 => {
                export_all_ue45(&super::ue45::load(package_path)?, output, mip, guard)
            }
        };
    }

    let texture = match (object, package.header.generation) {
        (name, EngineGeneration::Ue4 | EngineGeneration::Ue5) => {
            super::ue45::read_texture(&super::ue45::load(package_path)?, name)?
        }
        (Some(name), _) => {
            let index = resolve_export(&package, name)?;
            let class = unrealizer_core::assets::common::export_class_name(
                &package,
                &package.exports[index],
            );
            if package.header.generation == EngineGeneration::Ue2
                && !class.eq_ignore_ascii_case("Texture")
                && assets::ue2::material::is_ue2_material_class(&class)
            {
                let dirs = unrealizer_core::convert::map::default_search_dirs(package_path, &[]);
                let mut search = unrealizer_core::convert::map::PackageSearch::new(dirs);
                let res = unrealizer_core::convert::map::resolve_ue2_material_export(
                    &package,
                    &raw,
                    index,
                    &mut search,
                )
                .ok_or_else(|| {
                    anyhow!("failed to resolve UE2 material {name:?} ({class}) to a texture")
                })?;
                println!("Resolved shader: {}", res.summary);
                res.diffuse.or(res.emissive).ok_or_else(|| {
                    anyhow!("UE2 material {name:?} ({class}) produced no drawable texture")
                })?
            } else if package.header.generation == EngineGeneration::Ue3
                && matches!(
                    class.as_str(),
                    "Material"
                        | "MaterialInstanceConstant"
                        | "MaterialInstanceTimeVarying"
                        | "MaterialInstance"
                )
            {
                let dirs = unrealizer_core::convert::map::default_search_dirs(package_path, &[]);
                let mut search = unrealizer_core::convert::map::PackageSearch::new(dirs);
                let res = unrealizer_core::convert::map::resolve_ue3_material_export(
                    &package,
                    &raw,
                    index,
                    &mut search,
                )
                .ok_or_else(|| {
                    anyhow!("failed to resolve UE3 material {name:?} ({class}) to a texture")
                })?;
                println!("Resolved material: {}", res.summary);
                res.diffuse.ok_or_else(|| {
                    anyhow!("UE3 material {name:?} ({class}) has no resolved diffuse texture")
                })?
            } else {
                assets::read_texture(&raw, &package, index)
                    .with_context(|| format!("failed to decode texture {name:?}"))?
            }
        }
        (None, EngineGeneration::Ue1 | EngineGeneration::Ue2) => {
            match assets::texture::read_texture(&package, &raw) {
                Ok(t) => t,
                Err(e) => {
                    if let Some(msg) = procedural_only_message(&package) {
                        bail!("{msg}");
                    }
                    return Err(e)
                        .context("failed to read texture")
                        .map_err(|e| super::explain_missing_asset(e, package_path));
                }
            }
        }
        (None, EngineGeneration::Ue3) => {
            select_texture(&package, &raw, None, None, None)?
                .context("no Texture2D, cube or array exports in this package")?
                .1
        }
    };

    write_mip(&texture, output, mip, guard)
}

fn is_texture2d_class(class: &str) -> bool {
    matches!(
        class.to_ascii_lowercase().as_str(),
        "texture2d" | "texturecube" | "texturecubearray" | "texture2darray"
    )
}

/// Keep the last decoder error separate from the case of no matching export.
pub(super) fn select_texture(
    package: &Package,
    raw: &[u8],
    bulk: Option<&[u8]>,
    optional: Option<&[u8]>,
    name: Option<&str>,
) -> anyhow::Result<Option<(usize, IrTexture)>> {
    let mut last_error = None;
    for (i, export) in package.exports.iter().enumerate() {
        if name.is_some_and(|n| !export.object_name.eq_ignore_ascii_case(n)) {
            continue;
        }
        let class = assets::common::export_class_name(package, export);
        // Subclasses such as LightMapTexture2D and TextureFlipBook count too.
        let lower = class.to_ascii_lowercase();
        let subclass = lower.ends_with("texture")
            || lower.ends_with("texture2d")
            || lower == "textureflipbook";
        if !is_texture2d_class(&class) && !subclass {
            continue;
        }
        let decoded = match package.header.generation {
            EngineGeneration::Ue4 | EngineGeneration::Ue5 => {
                assets::ue45::texture::read_texture_with_optional(
                    package, export, raw, bulk, optional,
                )
            }
            _ => assets::read_texture(raw, package, i),
        };
        match decoded {
            Ok(texture) => return Ok(Some((i, texture))),
            Err(e) => {
                last_error = Some(anyhow!(
                    "failed to decode texture {}: {e}",
                    export.object_name
                ))
            }
        }
    }
    match last_error {
        Some(e) => Err(e),
        None => Ok(None),
    }
}

fn sniff_header(path: &Path, len: usize) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).ok()?;
    let mut buf = vec![0u8; len];
    let n = f.read(&mut buf).ok()?;
    buf.truncate(n);
    Some(buf)
}

fn save_mip_image(
    level: &IrTextureMip,
    output: &Path,
    guard: &mut OutputGuard,
) -> anyhow::Result<()> {
    guard.export(output)?;
    match output
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("png") | None => texture_export::save_png(level, output),
        Some("tga") => texture_export::save_tga(level, output),
        Some("exr") => texture_export::save_exr(level, output),
        Some(other) => bail!("unsupported output extension .{other} (use .png, .tga, or .exr)"),
    }
    .with_context(|| format!("failed to write {}", output.display()))
}

/// Writes one mip level as PNG/TGA/EXR (by `output`'s extension).
/// For multi-layer textures (`Cube`, `Array2D`), layer 0 is written to `output`
/// and each layer `i` is also written as `<stem>_{face|layer}{i}.{ext}`.
fn write_mip(
    texture: &IrTexture,
    output: &Path,
    mip: usize,
    guard: &mut OutputGuard,
) -> anyhow::Result<()> {
    let level = texture.mips.get(mip).ok_or_else(|| {
        anyhow!(
            "mip level {mip} out of range: texture has {} level(s)",
            texture.mips.len()
        )
    })?;

    save_mip_image(level, output, guard)?;

    let layer_count = texture.layer_count();
    if layer_count > 1 {
        let stem = output
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("texture");
        let ext = output.extension().and_then(|e| e.to_str()).unwrap_or("png");
        let kind_tag = layer_tag(texture);
        let parent = output.parent().unwrap_or_else(|| Path::new(""));
        for layer_idx in 0..layer_count {
            if let Some(layer_mip) = texture.layer_mips(layer_idx).and_then(|ms| ms.get(mip)) {
                let layer_path = parent.join(format!("{stem}_{kind_tag}{layer_idx}.{ext}"));
                save_mip_image(layer_mip, &layer_path, guard)?;
            }
        }
    }

    println!(
        "Exported {}: {}x{} ({} mip level(s), {} layer(s))",
        output.display(),
        level.width,
        level.height,
        texture.mips.len(),
        layer_count,
    );
    Ok(())
}

fn export_all(
    package: &Package,
    raw: &[u8],
    dir: &Path,
    mip: usize,
    guard: &mut OutputGuard,
) -> anyhow::Result<()> {
    let textures =
        assets::texture::read_all_textures(package, raw).context("failed to read textures")?;
    if textures.is_empty() {
        if let Some(msg) = procedural_only_message(package) {
            bail!("{msg}");
        }
        bail!("no Texture exports found in package");
    }

    write_all_mips(textures.iter(), dir, mip, guard)
}

fn write_all_mips<'a>(
    textures: impl IntoIterator<Item = &'a IrTexture>,
    dir: &Path,
    mip: usize,
    guard: &mut OutputGuard,
) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("failed to create {}", dir.display()))?;

    let mut used_names = std::collections::HashSet::new();
    let mut count = 0;
    for (index, tex) in textures.into_iter().enumerate() {
        if tex.mips.is_empty() {
            continue;
        }
        let stem = unique_stem(&tex.name, index, tex, &mut used_names);
        let path = dir.join(format!("{stem}.png"));
        let target_mip = mip.min(tex.mips.len().saturating_sub(1));
        write_mip(tex, &path, target_mip, guard)?;
        count += 1;
    }
    println!("Exported {count} texture(s) to {}", dir.display());
    Ok(())
}

fn export_all_ue3(
    package: &Package,
    raw: &[u8],
    dir: &Path,
    mip: usize,
    guard: &mut OutputGuard,
) -> anyhow::Result<()> {
    export_all_texture2d(
        package,
        dir,
        mip,
        guard,
        " (streamed in .tfc, empty, or unsupported format)",
        |idx| assets::ue3::texture::read_texture(raw, package, idx).map_err(anyhow::Error::from),
    )
}

fn export_all_ue45(
    lp: &unrealizer_core::archive::LoadedPackage,
    dir: &Path,
    mip: usize,
    guard: &mut OutputGuard,
) -> anyhow::Result<()> {
    export_all_texture2d(&lp.package, dir, mip, guard, "", |idx| {
        lp.read_texture(&lp.package.exports[idx])
            .map_err(anyhow::Error::from)
    })
}

fn export_all_texture2d<F>(
    package: &Package,
    dir: &Path,
    mip: usize,
    guard: &mut OutputGuard,
    skip_note: &str,
    mut read_fn: F,
) -> anyhow::Result<()>
where
    F: FnMut(usize) -> anyhow::Result<IrTexture>,
{
    use std::collections::HashSet;
    use unrealizer_core::assets::common::export_class_name;

    let indices: Vec<usize> = package
        .exports
        .iter()
        .enumerate()
        .filter(|(_, e)| is_texture2d_class(&export_class_name(package, e)))
        .map(|(i, _)| i)
        .collect();
    if indices.is_empty() {
        bail!("no Texture2D exports found in package");
    }

    let mut used_names = HashSet::new();
    let mut ok = 0usize;
    let mut skipped = 0usize;
    let mut clamped = 0usize;
    let mut dir_created = false;
    let mut last_err = None;
    for (seq, idx) in indices.into_iter().enumerate() {
        let name = &package.exports[idx].object_name;
        match read_fn(idx) {
            Ok(tex) => {
                if tex.mips.is_empty() {
                    skipped += 1;
                    last_err = Some(format!("{name}: no mip levels"));
                    continue;
                }
                if !dir_created {
                    std::fs::create_dir_all(dir)
                        .with_context(|| format!("failed to create {}", dir.display()))?;
                    dir_created = true;
                }
                let stem = unique_stem(&tex.name, seq, &tex, &mut used_names);
                let path = dir.join(format!("{stem}.png"));
                let target_mip = mip.min(tex.mips.len() - 1);
                if target_mip != mip {
                    clamped += 1;
                }
                write_mip(&tex, &path, target_mip, guard)?;
                ok += 1;
            }
            Err(e) => {
                skipped += 1;
                last_err = Some(format!("{name}: {e}"));
            }
        }
    }
    if ok == 0 {
        if let Some(err) = last_err {
            bail!("no Texture2D could be exported ({skipped} skipped; last error: {err})");
        }
        bail!("no Texture2D could be exported");
    }
    if clamped > 0 {
        println!("Note: clamped --mip {mip} to lowest available mip on {clamped} texture(s)");
    }
    if skipped > 0 {
        println!(
            "Exported {ok} texture(s) to {} ({skipped} skipped{skip_note})",
            dir.display()
        );
    } else {
        println!("Exported {ok} texture(s) to {}", dir.display());
    }
    Ok(())
}

fn resolve_export(package: &Package, object: &str) -> anyhow::Result<usize> {
    if let Ok(index) = object.parse::<usize>() {
        if index < package.exports.len() {
            return Ok(index);
        }
    }
    // One name can cover a Class, Mesh, Palette and Texture (1997 Unreal
    // alphas): prefer the texture.
    let lookup = |exact: bool| {
        let named = |e: &unrealizer_core::package::ExportEntry| {
            if exact {
                e.object_name == object
            } else {
                e.object_name.eq_ignore_ascii_case(object)
            }
        };
        package
            .exports
            .iter()
            .position(|e| {
                named(e)
                    && unrealizer_core::assets::common::export_class_name(package, e)
                        .ends_with("Texture")
            })
            .or_else(|| package.exports.iter().position(named))
    };
    lookup(true).or_else(|| lookup(false)).ok_or_else(|| {
        anyhow!("no export named {object:?} in this package (try `unrealizer list`)")
    })
}

/// Explain when a UE1/UE2 package holds only runtime-generated effect textures
/// or material wrapper objects and zero bitmap `Texture` exports.
fn procedural_only_message(package: &Package) -> Option<String> {
    let mut proc_classes = Vec::new();
    let mut mat_classes = Vec::new();
    for e in &package.exports {
        let cname = unrealizer_core::assets::common::export_class_name(package, e);
        if cname.eq_ignore_ascii_case("Texture") {
            return None;
        }
        if matches!(
            cname.as_str(),
            "FireTexture"
                | "WetTexture"
                | "WaterTexture"
                | "WaveTexture"
                | "IceTexture"
                | "FractalTexture"
        ) && !proc_classes.contains(&cname)
        {
            proc_classes.push(cname);
        } else if matches!(
            cname.as_str(),
            "FinalBlend"
                | "Shader"
                | "Combiner"
                | "ColorModifier"
                | "TexCoordSource"
                | "TexEnvMap"
                | "TexMatrix"
                | "TexOscillator"
                | "TexPanner"
                | "TexRotator"
                | "TexScaler"
                | "FadeColor"
                | "ConstantColor"
                | "ConstantMaterial"
                | "VertexColor"
        ) && !mat_classes.contains(&cname)
        {
            mat_classes.push(cname);
        }
    }
    if !proc_classes.is_empty() {
        Some(format!(
            "this package holds only runtime effect textures ({}), which have no stored pixel data to export",
            proc_classes.join(", ")
        ))
    } else if !mat_classes.is_empty() {
        Some(format!(
            "this package holds only material wrappers ({}), which reference textures in other packages rather than storing bitmap data",
            mat_classes.join(", ")
        ))
    } else {
        None
    }
}

/// Make an export name filesystem-safe (texture object names are normally
/// already safe, e.g. `t_blue`; fall back to a positional name if empty).
fn sanitize_name(name: &str, index: usize) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '_' || c == '-' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let cleaned = unrealizer_core::export::gltf::windows_safe_stem(&cleaned);
    if cleaned.is_empty() {
        format!("texture_{index}")
    } else {
        cleaned
    }
}

fn layer_tag(texture: &IrTexture) -> &'static str {
    match texture.kind {
        TextureKind::Cube => "face",
        TextureKind::Array2D | TextureKind::Tex2D => "layer",
    }
}

fn unique_stem(
    name: &str,
    index: usize,
    texture: &IrTexture,
    used: &mut std::collections::HashSet<String>,
) -> String {
    let base = sanitize_name(name, index);
    let mut stem = base.clone();
    let layers = texture.layer_count();
    let tag = layer_tag(texture);
    for suffix in 1usize.. {
        let key = stem.to_ascii_lowercase();
        let generated = (0..if layers > 1 { layers } else { 0 }).map(|i| format!("{key}_{tag}{i}"));
        if !used.contains(&key) && generated.clone().all(|s| !used.contains(&s)) {
            used.extend(generated);
            used.insert(key);
            break;
        }
        stem = format!("{base}_{suffix}");
    }
    stem
}

#[cfg(test)]
mod tests {
    use super::{unique_stem, OutputGuard};
    use std::collections::HashSet;

    #[test]
    fn legacy_lookup_prefers_exact_then_ignores_case() {
        use unrealizer_core::package::{fixtures::minimal_compact_package, Package};
        let mut pkg =
            Package::parse(&minimal_compact_package(68, false, "Texture", "Skin")).unwrap();
        assert_eq!(super::resolve_export(&pkg, "sKiN").unwrap(), 0);
        let mut exact = pkg.exports[0].clone();
        exact.object_name = "sKiN".into();
        pkg.exports.push(exact);
        assert_eq!(super::resolve_export(&pkg, "sKiN").unwrap(), 1);
    }

    #[test]
    fn damaged_texture_keeps_decode_reason() {
        use unrealizer_core::package::{fixtures::minimal_compact_package, Package};
        let mut pkg =
            Package::parse(&minimal_compact_package(68, false, "Texture", "Skin")).unwrap();
        pkg.exports[0].serial_offset = 0;
        for name in [None, Some("Skin")] {
            let err = super::select_texture(&pkg, &[], None, None, name).unwrap_err();
            assert!(
                err.to_string()
                    .starts_with("failed to decode texture Skin: "),
                "{err:#}"
            );
        }
    }

    #[test]
    fn unique_stem_avoids_overwriting_prebuilt_suffixed_names() {
        let mut used = HashSet::new();
        let tex = super::IrTexture::new("Tex");
        assert_eq!(unique_stem("Tex_1", 0, &tex, &mut used), "Tex_1");
        assert_eq!(unique_stem("Tex", 1, &tex, &mut used), "Tex");
        assert_eq!(unique_stem("tex", 2, &tex, &mut used), "tex_2");
        assert_eq!(unique_stem("Tex", 3, &tex, &mut used), "Tex_3");
        assert_eq!(used.len(), 4);
    }

    #[test]
    fn layered_names_reserved_in_both_orders() {
        use super::{IrTexture, IrTextureMip, TextureKind};
        let plain = IrTexture::new("Plain");
        for (kind, tag) in [(TextureKind::Cube, "face"), (TextureKind::Array2D, "layer")] {
            let mut tex = IrTexture::new("Sky");
            tex.kind = kind;
            for i in 0..6 {
                tex.push_layer(vec![IrTextureMip::new(1, 1, vec![i; 4]).unwrap()])
                    .unwrap();
            }
            let part = format!("sky_{tag}1");
            let mut used = HashSet::new();
            assert_eq!(unique_stem("Sky", 0, &tex, &mut used), "Sky");
            assert_eq!(
                unique_stem(&part, 1, &plain, &mut used),
                format!("{part}_1")
            );
            used.clear();
            assert_eq!(unique_stem(&part, 0, &plain, &mut used), part);
            assert_eq!(unique_stem("Sky", 1, &tex, &mut used), "Sky_1");
        }
    }

    #[test]
    fn texture_subclasses_are_read_as_textures() {
        use unrealizer_core::package::{fixtures::minimal_ue3_package, Package};
        for class in ["TextureFlipBook", "LightMapTexture2D"] {
            let mut pkg = Package::parse(&minimal_ue3_package(500, class, "Anim")).unwrap();
            pkg.exports[0].serial_offset = 0;
            // No data: it fails to decode instead of counting as "not a texture".
            assert!(super::select_texture(&pkg, &[], None, None, Some("Anim")).is_err());
        }
    }

    #[test]
    fn ue3_selects_first_decodable_texture() {
        use unrealizer_core::package::{fixtures::minimal_ue3_package, Package};
        let mut pkg = Package::parse(&minimal_ue3_package(500, "Texture2D", "First")).unwrap();
        for name in ["Format", "ByteProperty", "PF_DXT5"] {
            pkg.names.push(unrealizer_core::package::NameTableEntry {
                name: name.into(),
                ..Default::default()
            });
        }
        // NetIndex, Format=PF_DXT5, None, empty SourceArt, one inline 4x4 DXT5 block.
        let words: [i32; 26] = [
            0, 5, 0, 6, 0, 8, 0, 7, 0, 0, 0, 0, 0, 0, 0, 1, 0, 16, 16, -1, 0, 0, 0, 0, 4, 4,
        ];
        let data: Vec<_> = words.into_iter().flat_map(i32::to_le_bytes).collect();
        let mut valid = pkg.exports[0].clone();
        pkg.exports[0].serial_offset = data.len() as i64;
        valid.object_name = "Second".into();
        valid.serial_offset = 0;
        pkg.exports.push(valid);
        let (index, tex) = super::select_texture(&pkg, &data, None, None, None)
            .unwrap()
            .unwrap();
        assert_eq!((index, tex.width, tex.height), (1, 4, 4));
    }

    #[test]
    fn write_mip_emits_primary_and_per_layer_files_for_cube_and_array() {
        let dir =
            std::env::temp_dir().join(format!("unrealizer-export-layers-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        let mut cube = super::IrTexture::new("CubeTex");
        cube.kind = super::TextureKind::Cube;
        for f in 0..6u8 {
            cube.push_layer(vec![super::IrTextureMip::new(
                1,
                1,
                vec![f * 30, 10, 20, 255],
            )
            .unwrap()])
                .unwrap();
        }
        let cube_out = dir.join("cube.png");
        super::write_mip(&cube, &cube_out, 0, &mut OutputGuard::default()).unwrap();
        assert!(cube_out.exists());
        for f in 0..6 {
            assert!(dir.join(format!("cube_face{f}.png")).exists());
        }

        let mut arr = super::IrTexture::new("ArrTex");
        arr.kind = super::TextureKind::Array2D;
        for s in 0..3u8 {
            arr.push_layer(vec![super::IrTextureMip::new(
                1,
                1,
                vec![s * 50, 0, 0, 255],
            )
            .unwrap()])
                .unwrap();
        }
        let arr_out = dir.join("arr.png");
        super::write_mip(&arr, &arr_out, 0, &mut OutputGuard::default()).unwrap();
        assert!(arr_out.exists());
        for s in 0..3 {
            assert!(dir.join(format!("arr_layer{s}.png")).exists());
        }

        std::fs::remove_dir_all(&dir).ok();
    }
}
