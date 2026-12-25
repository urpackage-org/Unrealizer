// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Subprocess runner, output-directory sandboxing, temp JSON staging, and PNG encoding.

use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use anyhow::{bail, Context};
use base64::Engine as _;
use serde_json::{json, Value};

use super::McpConfig;

const MAX_PIPE_BYTES: usize = 4 * 1024 * 1024;
const MAX_PNG_BYTES: u64 = 16 * 1024 * 1024;
static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

pub fn next_seq() -> u64 {
    TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
}

#[derive(Debug, Clone, Default)]
pub struct UeGlobalOpts {
    pub ue: Option<String>,
    pub game: Option<String>,
    pub usmap: Option<String>,
    pub aes_key: Option<String>,
}

impl UeGlobalOpts {
    pub fn from_args(args: &Value) -> Self {
        Self {
            ue: args.get("ue").and_then(Value::as_str).map(str::to_string),
            game: args.get("game").and_then(Value::as_str).map(str::to_string),
            usmap: args
                .get("usmap")
                .and_then(Value::as_str)
                .map(str::to_string),
            aes_key: args
                .get("aes_key")
                .and_then(Value::as_str)
                .map(str::to_string),
        }
    }

    pub fn with_overrides(&self, args: &Value) -> Self {
        let opts = Self::from_args(args);
        Self {
            ue: opts.ue.or_else(|| self.ue.clone()),
            game: opts.game.or_else(|| self.game.clone()),
            usmap: opts.usmap.or_else(|| self.usmap.clone()),
            aes_key: opts.aes_key.or_else(|| self.aes_key.clone()),
        }
    }

    pub fn push_cli_args(&self, out: &mut Vec<String>) {
        if let Some(ue) = &self.ue {
            out.push(format!("--ue={ue}"));
        }
        if let Some(game) = &self.game {
            out.push(format!("--game={game}"));
        }
        if let Some(usmap) = &self.usmap {
            out.push(format!("--usmap={usmap}"));
        }
        if let Some(key) = &self.aes_key {
            out.push(format!("--aes-key={key}"));
        }
    }
}

#[derive(Debug)]
pub struct RunOutput {
    pub status_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

/// Resolve an output path, sandboxing relative and default outputs inside `cfg.output_dir`
/// unless `--allow-write-anywhere` was passed at server startup.
pub fn resolve_output_path(
    cfg: &McpConfig,
    requested: Option<&str>,
    default_name: &str,
) -> anyhow::Result<PathBuf> {
    std::fs::create_dir_all(&cfg.output_dir).with_context(|| {
        format!(
            "failed to create MCP output directory {}",
            cfg.output_dir.display()
        )
    })?;
    let base_canon = std::fs::canonicalize(&cfg.output_dir).with_context(|| {
        format!(
            "failed to canonicalize MCP output directory {}",
            cfg.output_dir.display()
        )
    })?;

    let req_opt = requested.map(str::trim).filter(|s| !s.is_empty());
    let candidate = match req_opt {
        None => cfg.output_dir.join(default_name),
        Some(raw) => {
            let p = PathBuf::from(raw);
            if p.is_absolute() {
                p
            } else {
                cfg.output_dir.join(p)
            }
        }
    };

    if cfg.allow_write_anywhere {
        return Ok(candidate);
    }

    if candidate
        .strip_prefix(&cfg.output_dir)
        .unwrap_or(&candidate)
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        bail!(
            "output path `{}` cannot contain `..` while sandboxed to `--output-dir`",
            candidate.display()
        );
    }

    // Use `symlink_metadata` so dangling symlinks are detected instead of falling through.
    if std::fs::symlink_metadata(&candidate).is_ok() {
        let canon = std::fs::canonicalize(&candidate).with_context(|| {
            format!(
                "output path `{}` is an unreadable or dangling symlink inside `--output-dir`",
                candidate.display()
            )
        })?;
        if !canon.starts_with(&base_canon) {
            bail!(
                "output path `{}` resolves outside `--output-dir` ({}); pass `--allow-write-anywhere` to permit external writes",
                candidate.display(),
                base_canon.display()
            );
        }
        return Ok(candidate);
    }

