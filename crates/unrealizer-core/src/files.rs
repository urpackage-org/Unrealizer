// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Writing files without losing the ones the user already has.
//!
//! [`write_atomic`] keeps the old file when a write fails. [`OutputGuard`]
//! stops a command from writing over its own input, over a game file, or over
//! another file it has just written.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::hash::Hasher;
use std::io::{Error, ErrorKind, Result, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::diagnose::is_package_path;

/// Game files that are not packages themselves, lower case: archives, the
/// parts of a cooked package, console streams and loose models.
const GAME_PART_EXTENSIONS: &[&str] = &[
    "pak", "utoc", "ucas", "sig", "uexp", "ubulk", "uptnl", "uz3", "umd", "lin", "gem", "tfc", "3d",
];

/// Writes `bytes` to `path`. The data goes to a temporary file next to it
/// first, so a full disk or a crash leaves the old file as it was.
///
/// A link is followed, and a file the user may not change stays an error.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let is_link = std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink());
    let target = if is_link {
        match std::fs::canonicalize(path) {
            Ok(target) => target,
            // The link points at nothing yet, so there is nothing to lose.
            Err(_) => return std::fs::write(path, bytes),
        }
    } else {
        path.to_path_buf()
    };
    let existing = match std::fs::metadata(&target) {
        Ok(meta) => Some(meta),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    if let Some(meta) = &existing {
        // A pipe or a device such as /dev/stdout can only be written in place.
        if !meta.is_file() {
            return std::fs::write(&target, bytes);
        }
        // A rename would also replace a read-only file.
        OpenOptions::new().write(true).open(&target)?;
    }

    let dir = match target.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let (tmp, mut file) = match create_temp(dir) {
        Ok(created) => created,
        // The file can be written but its folder can't take a new one.
        Err(_) if existing.is_some() => return write_in_place(&target, bytes),
        Err(e) => return Err(e),
    };
    if let Some(meta) = &existing {
        // Best effort: some network drives have no permissions to set.
        let _ = file.set_permissions(meta.permissions());
    }
    let written = file.write_all(bytes).and_then(|()| file.flush());
    drop(file);
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&tmp, &target) {
        let _ = std::fs::remove_file(&tmp);
        // Another program holds the file open, or it is a mount of its own.
        // It could be opened for writing, so write it in place.
        return if existing.is_some() {
            write_in_place(&target, bytes)
        } else {
            Err(e)
        };
    }
    Ok(())
}

/// Writes into an existing file, and puts the old bytes back when that fails.
fn write_in_place(path: &Path, bytes: &[u8]) -> Result<()> {
    let old = std::fs::read(path)?;
    std::fs::write(path, bytes).inspect_err(|_| {
        // They fitted before, so they normally fit again.
        let _ = std::fs::write(path, &old);
    })
}

fn temp_path(dir: &Path, kind: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    dir.join(format!(".unrealizer-{}-{n}.{kind}", std::process::id()))
}

fn create_temp(dir: &Path) -> Result<(PathBuf, fs::File)> {
    loop {
        let tmp = temp_path(dir, "tmp");
        match OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(file) => return Ok((tmp, file)),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
}

mod journal;
mod replace;
mod staging;

use serde::{Deserialize, Serialize};

/// Stages related output files before replacing any of their destinations.
/// Dropping an uncommitted batch removes its staged files.
#[derive(Debug, Default)]
pub struct StagedFiles {
    entries: Vec<StagedFile>,
    outputs: OutputGuard,
    tracker: Option<staging::Tracker>,
    isolated_root: Option<PathBuf>,
}

/// Keep the old and new files on the destination volume. The journal records
/// their identities before the first install. Nothing in an asset directory
/// is treated as a journal.
#[derive(Debug, Serialize, Deserialize)]
struct StagedFile {
    #[serde(with = "native_path")]
    target: PathBuf,
    #[serde(with = "native_path")]
    dir: PathBuf,
    parent_id: FileId,
    original: Option<FileState>,
    staged: FileState,
}

impl StagedFiles {
    /// Allocate a fresh private registry for tests in dependent crates.
    #[doc(hidden)]
    pub fn for_test() -> Result<Self> {
        Ok(Self {
            entries: Vec::new(),
            outputs: OutputGuard::default(),
            tracker: None,
            isolated_root: Some(private_dir(&std::env::temp_dir())?),
        })
    }

    fn registry(&self) -> Result<journal::Registry> {
        match &self.isolated_root {
            Some(root) => journal::Registry::open_in(root),
            None => journal::Registry::open(),
        }
    }

    /// Writes and syncs a temporary file beside the resolved destination.
    /// Its parent must exist, and a symbolic link must resolve to a file.
    pub fn stage(&mut self, path: &Path, bytes: &[u8]) -> Result<()> {
        let target = match fs::canonicalize(path) {
            Ok(target) => target,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                match fs::symlink_metadata(path) {
                    Err(e) if e.kind() == ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                    Ok(_) => return Err(e),
                }
                let name = path.file_name().ok_or(e)?;
                let parent = path
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or_else(|| Path::new("."));
                fs::canonicalize(parent)?.join(name)
            }
            Err(e) => return Err(e),
        };
        // Recovery must precede the snapshot, even when this is the first
        // export after restarting the application.
        {
            let registry = self.registry()?;
            registry.recover(&[&target])?;
            if self.tracker.is_none() {
                self.tracker = Some(staging::Tracker::start(&registry)?);
            }
        }
        let parent = target
            .parent()
            .ok_or_else(|| refuse("missing output parent".into()))?;
        let parent_id = directory_id(parent)?;
        writable_file(&target)?;
        let original = FileState::read(&target)?;
        let dir = private_dir(parent)?;
        let temporary = scratch(&target, &dir, "incoming");
        let written = (|| {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)?;
            let id = open_file_id(&file, &temporary)
                .ok_or_else(|| Error::other("cannot identify staged output"))?;
            self.tracker
                .as_mut()
                .unwrap()
                .record(&temporary, &parent_id, &id)?;
            if original.is_some() {
                set_permissions_if_different(&file, &fs::metadata(&target)?.permissions())?;
            }
            file.write_all(bytes)?;
            file.sync_all()?;
            // Windows finalizes the last-write time when the writer closes.
            drop(file);
            let file = fs::File::open(&temporary)?;
            let staged = FileState::from_bytes(id, &file, bytes)?;
            self.outputs.claim(target.clone())?;
            Ok(staged)
        })();
        let staged = written.map_err(|error: Error| {
            if let Err(cleanup) = remove_if_present(&temporary).and_then(|()| fs::remove_dir(&dir))
            {
                return Error::new(
                    error.kind(),
                    format!("{error}; could not clean {}: {cleanup}", dir.display()),
                );
            }
            error
        })?;
        self.entries.push(StagedFile {
            target,
            dir,
            parent_id,
            original,
            staged,
        });
        Ok(())
    }

    /// Commit in staging order. A pending journal rolls back. A committed
    /// journal only finishes cleanup, even if cleanup was interrupted.
    pub fn commit(mut self) -> Result<()> {
        if self.entries.is_empty() {
            return Ok(());
        }
        let registry = self.registry()?;
        registry.recover(
            &self
                .entries
                .iter()
                .map(|e| e.target.as_path())
                .collect::<Vec<_>>(),
        )?;
        // A damaged staging file isn't a displaced original. Leave it in
        // place and report it without creating an ambiguous recovery record.
        for entry in &self.entries {
            entry.check_parent()?;
            let path = entry.temporary();
            if !entry.staged.matches(&path)? {
                return Err(refuse(format!(
                    "staged output changed at {}",
                    path.display()
                )));
            }
            sync_dir(&entry.dir)?;
            sync_dir(entry.target.parent().unwrap())?;
        }
        let mut path = registry.begin(&self.entries)?;
        // After the journal is durable it owns the files, including on panic.
        let entries = std::mem::take(&mut self.entries);
        let installed: Result<()> = (|| {
            // The durable pending record takes over before any rename.
            self.tracker.take().unwrap().finish()?;
            for entry in &entries {
                entry.install().map_err(|error| {
                    Error::new(
                        error.kind(),
                        format!("could not write {}: {error}", entry.target.display()),
                    )
                })?;
                #[cfg(test)]
                checkpoint("installed", &entry.target);
            }
            for entry in &entries {
                entry.verify_install()?;
                sync_dir(&entry.dir)?;
                sync_dir(entry.target.parent().unwrap())?;
            }
            registry.mark_complete(&mut path)?;
            #[cfg(test)]
            checkpoint("committed", &entries[0].target);
            Ok(())
        })();
        // If the commit marker rename succeeded but its directory sync
        // failed, leave every backup in place until a successful retry.
        if installed.is_err() && path.extension().is_some_and(|ext| ext == "committed") {
            return installed.map_err(|e| {
                Error::new(
                    e.kind(),
                    format!("outputs written, commit sync failed, backups retained: {e}"),
                )
            });
        }
        match (installed, registry.finish(&path, &entries)) {
            (Err(e), Err(cleanup)) => Err(Error::new(e.kind(), format!("{e}; {cleanup}"))),
            (r, Ok(())) => r,
            (Ok(()), Err(e)) => Err(Error::other(format!(
                "outputs written but cleanup failed: {e}"
            ))),
        }
    }
}

