//! Convert assets between engines/formats.
//!
//! v1: thin dispatcher that validates inputs, calls into the library per target,
//! and writes a conversion report. Real target-package writers are added per
//! engine under `unrealizer_core::convert::<target>`.

use std::path::Path;

use anyhow::{bail, Context};
use std::io::Write;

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

fn supported_targets() -> &'static [(&'static str, &'static str)] {
    &[
        ("gltf", "glTF 2.0 (character/mesh interchange)"),
        ("fbx", "FBX 7.4 (mesh interchange)"),
        ("png", "PNG texture export"),
        ("ue45", "UE4/UE5-style package (first modern hub writer)"),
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
        .map(|d: &&str| *d)
        .ok_or_else(|| {
            let names = supported_target_names().join(", ");
            format!("unknown target `{target}`; supported: {names}")
        })
}

pub fn run(
    source: &Path,
    asset: Option<&str>,
    target: &str,
    _output: &Path,
    report_path: Option<&Path>,
    json: bool,
) -> anyhow::Result<()> {
    let target_desc = describe_target(target).map_err(|e| anyhow::anyhow!("{e}"))?;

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
        "gltf" => {
            bail!("gltf conversion is exposed via `export` for characters and `export-mesh` / `export-mesh3d` for meshes; use `unrealizer export --help`")
        }
        "fbx" => {
            bail!("fbx conversion is exposed via `export-mesh` for standalone meshes; use `unrealizer export-mesh --help`")
        }
        "png" => {
            bail!("png texture export is exposed via `export-texture`; use `unrealizer export-texture --help`")
        }
        "ue45" => {
            // First modern-hub writer: try to load the package and route the
            // first export through the library. If we cannot resolve a concrete
            // IR asset in this commit, return a clear not-implemented note.
            let mut warnings: Vec<String> = Vec::new();
            let mut errors: Vec<String> = Vec::new();
            let mut resolved: Option<ConvertedPackage> = None;

            // Try to open the package with its raw bytes, because the
            // texture/material readers need the byte stream.
            let (pkg, raw) = match std::fs::read(source) {
                Ok(data) => match unrealizer_core::package::Package::parse(&data) {
                    Ok(p) => (p, data),
                    Err(_) => {
                        errors.push(format!("unable to parse package {}", source.display()));
                        return Err(anyhow::anyhow!(
                            "unable to parse source package; check that it is a valid Unreal package"
                        ));
                    }
                },
                Err(_) => {
                    errors.push(format!("unable to read source file {}", source.display()));
                    return Err(anyhow::anyhow!(
                        "unable to read source file; check the path"
                    ));
                }
            };

            let routed = asset.map(str::to_string).or_else(|| {
                pkg.exports.iter().find_map(|e| {
                    pkg.texture_by_name(&e.object_name, &raw)
                        .ok()
                        .map(|_| e.object_name.clone())
                })
            });
            if let Some(name) = routed.as_deref() {
                // Attach provenance from the parsed source package before we hand
                // the IR asset off to the target writer, so the output surface
                // (JSON / report) can describe where the converted asset came from
                // in the same shape `browse`/`info` already expose.
                let provenance = Provenance::from_package(source.display().to_string(), &pkg, name);

                if let Ok(texture) = pkg.texture_by_name(name, &raw) {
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

            let (pkg, msgs) = if let Some(p) = resolved {
                (Some(p), warnings)
            } else {
                (
                    None,
                    vec![
                        "UE4/UE5 package writer is a v1 target and is not implemented yet. See PROGRESS.md.".into(),
                    ],
                )
            };
            (
                "unimplemented_or_partial",
                pkg.as_ref().map(|_| _output),
                msgs,
                pkg,
            )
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
            &report_obj,
        );
    }

    if let Some(ref p) = pkg {
        if !p.errors.is_empty() {
            anyhow::bail!("conversion had errors");
        }
        if let Some(out_path) = output_path {
            let written = p.write_to(out_path)?;
            report_obj
                .needs_editor_steps
                .push(format!("written: {}", written.display()));
        }
    }

    if let Some(report_path) = report_path {
        serde_json::to_writer_pretty(
            std::fs::File::create(report_path)
                .with_context(|| format!("failed to create report {}", report_path.display()))?,
            &report_obj,
        )?;
    }

    Ok(())
}

fn printer(
    source: &Path,
    target: &str,
    asset: Option<&str>,
    status: &str,
    output: &Option<String>,
    report: &Option<String>,
    warnings: &[String],
    errors: &[String],
    report_obj: &ConversionReport,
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
    if !report_obj.needs_editor_steps.is_empty() {
        println!("\nneeds editor steps:");
        for s in &report_obj.needs_editor_steps {
            println!("  - {s}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supported_targets_lists_the_v1_targets() {
        let names: Vec<_> = supported_targets().iter().map(|(t, _)| *t).collect();
        assert!(names.contains(&"gltf"));
        assert!(names.contains(&"fbx"));
        assert!(names.contains(&"ue45"));
        assert!(names.contains(&"png"));
    }

    #[test]
    fn describe_target_rejects_unknown() {
        let err = describe_target("ue5").unwrap_err();
        assert!(err.contains("unknown target `ue5`"));
        assert!(err.contains("png"));
    }
}
