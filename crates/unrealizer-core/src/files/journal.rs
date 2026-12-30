// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors

//! Durable export batch records in the user's state directory.

use std::fs::{self, File, OpenOptions};
use std::io::{Error, ErrorKind, Result};
use std::path::{Path, PathBuf};

use super::{finish_batch, replace, temp_path, StagedFile};

pub(super) struct Registry {
    root: PathBuf,
    _lock: File,
}

impl Registry {
    pub(super) fn open() -> Result<Self> {
        #[cfg(test)]
        let root = test_root();
        #[cfg(not(test))]
        let root = {
            let state = state_dir()?;
            fs::create_dir_all(&state)?;
            let app = state.join("unrealizer");
            // The viewer may already have created this directory for logs.
            // Only the journal subdirectory needs to be owner-readable.
            create_state_dir(&app, 0o022)?;
            app.join("exports")
        };
        create_state_dir(&root, 0o077)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(root.join("lock"))?;
        lock.lock()?;
        Ok(Self { root, _lock: lock })
    }

    pub(super) fn recover(&self, targets: &[&Path]) -> Result<()> {
        for record in fs::read_dir(&self.root)? {
            let record = record?;
            let path = record.path();
            if journal_state(&path).is_none() || !record.file_type()?.is_file() {
                continue;
            }
            let entries: Vec<StagedFile> = File::open(&path)
                .and_then(|file| serde_json::from_reader(file).map_err(Error::from))
                .map_err(|err| journal_error(&path, err))?;
            if entries.iter().any(|entry| {
                targets
                    .iter()
                    .any(|target| same_target(&entry.target, target))
            }) {
                self.finish(&path, &entries)?;
            }
        }
        Ok(())
    }

    pub(super) fn begin(&self, entries: &[StagedFile]) -> Result<PathBuf> {
        let (temp, mut file, pending) = loop {
            let temp = temp_path(&self.root, "tmp");
            let pending = temp.with_extension("pending");
            if pending.try_exists()? || temp.with_extension("committed").try_exists()? {
                continue;
            }
            match OpenOptions::new().write(true).create_new(true).open(&temp) {
                Ok(file) => break (temp, file, pending),
                Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(journal_error(&temp, err)),
            }
        };
        let written = serde_json::to_vec(entries)
            .map_err(Error::from)
            .and_then(|bytes| std::io::Write::write_all(&mut file, &bytes))
            .and_then(|()| file.sync_all());
        drop(file);
        if let Err(err) = written.and_then(|()| replace::no_replace(&temp, &pending)) {
            if let Err(cleanup) = fs::remove_file(&temp) {
                if cleanup.kind() != ErrorKind::NotFound {
                    return Err(journal_error(
                        &temp,
                        Error::new(
                            err.kind(),
                            format!("{err}. Temporary file cleanup failed: {cleanup}"),
                        ),
                    ));
                }
            }
            return Err(journal_error(&pending, err));
        }
        sync_directory(&self.root).map_err(|err| journal_error(&pending, err))?;
        Ok(pending)
    }

    pub(super) fn mark_complete(&self, path: &mut PathBuf) -> Result<()> {
        let committed = path.with_extension("committed");
        replace::no_replace(path, &committed).map_err(|err| journal_error(path, err))?;
        *path = committed;
        sync_directory(&self.root).map_err(|err| journal_error(path, err))
    }

    pub(super) fn finish(&self, path: &Path, entries: &[StagedFile]) -> Result<()> {
        let committed = journal_state(path).ok_or_else(|| {
            journal_error(
                path,
                Error::new(ErrorKind::InvalidInput, "unrecognized journal state"),
            )
        })?;
        finish_batch(entries, committed)
            .and_then(|()| fs::remove_file(path))
            .and_then(|()| sync_directory(&self.root))
            .map_err(|err| journal_error(path, err))
    }
}

fn journal_state(path: &Path) -> Option<bool> {
    match path.extension()?.to_str()? {
        "pending" => Some(false),
        "committed" => Some(true),
        _ => None,
    }
}

fn journal_error(path: &Path, err: Error) -> Error {
    Error::new(
        err.kind(),
        format!("export journal {}: {err}", path.display()),
    )
}

#[cfg(not(windows))]
fn same_target(left: &Path, right: &Path) -> bool {
    left == right
}

#[cfg(windows)]
fn same_target(left: &Path, right: &Path) -> bool {
    left.as_os_str().eq_ignore_ascii_case(right.as_os_str())
        || left.to_string_lossy().to_lowercase() == right.to_string_lossy().to_lowercase()
}

#[cfg(not(test))]
fn state_dir() -> Result<PathBuf> {
    let absolute_env = |name| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    #[cfg(windows)]
    let dir = absolute_env("LOCALAPPDATA");
    #[cfg(not(windows))]
    let dir = absolute_env("XDG_STATE_HOME")
        .or_else(|| absolute_env("HOME").map(|home| home.join(".local/state")));
    dir.ok_or_else(|| {
        Error::new(
            ErrorKind::NotFound,
            "no absolute user state directory for export journals",
        )
    })
}

fn create_state_dir(path: &Path, _forbidden: u32) -> Result<()> {
    let created = match private_dir_builder().create(path) {
        Ok(()) => true,
        Err(err) if err.kind() == ErrorKind::AlreadyExists => false,
        Err(err) => return Err(err),
    };
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() {
        return Err(Error::new(
            ErrorKind::PermissionDenied,
            format!(
                "{} is not a private export journal directory",
                path.display()
            ),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & _forbidden != 0 {
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                format!("{} must be private to the current user", path.display()),
            ));
        }
    }
    if created {
        if let Some(parent) = path.parent() {
            sync_directory(parent)?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn private_dir_builder() -> fs::DirBuilder {
    use std::os::unix::fs::DirBuilderExt;

    let builder = fs::DirBuilder::new();
    #[cfg(unix)]
    let mut builder = builder;
    builder.mode(0o700);
    builder
}

#[cfg(not(unix))]
fn private_dir_builder() -> fs::DirBuilder {
    fs::DirBuilder::new()
}

#[cfg(unix)]
fn sync_directory(path: &Path) -> Result<()> {
    File::open(path)?.sync_all()
}

#[cfg(not(unix))]
fn sync_directory(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(test)]
pub(super) fn test_root() -> PathBuf {
    use std::sync::OnceLock;

    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        if let Some(path) = std::env::var_os("UNREALIZER_TEST_JOURNALS").map(PathBuf::from) {
            assert!(path.is_absolute(), "test journal root must be absolute");
            return path;
        }
        loop {
            let path = temp_path(&std::env::temp_dir(), "journals");
            // Reserve a directory exclusively, even if a stale run used this PID.
            match private_dir_builder().create(&path) {
                Ok(()) => return path,
                Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
                Err(err) => panic!("cannot reserve a test journal directory: {err}"),
            }
        }
    })
    .clone()
}