fn finish_batch(entries: &[StagedFile], committed: bool) -> Result<()> {
    let mut errors = Vec::new();
    for entry in entries.iter().rev() {
        let result = if committed {
            entry.cleanup(true)
        } else {
            entry.restore()
        };
        if let Err(error) = result {
            if error.get_ref().is_some_and(|e| e.is::<SaveConflict>()) {
                // Preserve both versions without making every future export
                // rediscover the same conflict at this journal path.
                let saved = temp_path(entry.target.parent().unwrap(), "conflict");
                if replace::no_replace(&entry.dir, &saved).is_ok() {
                    let sync = sync_dir(saved.parent().unwrap());
                    errors.push(format!(
                        "{} changed during rollback, kept competing save and recovery files at {}",
                        entry.target.display(),
                        saved.display()
                    ));
                    if let Err(err) = sync {
                        errors.push(err.to_string());
                    }
                    continue;
                }
            }
            errors.push(format!(
                "{} (recovery files at {}): {error}",
                entry.target.display(),
                entry.dir.display()
            ));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(Error::other(errors.join("; ")))
    }
}

#[derive(Debug)]
struct SaveConflict(String);

impl std::fmt::Display for SaveConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SaveConflict {}

impl Drop for StagedFiles {
    fn drop(&mut self) {
        let mut retry = false;
        for entry in &self.entries {
            if let Err(error) = entry.cleanup(false) {
                // Retry unavailable volumes but leave changed bytes alone.
                retry |= error.kind() != ErrorKind::AlreadyExists || entry.check_parent().is_err();
                tracing::warn!(
                    "could not remove staged output {}: {error}",
                    entry.dir.display()
                );
            }
        }
        if let Some(tracker) = self.tracker.take().filter(|_| !retry) {
            if let Err(error) = tracker.finish() {
                tracing::warn!("could not retire staging record: {error}");
            }
        }
        if let Some(root) = &self.isolated_root {
            let _ = fs::remove_file(root.join("lock"));
            let _ = fs::remove_dir(root);
        }
    }
}

fn directory_id(path: &Path) -> Result<FileId> {
    if !fs::symlink_metadata(path)?.is_dir() {
        return Err(refuse(format!(
            "{} is no longer a directory",
            path.display()
        )));
    }
    #[cfg(windows)]
    let id = {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x02000000;
        let directory = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)?;
        open_file_id(&directory, path)
    };
    #[cfg(not(windows))]
    let id = file_id(path);
    id.ok_or_else(|| Error::other(format!("cannot identify directory {}", path.display())))
}

