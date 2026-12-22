// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
use std::io::Write;
use std::path::Path;

use anyhow::Context;
use serde::Serialize;
use unrealizer_core::assets::golem_agent::{
    gal_actions, read_gem_agent, read_gem_scripts, resolve_actions, GalAction, GemScripts,
    ResolvedScript,
};

#[derive(Serialize)]
struct AgentJson<'a> {
    source: Option<&'a str>,
    gal_actions: Vec<GalAction<'a>>,
    scripts: Option<GemScripts>,
    actions: Vec<ResolvedScript>,
}

pub fn run(file: &Path, source_out: Option<&Path>, json: bool) -> anyhow::Result<()> {
    let raw = std::fs::read(file).with_context(|| format!("failed to read {}", file.display()))?;
    let source = read_gem_agent(&raw)?;
    let scripts = read_gem_scripts(&raw)?;
    if let Some(path) = source_out {
        let text = source
            .as_deref()
            .context("no local GemAgent source to extract")?;
        if path
            .canonicalize()
            .is_ok_and(|p| Some(p) == file.canonicalize().ok())
        {
            anyhow::bail!("--source-out must differ from the input file");
        }
        // Undo the reader's Latin-1 mapping to preserve the original bytes and CRLF.
        let bytes: Vec<u8> = text.chars().map(|c| c as u8).collect();
        std::fs::write(path, bytes)
            .with_context(|| format!("failed to write {}", path.display()))?;
    }

    if json {
        let actions = scripts.as_ref().map(resolve_actions).unwrap_or_default();
        let mut stdout = std::io::stdout().lock();
        serde_json::to_writer_pretty(
            &mut stdout,
            &AgentJson {
                source: source.as_deref(),
                gal_actions: source.as_deref().map(gal_actions).unwrap_or_default(),
                scripts,
                actions,
            },
        )?;
        stdout.write_all(b"\n")?;
        return Ok(());
    }

    println!("Golem agent: {}", file.display());
    match source {
        Some(text) => println!(
            "  GAL: {} bytes, {} lines",
            text.chars().count(),
            text.lines().count()
        ),
        None => println!("  No local GemAgent source"),
    }
    if let Some(path) = source_out {
        println!("  Wrote {}", path.display());
    }
    match scripts {
        Some(s) => println!(
            "  {} scripts, {} items ({} disabled), {} parameters, {} values",
            s.scripts.len(),
            s.items.len(),
            s.items.iter().filter(|i| i.flags & 1 != 0).count(),
            s.params.len(),
            s.values.len()
        ),
        None => println!("  No local GemScripts"),
    }
    Ok(())
}