    let mut cur = candidate.parent();
    let mut checked = false;
    while let Some(dir) = cur {
        if dir.as_os_str().is_empty() {
            break;
        }
        if std::fs::symlink_metadata(dir).is_ok() {
            let canon = std::fs::canonicalize(dir).with_context(|| {
                format!(
                    "ancestor `{}` is an unreadable or dangling symlink",
                    dir.display()
                )
            })?;
            if !canon.starts_with(&base_canon) {
                bail!(
                    "output path `{}` resolves outside `--output-dir` ({}); pass `--allow-write-anywhere` to permit external writes",
                    candidate.display(),
                    base_canon.display()
                );
            }
            checked = true;
            break;
        }
        cur = dir.parent();
    }
    if !checked {
        bail!(
            "output path `{}` has no valid ancestor inside `--output-dir` ({})",
            candidate.display(),
            base_canon.display()
        );
    }

    Ok(candidate)
}

// Staging changes the base directory used by the map and recipe readers.
fn resolve_inline_paths(value: &mut Value, cwd: &Path) {
    let resolve = |value: &mut Value| {
        if let Value::String(s) = value {
            let path = Path::new(s);
            if path.is_relative() && unrealizer_core::recipe_file::split_game_path(path).is_none() {
                let full = cwd.join(path);
                if full.is_file() {
                    *s = full.display().to_string();
                }
            }
        }
    };
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                match (key.as_str(), child) {
                    ("package", v) => resolve(v),
                    ("skins", Value::Array(skins)) => skins.iter_mut().for_each(resolve),
                    (_, v) => resolve_inline_paths(v, cwd),
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|v| resolve_inline_paths(v, cwd)),
        _ => {}
    }
}

/// Write inline JSON (`recipe_json` or `project_json`) into `<output_dir>/_mcp_tmp/`.
pub fn write_temp_json(cfg: &McpConfig, prefix: &str, value: &Value) -> anyhow::Result<PathBuf> {
    let mut resolved;
    let value = match prefix {
        "map-project" | "mix-recipe" | "print-recipe" | "check-recipe" => {
            resolved = value.clone();
            resolve_inline_paths(&mut resolved, &std::env::current_dir()?);
            &resolved
        }
        _ => value,
    };
    let dir = cfg.output_dir.join("_mcp_tmp");
    std::fs::create_dir_all(&dir)?;
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let path = dir.join(format!("{prefix}-{}-{seq}.json", std::process::id()));
    let bytes = serde_json::to_vec_pretty(value)?;
    std::fs::write(&path, bytes)?;
    Ok(path)
}

/// Read `path` up to `MAX_PNG_BYTES` and encode as an MCP `image/png` content item.
pub fn encode_png_content(path: &Path) -> anyhow::Result<Value> {
    let meta = std::fs::metadata(path)
        .with_context(|| format!("missing rendered PNG at {}", path.display()))?;
    if meta.len() > MAX_PNG_BYTES {
        bail!(
            "PNG {} is too large ({} bytes > {MAX_PNG_BYTES} byte cap)",
            path.display(),
            meta.len()
        );
    }
    let bytes =
        std::fs::read(path).with_context(|| format!("failed to read PNG at {}", path.display()))?;
    let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
    Ok(json!({
        "type": "image",
        "data": b64,
        "mimeType": "image/png",
    }))
}

fn read_capped<R: Read + Send + 'static>(
    mut pipe: R,
    reject_overflow: bool,
) -> std::thread::JoinHandle<anyhow::Result<Vec<u8>>> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        pipe.by_ref()
            .take(MAX_PIPE_BYTES as u64)
            .read_to_end(&mut buf)?;
        // Keep draining so a full pipe cannot block the child before it exits.
        let excess = std::io::copy(&mut pipe, &mut std::io::sink())?;
        if reject_overflow && excess > 0 {
            bail!("Output exceeded the 4 MiB limit. Narrow the query with --filter, --class or pagination where available.");
        }
        Ok(buf)
    })
}