fn private_dir(parent: &Path) -> Result<PathBuf> {
    let builder = fs::DirBuilder::new();
    #[cfg(unix)]
    let mut builder = builder;
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    loop {
        let dir = temp_path(parent, "backup");
        match builder.create(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
}

fn sync_dir(_path: &Path) -> Result<()> {
    #[cfg(unix)]
    fs::File::open(_path)?.sync_all()?;
    Ok(())
}

fn present(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn remove_if_present(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn scratch(target: &Path, dir: &Path, label: &str) -> PathBuf {
    if target
        .file_name()
        .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(label))
    {
        dir.join(format!("_{label}"))
    } else {
        dir.join(label)
    }
}

impl StagedFile {
    fn temporary(&self) -> PathBuf {
        scratch(&self.target, &self.dir, "incoming")
    }
    fn backup(&self) -> PathBuf {
        self.dir.join(self.target.file_name().unwrap())
    }
    fn removed(&self) -> PathBuf {
        scratch(&self.target, &self.dir, "removed")
    }

    // Unix can assign a different device number after a remount. Only
    // accept it when the original parent inode and a recorded file still
    // agree, including the file's inode, bytes, time and permissions.
    #[cfg(unix)]
    fn rebind_volume(&mut self) {
        let FileId::Inode(old_device, parent_number) = self.parent_id else {
            return;
        };
        let Some(parent) = self.target.parent() else {
            return;
        };
        let Ok(FileId::Inode(device, number)) = directory_id(parent) else {
            return;
        };
        if device == old_device || parent_number != number {
            return;
        }
        let mut paths = vec![self.target.clone()];
        match fs::symlink_metadata(&self.dir) {
            Ok(meta) if meta.is_dir() => {
                paths.extend([self.backup(), self.temporary(), self.removed()])
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            _ => return,
        }
        let remap = |state: &mut FileState| {
            if let FileId::Inode(dev, _) = &mut state.id {
                if *dev == old_device {
                    *dev = device;
                }
            }
        };
        let mut staged = self.staged.clone();
        let mut original = self.original.clone();
        remap(&mut staged);
        if let Some(state) = &mut original {
            remap(state);
        }
        for path in paths {
            let Ok(Some(found)) = FileState::read(&path) else {
                continue;
            };
            if found == staged || original.as_ref() == Some(&found) {
                self.parent_id = FileId::Inode(device, number);
                self.staged = staged;
                self.original = original;
                return;
            }
        }
    }

    fn check_parent(&self) -> Result<()> {
        let parent = self
            .target
            .parent()
            .ok_or_else(|| Error::other("missing output parent"))?;
        if directory_id(parent)? != self.parent_id {
            return Err(refuse(format!(
                "output folder or volume changed at {}",
                parent.display()
            )));
        }
        Ok(())
    }

    fn install(&self) -> Result<()> {
        self.check_parent()?;
        writable_file(&self.target)?;
        if FileState::read(&self.target)? != self.original {
            return Err(refuse(
                "destination changed while staging the output".into(),
            ));
        }
        let temporary = self.temporary();
        if !self.staged.matches(&temporary)? {
            return Err(refuse("staged output changed before install".into()));
        }
        #[cfg(test)]
        checkpoint("replacing", &self.target);
        if self.original.is_some() {
            replace::replace(&temporary, &self.target, &self.backup())?;
        } else {
            replace::no_replace(&temporary, &self.target)?;
        }
        self.verify_install()
    }

    fn verify_install(&self) -> Result<()> {
        self.check_parent()?;
        if !self.staged.matches(&self.target)? {
            return Err(refuse(format!(
                "installed output changed at {}",
                self.target.display()
            )));
        }
        if let Some(original) = &self.original {
            if !original.matches(&self.backup())? {
                return Err(refuse(format!(
                    "another writer changed {} during replacement",
                    self.target.display()
                )));
            }
        }
        Ok(())
    }

    fn restore(&self) -> Result<()> {
        self.check_parent()?;
        let temporary = self.temporary();
        let backup = self.backup();
        let removed = self.removed();
        // A completed rollback can be replayed after its directory is gone.
        if !present(&self.dir)? {
            return Ok(());
        }
        if fs::symlink_metadata(&self.dir)?.file_type().is_symlink() {
            return Err(refuse("recovery folder was replaced".into()));
        }
        // Exchange can displace a directory or link that appeared at the
        // last instant. Restore the object itself without following it.
        let incoming = present(&temporary)?;
        let saved = present(&backup)?;
        if present(&removed)? {
            if !self.is_output(&removed)? {
                self.rescue(&removed, &backup)?;
            }
        } else if self.original.is_some() {
            // Unix exchange leaves the previous file at the incoming name
            // until the second rename. A failed Windows replacement can
            // leave the previous file in backup with no destination.
            let saved_path = if saved {
                Some(&backup)
            } else if incoming && !self.is_output(&temporary)? {
                Some(&temporary)
            } else {
                None
            };
            if let Some(source) = saved_path {
                if !self.is_output(source)? {
                    if !present(&self.target)? {
                        replace::no_replace(source, &self.target)?;
                    } else if self.is_output(&self.target)? {
                        #[cfg(test)]
                        checkpoint("restoring", &self.target);
                        replace::replace(source, &self.target, &removed)?;
                        if !self.is_output(&removed)? {
                            self.rescue(&removed, source)?;
                        }
                    } else {
                        return Err(Error::other(SaveConflict(format!(
                            "output changed before rollback, backup at {}",
                            source.display()
                        ))));
                    }
                }
            } else if !incoming && self.is_output(&self.target)? {
                return Err(refuse("missing original during rollback".into()));
            }
        } else if !incoming && present(&self.target)? {
            if !self.is_output(&self.target)? {
                self.cleanup(false)?;
                return Err(refuse(
                    "new output changed before rollback, kept external edit".into(),
                ));
            }
            #[cfg(test)]
            checkpoint("restoring", &self.target);
            replace::no_replace(&self.target, &removed)?;
            if !self.is_output(&removed)? {
                replace::no_replace(&removed, &self.target)?;
                self.cleanup(false)?;
                return Err(refuse("a competing save was restored".into()));
            }
        }
        sync_dir(self.target.parent().unwrap())?;
        self.cleanup(false)
    }

    fn is_output(&self, path: &Path) -> Result<bool> {
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.is_file() => self.staged.matches(path),
            Ok(_) => Ok(false),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    fn rescue(&self, displaced: &Path, spare: &Path) -> Result<()> {
        if !present(&self.target)? {
            replace::no_replace(displaced, &self.target)?;
            self.cleanup(false)?;
        } else if let Some(original) = &self.original {
            if original.matches(&self.target)? && !present(spare)? {
                replace::replace(displaced, &self.target, spare)?;
                if original.matches(spare)? {
                    return Err(Error::other(SaveConflict(format!(
                        "competing save during rollback, backup at {}",
                        spare.display()
                    ))));
                }
            }
        }
        Err(refuse(format!(
            "competing save during rollback, check {} and {}",
            self.target.display(),
            self.dir.display()
        )))
    }

    fn cleanup(&self, committed: bool) -> Result<()> {
        self.check_parent()?;
        if !present(&self.dir)? {
            return Ok(());
        }
        if !fs::symlink_metadata(&self.dir)?.is_dir() {
            return Err(refuse("recovery folder was replaced".into()));
        }
        for path in [self.temporary(), self.removed(), self.backup()] {
            let Some(found) = FileState::read(&path)? else {
                continue;
            };
            let expected = if committed && path == self.backup() {
                self.original.as_ref()
            } else {
                Some(&self.staged)
            };
            if !expected.is_some_and(|state| state.is(Some(&found))) {
                return Err(refuse(format!(
                    "preserving changed file {}",
                    path.display()
                )));
            }
            fs::remove_file(&path)?;
        }
        fs::remove_dir(&self.dir)?;
        sync_dir(self.target.parent().unwrap())
    }
}
// Store OS paths losslessly including non-UTF-8 Unix names and unpaired
// Windows surrogates. The registry is local to this machine and OS.
mod native_path {
    use super::*;
    pub(super) fn serialize<S: serde::Serializer>(
        path: &Path,
        s: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            s.serialize_bytes(path.as_os_str().as_bytes())
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            path.as_os_str()
                .encode_wide()
                .collect::<Vec<_>>()
                .serialize(s)
        }
        #[cfg(not(any(unix, windows)))]
        path.serialize(s)
    }
    pub(super) fn deserialize<'de, D: serde::Deserializer<'de>>(
        d: D,
    ) -> std::result::Result<PathBuf, D::Error> {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            Ok(std::ffi::OsString::from_vec(Vec::deserialize(d)?).into())
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStringExt;
            Ok(std::ffi::OsString::from_wide(&Vec::<u16>::deserialize(d)?).into())
        }
        #[cfg(not(any(unix, windows)))]
        PathBuf::deserialize(d)
    }
}

fn mode(meta: &fs::Metadata) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode()
    }
    #[cfg(not(unix))]
    u32::from(meta.permissions().readonly())
}

#[cfg(test)]
type Checkpoint = fn(&str, &Path);
#[cfg(test)]
thread_local! { static HOOK: std::cell::Cell<Option<Checkpoint>> = const { std::cell::Cell::new(None) }; }
#[cfg(test)]
fn checkpoint(at: &str, target: &Path) {
    if let Some(hook) = HOOK.get() {
        hook(at, target);
    }
}

fn set_permissions_if_different(file: &fs::File, permissions: &fs::Permissions) -> Result<()> {
    if &file.metadata()?.permissions() != permissions {
        file.set_permissions(permissions.clone())?;
    }
    Ok(())
}

fn writable_file(path: &Path) -> Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if !meta.is_file() {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            format!("{} is not a regular file", path.display()),
        ));
    }
    if meta.permissions().readonly() {
        return Err(Error::new(
            ErrorKind::PermissionDenied,
            format!("{} is read-only", path.display()),
        ));
    }
    OpenOptions::new().write(true).open(path)?;
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct FileState {
    id: FileId,
    size: u64,
    permissions: u32,
    modified: std::time::SystemTime,
    hash: u64,
}

const STATE_HASH_BLOCK: usize = 16 * 1024;

impl FileState {
    fn from_bytes(id: FileId, file: &fs::File, bytes: &[u8]) -> Result<Self> {
        let meta = file.metadata()?;
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        for chunk in bytes.chunks(STATE_HASH_BLOCK) {
            hash.write(chunk);
        }
        Ok(Self {
            id,
            size: bytes.len() as u64,
            permissions: mode(&meta),
            modified: meta.modified()?,
            hash: hash.finish(),
        })
    }

    // After a rename the path fallback has no persistent file number.
    // Compare the expected bytes, modification time and mode in that case.
    fn is(&self, actual: Option<&Self>) -> bool {
        actual.is_some_and(|actual| {
            (matches!(self.id, FileId::Path(_)) || self.id == actual.id)
                && self.size == actual.size
                && self.hash == actual.hash
                && self.permissions == actual.permissions
                && self.modified == actual.modified
        })
    }
    fn matches(&self, path: &Path) -> Result<bool> {
        Ok(self.is(Self::read(path)?.as_ref()))
    }

    fn read(path: &Path) -> Result<Option<Self>> {
        use std::io::Read;

        let meta = match fs::symlink_metadata(path) {
            Ok(meta) if meta.is_file() => meta,
            Ok(_) => return Err(refuse(format!("{} is not a regular file", path.display()))),
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let id = file_id(path).ok_or_else(|| {
            Error::other(format!("could not identify output file {}", path.display()))
        })?;
        let mut file = fs::File::open(path)?;
        let size = meta.len();
        let modified = meta.modified()?;
        let permissions = mode(&meta);
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        let mut buffer = [0; STATE_HASH_BLOCK];
        let mut left = size;
        while left > 0 {
            let count = left.min(buffer.len() as u64) as usize;
            file.read_exact(&mut buffer[..count])?;
            hash.write(&buffer[..count]);
            left -= count as u64;
        }
        let after = file.metadata()?;
        if after.len() != size
            || open_file_id(&file, path).as_ref() != Some(&id)
            || after.modified()? != modified
            || mode(&after) != permissions
            || file_id(path).as_ref() != Some(&id)
        {
            return Err(refuse(format!(
                "{} changed while reading it",
                path.display()
            )));
        }
        Ok(Some(Self {
            id,
            size,
            permissions,
            modified,
            hash: hash.finish(),
        }))
    }
}

/// Device and file number, or the real path where the system has none.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
enum FileId {
    #[cfg(unix)]
    Inode(u64, u64),
    #[cfg(windows)]
    Handle(u32, u32, u32),
    Path(#[serde(with = "native_path")] PathBuf),
}

impl FileId {
    #[cfg(any(not(unix), test))]
    fn from_path(path: &Path) -> Self {
        #[cfg(windows)]
        let path = PathBuf::from(path.to_string_lossy().to_lowercase());
        Self::Path(path.to_path_buf())
    }
}

fn open_file_id(file: &fs::File, _path: &Path) -> Option<FileId> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        file.metadata()
            .ok()
            .map(|m| FileId::Inode(m.dev(), m.ino()))
    }
    #[cfg(windows)]
    {
        windows_handle_id(file)
            .map(|(vol, hi, lo)| FileId::Handle(vol, hi, lo))
            .or_else(|| {
                fs::canonicalize(_path)
                    .ok()
                    .map(|path| FileId::from_path(&path))
            })
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = file;
        fs::canonicalize(_path)
            .ok()
            .map(|path| FileId::from_path(&path))
    }
}

#[cfg(windows)]
fn windows_handle_id(file: &fs::File) -> Option<(u32, u32, u32)> {
    use std::os::windows::io::AsRawHandle;

    #[repr(C)]
    struct FileTime {
        low: u32,
        high: u32,
    }
    #[repr(C)]
    struct ByHandleFileInformation {
        file_attributes: u32,
        creation_time: FileTime,
        last_access_time: FileTime,
        last_write_time: FileTime,
        volume_serial_number: u32,
        file_size_high: u32,
        file_size_low: u32,
        number_of_links: u32,
        file_index_high: u32,
        file_index_low: u32,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetFileInformationByHandle(
            file: *mut std::ffi::c_void,
            info: *mut ByHandleFileInformation,
        ) -> i32;
    }

    let mut info = std::mem::MaybeUninit::<ByHandleFileInformation>::zeroed();
    // SAFETY: `file` is a valid open Win32 handle and `info` points to writable
    // BY_HANDLE_FILE_INFORMATION storage.
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) };
    if ok == 0 {
        return None;
    }
    // SAFETY: GetFileInformationByHandle returned non-zero and initialized `info`.
    let info = unsafe { info.assume_init() };
    Some((
        info.volume_serial_number,
        info.file_index_high,
        info.file_index_low,
    ))
}

/// Where a write to `path` lands: links are followed, also one that points at
/// nothing yet, and so is `new/../Hero.ukx`, where the folder `new` is only
/// made for the output.
fn destination(path: &Path) -> PathBuf {
    let mut at = path.to_path_buf();
    for _ in 0..40 {
        let Ok(next) = std::fs::read_link(&at) else {
            break;
        };
        at.pop();
        at.push(next);
    }
    if !at.components().any(|part| part == Component::ParentDir) {
        return at;
    }
    let mut out = PathBuf::new();
    for part in at.components() {
        if part == Component::ParentDir && !out.as_os_str().is_empty() && !out.exists() {
            out.pop();
        } else {
            out.push(part);
        }
    }
    out
}

/// Which existing file `path` is, also through links.
fn file_id(path: &Path) -> Option<FileId> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(path)
            .ok()
            .map(|m| FileId::Inode(m.dev(), m.ino()))
    }
    #[cfg(not(unix))]
    {
        fs::File::open(path)
            .ok()
            .and_then(|file| open_file_id(&file, path))
            .or_else(|| {
                fs::canonicalize(path)
                    .ok()
                    .map(|path| FileId::from_path(&path))
            })
    }
}

/// Whether both paths are the same existing file, also through links.
pub fn same_file(a: &Path, b: &Path) -> bool {
    file_id(a).is_some_and(|a| file_id(b) == Some(a))
}

/// Whether writing to both paths would write one file, also when it does not
/// exist yet.
pub fn same_destination(a: &Path, b: &Path) -> bool {
    let (a, b) = (&destination(a), &destination(b));
    if a == b || same_file(a, b) {
        return true;
    }
    if a.exists() || b.exists() {
        return false;
    }
    let (Some(name_a), Some(name_b)) = (a.file_name(), b.file_name()) else {
        return false;
    };
    let folder = |p: &Path| match p.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let (dir_a, dir_b) = (folder(a), folder(b));
    same_name(name_a, name_b) && (dir_a == dir_b || same_file(&dir_a, &dir_b))
}

/// File names compared the way the system's usual file system does it.
fn same_name(a: &std::ffi::OsStr, b: &std::ffi::OsStr) -> bool {
    if cfg!(any(windows, target_os = "macos")) {
        a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
    } else {
        a == b
    }
}

/// Whether the name says this is a game's own file: a package, an archive, or
/// a part of one.
pub fn is_game_file(path: &Path) -> bool {
    is_package_path(path)
        || path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .is_some_and(|e| GAME_PART_EXTENSIONS.contains(&e.as_str()))
}

/// Checks the output paths of one command before anything is written.
///
/// ```no_run
/// # use std::path::Path;
/// # use unrealizer_core::files::OutputGuard;
/// # fn main() -> std::io::Result<()> {
/// let mut guard = OutputGuard::new([Path::new("Hero.ukx")]);
/// guard.export(Path::new("Hero.gltf"))?;
/// guard.export(Path::new("Hero.bin"))?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, Default)]
pub struct OutputGuard {
    inputs: Vec<PathBuf>,
    /// The outputs so far by lower-case file name.
    outputs: HashMap<String, Vec<PathBuf>>,
    /// The outputs that were on disk already, by the file they are.
    existing: HashMap<FileId, PathBuf>,
}

impl OutputGuard {
    /// A guard for a command that reads `inputs`.
    pub fn new<P: AsRef<Path>>(inputs: impl IntoIterator<Item = P>) -> Self {
        let mut guard = OutputGuard::default();
        for input in inputs {
            guard.protect(input);
        }
        guard
    }

    /// Adds a file the command reads, and the files that belong to it.
    pub fn protect(&mut self, input: impl AsRef<Path>) {
        let input = input.as_ref();
        self.inputs.push(input.to_path_buf());
        self.inputs.extend(companions(input));
    }