fn kill_child_tree(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        let pid = child.id() as libc::pid_t;
        if pid > 0 {
            // SAFETY: child was spawned in its own process group via `.process_group(0)`.
            unsafe {
                libc::killpg(pid, libc::SIGKILL);
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Run the current `unrealizer` binary directly (never via a shell) with global
/// options placed before `subcommand_args`, draining pipes concurrently and
/// enforcing `cfg.timeout`.
pub fn run_unrealizer(
    subcommand_args: &[String],
    ue_opts: &UeGlobalOpts,
    cfg: &McpConfig,
) -> anyhow::Result<RunOutput> {
    let exe = std::env::current_exe().context("failed to locate current unrealizer executable")?;
    let mut full_args = Vec::new();
    ue_opts.push_cli_args(&mut full_args);
    full_args.extend(subcommand_args.iter().cloned());

    let mut cmd = Command::new(&exe);
    cmd.args(&full_args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    let mut child = cmd
        .spawn()
        .with_context(|| format!("failed to spawn {}", exe.display()))?;

    let out_handle = child.stdout.take().map(|pipe| read_capped(pipe, true));
    let err_handle = child.stderr.take().map(|pipe| read_capped(pipe, false));

    let timeout = cfg.timeout.min(std::time::Duration::from_secs(86_400));
    let deadline = Instant::now()
        .checked_add(timeout)
        .unwrap_or_else(Instant::now);
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {}
            Err(e) => {
                kill_child_tree(&mut child);
                if let Some(h) = out_handle {
                    let _ = h.join();
                }
                if let Some(h) = err_handle {
                    let _ = h.join();
                }
                return Err(e.into());
            }
        }
        if Instant::now() >= deadline {
            timed_out = true;
            kill_child_tree(&mut child);
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };

    let stdout = out_handle.and_then(|h| h.join().ok());
    let stderr = err_handle.and_then(|h| h.join().ok());
    let stdout_bytes = stdout.context("stdout reader failed")??;
    let stderr_bytes = stderr.context("stderr reader failed")??;

    Ok(RunOutput {
        status_code: status.and_then(|s| s.code()).unwrap_or(-1),
        stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
        timed_out,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn inline_projects_and_recipes_use_existing_local_files() {
        let dir = std::env::temp_dir().join(format!("mcp-inline-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("Props.usx"), b"mesh").unwrap();
        std::fs::write(dir.join("Skin.utx"), b"texture").unwrap();
        let mut data = json!({
            "items": [{"package":"Props.usx"}],
            "sources": {"body":{"package":"Props.usx", "skins":["Skin.utx","missing.utx","ut2004:Skin.utx"]}}
        });
        resolve_inline_paths(&mut data, &dir);
        assert_eq!(data["items"][0]["package"], json!(dir.join("Props.usx")));
        let body = &data["sources"]["body"];
        assert_eq!(body["package"], json!(dir.join("Props.usx")));
        assert_eq!(
            body["skins"],
            json!([dir.join("Skin.utx"), "missing.utx", "ut2004:Skin.utx"])
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn stdout_limit_accepts_exact_fit_and_rejects_one_extra_byte() {
        let read = |size| {
            read_capped(Cursor::new(vec![b'x'; size]), true)
                .join()
                .unwrap()
        };
        assert_eq!(read(MAX_PIPE_BYTES).unwrap().len(), MAX_PIPE_BYTES);
        let err = read(MAX_PIPE_BYTES + 1).unwrap_err();
        let reply = super::super::tools::err_text(err.to_string());
        assert_eq!(reply["isError"], true);
        let text = reply["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("4 MiB") && text.contains("--filter"));
    }
}