    /// Checks a file that is not a game file itself, such as a glTF, a picture,
    /// a sound or a report.
    pub fn export(&mut self, path: &Path) -> Result<()> {
        let dest = destination(path);
        self.check_input(&dest)?;
        if (is_game_file(path) || is_game_file(&dest)) && dest.is_file() {
            return Err(refuse(format!(
                "refusing to overwrite the game file {}; choose another output name",
                dest.display()
            )));
        }
        self.claim(dest)
    }

    /// Checks a file that is an Unreal package. It may replace an older package,
    /// but not one the command reads.
    pub fn package(&mut self, path: &Path) -> Result<()> {
        let dest = destination(path);
        self.check_input(&dest)?;
        self.claim(dest)
    }

    fn check_input(&self, path: &Path) -> Result<()> {
        // A file that is not there yet can't be one the command reads.
        if !path.exists() {
            return Ok(());
        }
        match self.inputs.iter().find(|input| same_file(input, path)) {
            Some(input) => Err(refuse(format!(
                "refusing to overwrite the source file {}; choose another output name",
                input.display()
            ))),
            None => Ok(()),
        }
    }

    fn claim(&mut self, path: PathBuf) -> Result<()> {
        let name = path.file_name().unwrap_or_default();
        let name = name.to_string_lossy().to_lowercase();
        let id = file_id(&path);
        // Two names are one file only through a link, so only equal names and
        // the file itself need a closer look. Exports can have thousands of
        // files, often on a network drive.
        let linked = id.as_ref().and_then(|id| self.existing.get(id));
        let mut candidates = self.outputs.get(&name).into_iter().flatten().chain(linked);
        if candidates.any(|o| same_destination(o, &path)) {
            return Err(refuse(format!(
                "two outputs would both be written to {}; choose another name for one of them",
                path.display()
            )));
        }
        if let Some(id) = id {
            self.existing.insert(id, path.clone());
        }
        self.outputs.entry(name).or_default().push(path);
        Ok(())
    }
}

fn refuse(message: String) -> Error {
    Error::new(ErrorKind::AlreadyExists, message)
}

/// The other files that make up `input`.
fn companions(input: &Path) -> Vec<PathBuf> {
    let ext = input
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let parts: &[&str] = match ext.as_str() {
        "uasset" | "umap" | "uexp" | "ubulk" | "uptnl" => {
            &["uasset", "umap", "uexp", "ubulk", "uptnl", "m.ubulk"]
        }
        "pak" | "utoc" | "ucas" => &["pak", "utoc", "ucas", "sig"],
        "gltf" => &["bin"],
        _ => &[],
    };
    let mut out: Vec<PathBuf> = parts.iter().map(|e| input.with_extension(e)).collect();
    if ext == "3d" {
        if let Some((data, anim)) = crate::assets::ue1::loose_model::pair_paths(input) {
            out.push(data);
            out.extend(anim);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir();
            loop {
                let dir = temp_path(&root, name);
                match fs::create_dir(&dir) {
                    Ok(()) => return TempDir(dir),
                    Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                    Err(e) => panic!("could not create {}: {e}", dir.display()),
                }
            }
        }
        fn file(&self, name: &str, bytes: &[u8]) -> PathBuf {
            let path = self.0.join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        }
        fn names(&self) -> Vec<String> {
            let mut names: Vec<_> = std::fs::read_dir(&self.0)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn abandoned_staging_is_reclaimed_without_touching_live_exports() {
        let dir = TempDir::new("abandoned");
        let doc = dir.file("mesh.gltf", b"old document");
        let mut live = StagedFiles::for_test().unwrap();
        live.stage(&doc, b"live export").unwrap();
        let live_path = live.entries[0].temporary();
        let root = live.isolated_root.as_ref().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "files::tests::interrupted_writer"])
            .env("UNREALIZER_TEST_CRASH_ROOT", &dir.0)
            .env("UNREALIZER_TEST_JOURNALS", root)
            .env("UNREALIZER_TEST_STAGING", "1")
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(72),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(dir.names().len(), 5);
        {
            let registry = live.registry().unwrap();
            staging::Tracker::start(&registry)
                .unwrap()
                .finish()
                .unwrap();
        }
        assert_eq!(dir.names().len(), 2);
        assert_eq!(fs::read(&live_path).unwrap(), b"live export");
        assert_eq!(fs::read(&doc).unwrap(), b"old document");
        live.commit().unwrap();
        assert_eq!(fs::read(doc).unwrap(), b"live export");
        assert_eq!(dir.names(), ["mesh.gltf"]);
    }

    #[test]
    fn recovery_retries_after_the_original_volume_returns() {
        let dir = TempDir::new("disconnected");
        let parent = dir.0.join("volume");
        fs::create_dir(&parent).unwrap();
        let bin = parent.join("mesh.bin");
        fs::write(&bin, b"previous").unwrap();
        let doc = dir.file("mesh.gltf", b"old");
        let mut batch = StagedFiles::for_test().unwrap();
        batch.stage(&bin, b"replacement").unwrap();
        batch.stage(&doc, b"new").unwrap();
        let registry = batch.registry().unwrap();
        let log = registry.begin(&batch.entries).unwrap();
        batch.tracker.take().unwrap().finish().unwrap();
        for entry in &batch.entries {
            entry.install().unwrap();
        }
        let elsewhere = dir.0.join("disconnected");
        fs::rename(&parent, &elsewhere).unwrap();
        fs::create_dir(&parent).unwrap();
        let key = batch.entries[1].target.as_path();
        assert!(registry.recover(&[key]).is_err());
        assert!(log.is_file());
        assert_eq!(fs::read(&doc).unwrap(), b"old");
        assert!(!bin.exists());
        fs::remove_dir(&parent).unwrap();
        fs::rename(elsewhere, &parent).unwrap();
        registry.recover(&[key]).unwrap();
        assert_eq!(fs::read(bin).unwrap(), b"previous");
        assert!(!log.exists());
    }

    #[cfg(unix)]
    #[test]
    fn recovery_rechecks_file_identity_when_the_mount_number_changes() {
        let dir = TempDir::new("remount");
        let path = dir.file("mesh.gltf", b"old");
        let mut batch = StagedFiles::for_test().unwrap();
        batch.stage(&path, b"new").unwrap();
        let registry = batch.registry().unwrap();
        batch.tracker.take().unwrap().finish().unwrap();
        let entry = &mut batch.entries[0];
        entry.install().unwrap();
        let backup = entry.backup();
        for id in [
            &mut entry.parent_id,
            &mut entry.staged.id,
            &mut entry.original.as_mut().unwrap().id,
        ] {
            let FileId::Inode(dev, _) = id else {
                unreachable!()
            };
            *dev = dev.wrapping_add(1);
        }
        let log = registry.begin(&batch.entries).unwrap();
        // A matching parent inode alone is insufficient.
        let copy = dir.0.join("keep");
        fs::rename(&backup, &copy).unwrap();
        fs::write(&path, b"something else").unwrap();
        let key = batch.entries[0].target.as_path();
        assert!(registry.recover(&[key]).is_err());
        assert!(log.exists());
        assert_eq!(fs::read(&path).unwrap(), b"something else");
        fs::rename(copy, &backup).unwrap();
        fs::remove_file(&path).unwrap();
        registry.recover(&[key]).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"old");
        assert!(!log.exists());
    }

    #[test]
    fn failed_marker_sync_retains_the_original_until_recovery() {
        let dir = TempDir::new("marker-sync");
        let doc = dir.file("mesh.gltf", b"old");
        let mut batch = StagedFiles::default();
        batch.stage(&doc, b"new").unwrap();
        let original = batch.entries[0].backup();
        journal::Registry::fail_next_marker_sync();
        let error = batch.commit().unwrap_err();
        assert!(error.to_string().contains("backups retained"), "{error}");
        assert_eq!(fs::read(&original).unwrap(), b"old");
        assert_eq!(fs::read(&doc).unwrap(), b"new");
        let mut retry = StagedFiles::default();
        retry.stage(&doc, b"next").unwrap();
        assert!(!original.exists());
        assert_eq!(fs::read(&doc).unwrap(), b"new");
    }

    #[test]
    fn existing_file_conflict_preserves_both_versions_and_allows_retry() {
        for during_rollback in [false, true] {
            let dir = TempDir::new("competing-editor");
            let doc = dir.file("mesh.gltf", b"old");
            let mut batch = StagedFiles::default();
            batch.stage(&doc, b"new").unwrap();
            if during_rollback {
                let bin = dir.file("mesh.bin", b"old buffer");
                batch.stage(&bin, b"new buffer").unwrap();
                fs::write(bin, b"changed").unwrap();
                HOOK.set(Some(|step, target| {
                    if step == "restoring" {
                        save_concurrently(target);
                    }
                }));
            } else {
                HOOK.set(Some(|step, target| {
                    if step == "installed" {
                        save_concurrently(target);
                    }
                }));
            }
            let error = batch.commit().unwrap_err().to_string();
            HOOK.set(None);
            let backup = dir
                .names()
                .into_iter()
                .find(|name| name.ends_with(".conflict"))
                .unwrap_or_else(|| panic!("{error}"));
            assert!(error.contains(&backup));
            let saved = dir.0.join(&backup).join("mesh.gltf");
            assert_eq!(fs::read(&saved).unwrap(), b"old");
            assert_eq!(fs::read(&doc).unwrap(), b"saved in editor");
            let mut retry = StagedFiles::default();
            retry.stage(&doc, b"next").unwrap();
            drop(retry);
            assert_eq!(fs::read(saved).unwrap(), b"old");
            assert_eq!(fs::read(doc).unwrap(), b"saved in editor");
        }
    }

    // Exit without running any destructors, as if the exporter had crashed.
    // The parent uses a separate test process so OS locks actually go away.
    #[test]
    fn interrupted_writer() {
        let Some(root) = std::env::var_os("UNREALIZER_TEST_CRASH_ROOT") else {
            return;
        };
        let root = PathBuf::from(root);
        let mut batch = StagedFiles::default();
        batch.stage(&root.join("new.png"), b"new image").unwrap();
        batch.stage(&root.join("mesh.bin"), b"new buffer").unwrap();
        batch
            .stage(&root.join("mesh.gltf"), b"new document")
            .unwrap();
        if std::env::var_os("UNREALIZER_TEST_STAGING").is_some() {
            std::process::exit(72);
        }
        HOOK.set(Some(|step, target| {
            if target.ends_with("mesh.bin")
                && step == "installed"
                && std::env::var_os("UNREALIZER_TEST_AFTER_COMMIT").is_none()
            {
                std::process::exit(73);
            }
            if step == "committed" {
                std::process::exit(74);
            }
        }));
        batch.commit().unwrap();
        panic!("child did not interrupt export");
    }

    #[test]
    fn replay_after_process_exit_restores_pending_and_keeps_committed_batches() {
        for complete in [false, true] {
            let dir = TempDir::new("interrupted");
            let bin = dir.file("mesh.bin", b"old buffer");
            let doc = dir.file("mesh.gltf", b"old document");
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command
                .args(["--exact", "files::tests::interrupted_writer"])
                .env("UNREALIZER_TEST_CRASH_ROOT", &dir.0)
                .env("UNREALIZER_TEST_JOURNALS", journal::test_root())
                .env_remove("UNREALIZER_TEST_AFTER_COMMIT");
            if complete {
                command.env("UNREALIZER_TEST_AFTER_COMMIT", "1");
            }
            let output = command.output().unwrap();
            assert_eq!(
                output.status.code(),
                Some(if complete { 74 } else { 73 }),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(fs::read(&bin).unwrap(), b"new buffer");
            assert!(dir.0.join("new.png").is_file());
            assert_eq!(
                fs::read(&doc).unwrap(),
                if complete {
                    b"new document"
                } else {
                    b"old document"
                }
            );

            let mut next = StagedFiles::default();
            next.stage(&doc, b"next document").unwrap();
            drop(next);
            assert_eq!(
                fs::read(&doc).unwrap(),
                if complete {
                    b"new document"
                } else {
                    b"old document"
                }
            );
            assert_eq!(
                fs::read(&bin).unwrap(),
                if complete {
                    b"new buffer"
                } else {
                    b"old buffer"
                }
            );
            if complete {
                assert_eq!(dir.names(), ["mesh.bin", "mesh.gltf", "new.png"]);
                assert_eq!(fs::read(dir.0.join("new.png")).unwrap(), b"new image");
            } else {
                assert_eq!(dir.names(), ["mesh.bin", "mesh.gltf"]);
            }
        }
    }

    fn save_concurrently(path: &Path) {
        let replacement = path.with_extension("external");
        fs::write(&replacement, b"saved in editor").unwrap();
        fs::rename(replacement, path).unwrap();
    }

    #[test]
    fn save_between_check_and_install_survives_for_new_and_existing_files() {
        for existing in [false, true] {
            let dir = TempDir::new("concurrent-writer");
            let first = dir.file("mesh.bin", b"old buffer");
            let last = dir.0.join("mesh.gltf");
            if existing {
                fs::write(&last, b"old document").unwrap();
            }
            let mut batch = StagedFiles::default();
            batch.stage(&first, b"output buffer").unwrap();
            batch.stage(&last, b"output document").unwrap();
            HOOK.set(Some(|step, path| {
                if step == "replacing" && path.ends_with("mesh.gltf") {
                    save_concurrently(path);
                }
            }));
            let error = batch.commit().unwrap_err();
            HOOK.set(None);
            if existing {
                assert!(error.to_string().contains("another writer"), "{error}");
            }
            assert_eq!(fs::read(&first).unwrap(), b"old buffer");
            assert_eq!(fs::read(&last).unwrap(), b"saved in editor");
            assert_eq!(dir.names(), ["mesh.bin", "mesh.gltf"]);
        }
    }

    #[test]
    fn concurrent_save_during_rollback_retains_editor_bytes_and_old_backup() {
        for exists in [false, true] {
            let dir = TempDir::new("concurrent-rollback");
            let target = dir.0.join("file.txt");
            if exists {
                fs::write(&target, b"old").unwrap();
            }
            let mut batch = StagedFiles::default();
            batch.stage(&target, b"output").unwrap();
            let entry = &batch.entries[0];
            entry.install().unwrap();
            HOOK.set(Some(|step, path| {
                if step == "restoring" {
                    save_concurrently(path);
                }
            }));
            let error = entry.restore().unwrap_err();
            HOOK.set(None);
            assert!(error.to_string().contains("competing save"));
            assert_eq!(fs::read(&target).unwrap(), b"saved in editor");
            if exists {
                assert_eq!(fs::read(entry.backup()).unwrap(), b"old");
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_late_directory_or_link_is_put_back_intact() {
        for name in ["folder", "link"] {
            let dir = TempDir::new("late-object");
            let path = dir.file(name, b"old");
            let mut batch = StagedFiles::default();
            batch.stage(&path, b"output").unwrap();
            HOOK.set(Some(|step, target| {
                if step != "replacing" {
                    return;
                }
                fs::rename(target, target.with_extension("saved")).unwrap();
                if target.ends_with("folder") {
                    fs::create_dir(target).unwrap();
                    fs::write(target.join("child"), b"keep").unwrap();
                } else {
                    std::os::unix::fs::symlink("missing", target).unwrap();
                }
            }));
            assert!(batch.commit().is_err());
            HOOK.set(None);
            if name == "folder" {
                assert_eq!(fs::read(path.join("child")).unwrap(), b"keep");
            } else {
                assert_eq!(fs::read_link(&path).unwrap(), Path::new("missing"));
            }
            assert_eq!(fs::read(path.with_extension("saved")).unwrap(), b"old");
            assert_eq!(dir.names().len(), 2);
        }
    }

    #[test]
    fn retry_after_rollback_keeps_a_new_external_file() {
        let dir = TempDir::new("late-save-new");
        let path = dir.0.join("new.bin");
        let mut batch = StagedFiles::default();
        batch.stage(&path, b"output").unwrap();
        HOOK.set(Some(|step, target| {
            if step == "installed" {
                save_concurrently(target);
            }
        }));
        assert!(batch.commit().is_err());
        HOOK.set(None);
        let mut retry = StagedFiles::default();
        retry.stage(&path, b"next").unwrap();
        drop(retry);
        assert_eq!(fs::read(path).unwrap(), b"saved in editor");
        assert_eq!(dir.names(), ["new.bin"]);
    }

    #[test]
    fn overlapping_exporters_cannot_install_stale_snapshots() {
        let dir = TempDir::new("two-batches");
        let target = dir.file("doc", b"old");
        let mut first = StagedFiles::default();
        let mut second = StagedFiles::default();
        first.stage(&target, b"first").unwrap();
        second.stage(&target, b"second").unwrap();
        first.commit().unwrap();
        assert!(second.commit().is_err());
        assert_eq!(fs::read(&target).unwrap(), b"first");
        assert_eq!(dir.names(), ["doc"]);
    }

    #[cfg(unix)]
    #[test]
    fn journal_retains_non_utf8_names() {
        use std::os::unix::ffi::OsStrExt;
        let dir = TempDir::new("os-names");
        let output = dir.0.join(std::ffi::OsStr::from_bytes(b"mesh-\xff.bin"));
        fs::write(&output, b"old").unwrap();
        let mut batch = StagedFiles::default();
        batch.stage(&output, b"new").unwrap();
        let registry = journal::Registry::open().unwrap();
        registry.begin(&batch.entries).unwrap();
        batch.entries[0].install().unwrap();
        assert_eq!(fs::read(&output).unwrap(), b"new");
        registry.recover(&[&output]).unwrap();
        assert_eq!(fs::read(&output).unwrap(), b"old");
    }

    #[test]
    fn staged_files_keep_old_outputs_if_staging_fails() {
        let dir = TempDir::new("staging-failure");
        let existing = dir.file("old.json", b"old");
        let mut files = StagedFiles::default();
        files.stage(&existing, b"replacement").unwrap();
        assert!(files
            .stage(&dir.0.join("missing/new.json"), b"new")
            .is_err());
        assert!(files.stage(&dir.0, b"directory").is_err());
        assert_eq!(fs::read(&existing).unwrap(), b"old");
        drop(files);
        assert_eq!(dir.names(), ["old.json"]);
    }

    #[test]
    fn staged_files_restore_old_outputs_if_install_fails() {
        let dir = TempDir::new("install-failure");
        let existing = dir.file("old.json", b"old");
        let new = dir.0.join("new.json");
        let last = dir.file("last.json", b"last");
        let sibling = dir.file("old.json.bak", b"keep");
        let mut files = StagedFiles::default();
        files.stage(&existing, b"replacement").unwrap();
        files.stage(&new, b"new").unwrap();
        files.stage(&last, b"replacement").unwrap();
        fs::remove_file(files.entries[2].temporary()).unwrap();

        assert!(files.commit().is_err());
        assert_eq!(fs::read(&existing).unwrap(), b"old");
        assert_eq!(fs::read(&last).unwrap(), b"last");
        assert_eq!(fs::read(&sibling).unwrap(), b"keep");
        assert_eq!(dir.names(), ["last.json", "old.json", "old.json.bak"]);
    }

    #[test]
    fn staged_files_write_new_and_existing_outputs() {
        let dir = TempDir::new("install-success");
        let existing = dir.file("old.json", b"old");
        let new = dir.0.join("new.json");
        let mut files = StagedFiles::default();
        files.stage(&existing, b"replacement").unwrap();
        files.stage(&new, b"new").unwrap();
        assert!(files.stage(&existing, b"duplicate").is_err());
        assert_eq!(fs::read(&existing).unwrap(), b"old");
        assert!(!new.exists());

        files.commit().unwrap();
        assert_eq!(fs::read(&existing).unwrap(), b"replacement");
        assert_eq!(fs::read(&new).unwrap(), b"new");
        assert_eq!(dir.names(), ["new.json", "old.json"]);
    }

    #[test]
    fn staged_files_reject_truncated_and_replaced_temporary_files() {
        let dir = TempDir::new("changed-stage");
        let path = dir.file("old.json", b"old");
        for replacement in [None, Some(b"unrelated".as_slice())] {
            let mut files = StagedFiles::default();
            files.stage(&path, b"replacement").unwrap();
            let temporary = files.entries[0].temporary();
            if let Some(bytes) = replacement {
                let other = dir.file("other.json", bytes);
                fs::rename(other, &temporary).unwrap();
            } else {
                OpenOptions::new()
                    .write(true)
                    .truncate(true)
                    .open(&temporary)
                    .unwrap();
            }

            assert!(files.commit().is_err());
            assert_eq!(fs::read(&path).unwrap(), b"old");
            assert_eq!(fs::read(&temporary).unwrap(), replacement.unwrap_or(b""));
        }
    }

    #[test]
    fn staged_files_roll_back_an_installed_file_with_path_identity() {
        let dir = TempDir::new("path-identity");
        let path = dir.file("old.json", b"old");
        let new = dir.0.join("new.json");
        let mut files = StagedFiles::default();
        files.stage(&path, b"replacement").unwrap();
        files.stage(&new, b"new").unwrap();
        let entry = &mut files.entries[0];
        entry.staged.id = FileId::from_path(&entry.temporary());
        HOOK.set(Some(|step, target| {
            if step == "installed" {
                fs::write(target.with_file_name("new.json"), b"intervening edit").unwrap();
            }
        }));

        assert!(files.commit().is_err());
        HOOK.set(None);
        assert_eq!(fs::read(&path).unwrap(), b"old");
        assert_eq!(fs::read(&new).unwrap(), b"intervening edit");
        assert_eq!(dir.names(), ["new.json", "old.json"]);
    }

    #[test]
    fn staged_files_keep_in_place_edits_made_after_staging() {
        let dir = TempDir::new("edit-after-stage");
        let path = dir.file("old.json", b"old");
        let mut files = StagedFiles::default();
        files.stage(&path, b"replacement").unwrap();

        let edited = OpenOptions::new().write(true).open(&path).unwrap();
        let modified = edited.metadata().unwrap().modified().unwrap();
        (&edited).write_all(b"new").unwrap();
        edited
            .set_times(fs::FileTimes::new().set_modified(modified))
            .unwrap();
        drop(edited);

        assert!(files.commit().is_err());
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert_eq!(dir.names(), ["old.json"]);
    }

    #[test]
    fn rollback_keeps_external_replacements_and_reports_the_backup() {
        let dir = TempDir::new("edit-before-rollback");
        let existing = dir.file("old.json", b"old");
        let new = dir.0.join("new.json");
        let mut files = StagedFiles::default();
        files.stage(&existing, b"replacement").unwrap();
        files.stage(&new, b"written").unwrap();

        for entry in &mut files.entries {
            entry.install().unwrap();
            let replacement = dir.file("other.json", b"external");
            fs::rename(&replacement, &entry.target).unwrap();
            let error = entry.restore().unwrap_err().to_string();
            if entry.original.is_some() {
                let backup = entry.backup();
                assert_eq!(backup.file_name().unwrap(), "old.json");
                assert!(error.contains(&backup.display().to_string()));
                assert_eq!(fs::read(backup).unwrap(), b"old");
            }
            assert_eq!(fs::read(&entry.target).unwrap(), b"external");
        }
    }

    #[cfg(unix)]
    #[test]
    fn staged_files_respect_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new("staged-permissions");
        let path = dir.file("old.json", b"old");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();
        let mut files = StagedFiles::default();
        assert_eq!(
            files.stage(&path, b"replacement").unwrap_err().kind(),
            ErrorKind::PermissionDenied,
        );
        assert_eq!(fs::read(&path).unwrap(), b"old");

        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        files.stage(&path, b"replacement").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(files.commit().is_err());
        assert_eq!(fs::read(&path).unwrap(), b"old");

        let mut files = StagedFiles::default();
        files.stage(&path, b"replacement").unwrap();
        files.commit().unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"replacement");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(dir.names(), ["old.json"]);
    }

    #[test]
    fn writes_new_and_existing_files_and_leaves_no_temporary() {
        let dir = TempDir::new("write");
        let path = dir.0.join("a.json");
        write_atomic(&path, b"one").unwrap();
        write_atomic(&path, b"two").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"two");
        assert_eq!(dir.names(), ["a.json"]);
        assert!(write_atomic(&dir.0.join("none/a.json"), b"x").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_keeps_pointing_at_the_file_and_a_hard_link_is_left_alone() {
        let dir = TempDir::new("links");
        let real = dir.file("real.txt", b"old");
        let link = dir.0.join("link.txt");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        write_atomic(&link, b"new").unwrap();
        assert!(std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(std::fs::read(&real).unwrap(), b"new");

        let src = dir.file("Src.ukx", b"package");
        let hard = dir.0.join("Hero.bin");
        std::fs::hard_link(&src, &hard).unwrap();
        write_atomic(&hard, b"buffer").unwrap();
        assert_eq!(std::fs::read(&src).unwrap(), b"package");
        assert_eq!(std::fs::read(&hard).unwrap(), b"buffer");
    }

    #[cfg(unix)]
    #[test]
    fn a_read_only_file_is_kept_and_permissions_survive() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new("perms");
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let secret = dir.file("secret.json", b"old");
        std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o600)).unwrap();
        write_atomic(&secret, b"new").unwrap();
        assert_eq!(mode(&secret), 0o600);

        let locked = dir.file("locked.json", b"old");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o444)).unwrap();
        // Root may write anything, so there is nothing to check then.
        if OpenOptions::new().write(true).open(&locked).is_err() {
            assert!(write_atomic(&locked, b"new").is_err());
            assert_eq!(std::fs::read(&locked).unwrap(), b"old");
        }
        assert_eq!(dir.names(), ["locked.json", "secret.json"]);
    }

    #[test]
    fn a_write_in_place_replaces_the_whole_file() {
        let dir = TempDir::new("in-place");
        let path = dir.file("a.json", b"a longer old text");
        write_in_place(&path, b"new").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        assert!(write_in_place(&dir.0.join("none.json"), b"x").is_err());
        assert_eq!(dir.names(), ["a.json"]);
    }

    /// A full disk after the file was opened. The limit holds for the whole
    /// process, so this runs in one of its own.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_failed_write_in_place_brings_the_old_bytes_back() {
        const CHILD: &str = "UNREALIZER_TEST_SMALL_FILES";
        if let Some(path) = std::env::var_os(CHILD) {
            let path = PathBuf::from(path);
            assert!(write_in_place(&path, &[7; 64 * 1024]).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), b"old");
            std::fs::write(path.with_extension("ran"), b"").unwrap();
            return;
        }
        let dir = TempDir::new("in-place-full");
        let path = dir.file("a.json", b"old");
        let me = std::env::current_exe().unwrap();
        // `ulimit -f` counts blocks of 512 or 1024 bytes. The ignored signal
        // turns the limit into a plain write error.
        let status = std::process::Command::new("sh")
            .args(["-c", "trap '' XFSZ; ulimit -f 8; exec \"$0\" \"$@\""])
            .arg(me)
            .args([
                "--exact",
                "files::tests::a_failed_write_in_place_brings_the_old_bytes_back",
            ])
            .env(CHILD, &path)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(dir.names(), ["a.json", "a.ran"]);
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
    }

    #[test]
    fn guard_refuses_inputs_their_parts_and_game_files() {
        let dir = TempDir::new("guard");
        let src = dir.file("Hero.uasset", b"a");
        let part = dir.file("Hero.uexp", b"b");
        let other = dir.file("Skins.utx", b"c");
        let old = dir.file("Hero.gltf", b"old export");
        let mut guard = OutputGuard::new([&src]);
        for bad in [&src, &part, &other, &dir.0.join("./Hero.uasset")] {
            assert!(guard.export(bad).is_err(), "{}", bad.display());
        }
        assert!(guard.package(&src).is_err());
        guard.package(&other).unwrap();
        guard.export(&old).unwrap();
        guard.export(&dir.0.join("Hero.bin")).unwrap();
        // A second output with the same name would replace the first.
        assert!(guard.export(&dir.0.join("Hero.bin")).is_err());
        assert!(guard.export(&dir.0.join("./Hero.gltf")).is_err());
        // The folder is made before the file is written.
        let detour = dir.0.join("new/deep/../../Hero.uasset");
        assert!(guard.package(&detour).is_err());
        let detour = dir.0.join("new/../Hero.gltf");
        assert!(guard.export(&detour).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn guard_sees_through_links() {
        let dir = TempDir::new("guard-links");
        let src = dir.file("Hero.gltf", b"a");
        let soft = dir.0.join("soft.png");
        let hard = dir.0.join("hard.png");
        std::os::unix::fs::symlink(&src, &soft).unwrap();
        std::fs::hard_link(&src, &hard).unwrap();
        let mut guard = OutputGuard::new([&src]);
        assert!(guard.export(&soft).is_err());
        assert!(guard.export(&hard).is_err());

        // Two outputs that are one file under different names.
        let mut guard = OutputGuard::default();
        guard.export(&hard).unwrap();
        assert!(guard.export(&soft).is_err());
        assert!(guard.export(&src).is_err());
        // A link to a game file, whatever the link is called.
        let game = dir.file("Skins.utx", b"game");
        let mesh = dir.0.join("mesh.psk");
        std::os::unix::fs::symlink(&game, &mesh).unwrap();
        assert!(OutputGuard::default().export(&mesh).is_err());
        // A link to an output that isn't there yet.
        let buffer = dir.0.join("New.bin");
        std::os::unix::fs::symlink("New.gltf", &buffer).unwrap();
        let mut new = OutputGuard::default();
        new.export(&dir.0.join("New.gltf")).unwrap();
        assert!(new.export(&buffer).is_err());
        // The same name in another folder is another file.
        guard.export(&dir.0.join("textures/hard.png")).unwrap();
        guard.export(&dir.0.join("HARD.png")).unwrap();
    }

    #[test]
    fn loose_models_protect_both_halves() {
        let dir = TempDir::new("guard-3d");
        let data = dir.file("Hero_d.3d", b"d");
        let anim = dir.file("Hero_a.3d", b"a");
        let mut guard = OutputGuard::new([&data]);
        assert!(guard.package(&anim).is_err());
        assert!(guard.package(&data).is_err());
    }
}
