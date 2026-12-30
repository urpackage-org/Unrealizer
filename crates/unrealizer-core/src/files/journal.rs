// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors

//! Durable export batch records in the user's state directory.

use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, Error, ErrorKind, Result};
use std::path::{Path, PathBuf};

use serde::{de::DeserializeOwned, Deserialize, Serialize};

use super::{finish_batch, replace, temp_path, StagedFile};

pub(super) struct Registry {
    pub(super) root: PathBuf,
    _lock: File,
}

#[derive(Deserialize, Serialize)]
struct TargetPath(#[serde(with = "super::native_path")] PathBuf);

#[cfg(test)]
std::thread_local! {
    static FAIL_MARKER_SYNC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

impl Registry {
    pub(super) fn open() -> Result<Self> {
        #[cfg(test)]
        {
            Self::open_in(&test_root())
        }
        #[cfg(not(test))]
        {
            Self::open_state(&state_dir()?)
        }
    }

    fn open_state(state: &Path) -> Result<Self> {
        private_dir_builder().recursive(true).create(state)?;
        #[cfg(unix)]
        check_permissions(state, &fs::metadata(state)?, 0o002)?;
        // The viewer's existing log directory can be writable by a group.
        Self::open_in(&state.join("unrealizer-exports"))
    }

    pub(super) fn open_in(root: &Path) -> Result<Self> {
        create_state_dir(root, 0o077)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(root.join("lock"))?;
        lock.lock()?;
        Ok(Self {
            root: fs::canonicalize(root)?,
            _lock: lock,
        })
    }

    pub(super) fn recover(&self, targets: &[&Path]) -> Result<()> {
        for record in fs::read_dir(&self.root)? {
            let record = record?;
            let path = record.path();
            if journal_state(&path).is_none() || !record.file_type()?.is_file() {
                continue;
            }
            let index_path = path.with_extension("index");
            let index = read_index(&index_path);
            let entries = match (read_record::<Vec<StagedFile>>(&path), index) {
                (Ok(entries), Ok(index)) if !index_matches(&index, &entries) => {
                    let err = journal_error(
                        &path,
                        Error::new(ErrorKind::InvalidData, "target index and journal disagree"),
                    );
                    let known_targets = entries
                        .iter()
                        .map(|entry| entry.target.as_path())
                        .chain(index.iter().map(|target| target.0.as_path()));
                    if overlaps(known_targets, targets) {
                        return Err(err);
                    }
                    tracing::warn!("{err}. Recovery is blocked for the journal's targets");
                    continue;
                }
                (Ok(entries), _) => entries,
                (Err(err), Ok(index)) => {
                    let err = journal_error(&path, err);
                    if overlaps(index.iter().map(|target| target.0.as_path()), targets) {
                        return Err(err);
                    }
                    tracing::warn!("{err}. Recovery is blocked for the journal's targets");
                    continue;
                }
                (Err(err), Err(index_err)) => {
                    let err = journal_error(&path, err);
                    return Err(Error::new(
                        err.kind(),
                        format!(
                            "{err}. Cannot determine affected targets from {}: {index_err}",
                            index_path.display()
                        ),
                    ));
                }
            };
            if overlaps(entries.iter().map(|entry| entry.target.as_path()), targets) {
                #[cfg(unix)]
                let mut entries = entries;
                #[cfg(unix)]
                for entry in &mut entries {
                    entry.rebind_volume();
                }
                self.finish(&path, &entries)?;
            }
        }
        Ok(())
    }

    pub(super) fn begin(&self, entries: &[StagedFile]) -> Result<PathBuf> {
        let pending = loop {
            let path = temp_path(&self.root, "pending");
            if path.try_exists()?
                || path.with_extension("committed").try_exists()?
                || path.with_extension("index").try_exists()?
            {
                continue;
            }
            break path;
        };
        let targets: Vec<_> = entries
            .iter()
            .map(|entry| TargetPath(entry.target.clone()))
            .collect();
        // Durable target information must exist before the batch can become visible.
        self.publish(&pending.with_extension("index"), &targets)?;
        self.publish(&pending, entries)?;
        Ok(pending)
    }

    fn publish(&self, path: &Path, data: &(impl Serialize + ?Sized)) -> Result<()> {
        let (temp, mut file) = loop {
            let temp = temp_path(&self.root, "tmp");
            match OpenOptions::new().write(true).create_new(true).open(&temp) {
                Ok(file) => break (temp, file),
                Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(journal_error(&temp, err)),
            }
        };
        let written = serde_json::to_vec(data)
            .map_err(Error::from)
            .and_then(|bytes| std::io::Write::write_all(&mut file, &bytes))
            .and_then(|()| file.sync_all());
        drop(file);
        if let Err(err) = written.and_then(|()| replace::no_replace(&temp, path)) {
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
            return Err(journal_error(path, err));
        }
        sync_directory(&self.root).map_err(|err| journal_error(path, err))
    }

    pub(super) fn mark_complete(&self, path: &mut PathBuf) -> Result<()> {
        let committed = path.with_extension("committed");
        replace::no_replace(path, &committed).map_err(|err| journal_error(path, err))?;
        *path = committed;
        #[cfg(test)]
        if FAIL_MARKER_SYNC.with(|fail| fail.replace(false)) {
            return Err(journal_error(
                path,
                Error::other("injected commit marker sync failure"),
            ));
        }
        sync_directory(&self.root).map_err(|err| journal_error(path, err))
    }

    #[cfg(test)]
    pub(super) fn fail_next_marker_sync() {
        FAIL_MARKER_SYNC.with(|fail| fail.set(true));
    }

    pub(super) fn finish(&self, path: &Path, entries: &[StagedFile]) -> Result<()> {
        let committed = journal_state(path).ok_or_else(|| {
            journal_error(
                path,
                Error::new(ErrorKind::InvalidInput, "unrecognized journal state"),
            )
        })?;
        (|| {
            // A previous process may have renamed the marker but failed to sync it.
            if committed {
                sync_directory(&self.root)?;
            }
            finish_batch(entries, committed)?;
            fs::remove_file(path)?;
            // Keep the index until journal removal is durable.
            sync_directory(&self.root)?;
            match fs::remove_file(path.with_extension("index")) {
                Ok(()) => sync_directory(&self.root),
                Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
                Err(err) => Err(err),
            }
        })()
        .map_err(|err| journal_error(path, err))
    }
}

fn overlaps<'a>(paths: impl IntoIterator<Item = &'a Path>, targets: &[&Path]) -> bool {
    paths
        .into_iter()
        .any(|path| targets.iter().any(|target| same_target(path, target)))
}

fn read_record<T: DeserializeOwned>(path: &Path) -> Result<T> {
    serde_json::from_reader(BufReader::new(File::open(path)?)).map_err(Error::from)
}

fn read_index(path: &Path) -> Result<Vec<TargetPath>> {
    let targets: Vec<TargetPath> = read_record(path)?;
    if targets.is_empty() || targets.iter().any(|target| !target.0.is_absolute()) {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "invalid journal target index",
        ));
    }
    Ok(targets)
}

fn index_matches(index: &[TargetPath], entries: &[StagedFile]) -> bool {
    index.len() == entries.len()
        && index
            .iter()
            .zip(entries)
            .all(|(target, entry)| same_target(&target.0, &entry.target))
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
    check_permissions(path, &meta, _forbidden)?;
    if created {
        if let Some(parent) = path.parent() {
            sync_directory(parent)?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn check_permissions(path: &Path, meta: &fs::Metadata, forbidden: u32) -> Result<()> {
    use std::os::unix::fs::MetadataExt;

    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    // SAFETY: geteuid takes no arguments and returns the effective uid_t,
    // an unsigned 32-bit integer on the supported Unix platforms.
    let owner = unsafe { geteuid() };
    if meta.uid() != owner || meta.mode() & forbidden != 0 {
        return Err(Error::new(
            ErrorKind::PermissionDenied,
            format!(
                "{} has unsafe permissions for export journals",
                path.display()
            ),
        ));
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

#[cfg(test)]
mod tests {
    use super::super::StagedFiles;
    use super::*;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let path = temp_path(&test_root(), "registry-test");
            private_dir_builder().create(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn group_writable_state_and_viewer_logs_keep_a_private_journal_directory() {
        let dir = TestDir::new();
        let logs = dir.0.join("unrealizer/logs");
        fs::create_dir_all(&logs).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&dir.0, fs::Permissions::from_mode(0o775)).unwrap();
            fs::set_permissions(logs.parent().unwrap(), fs::Permissions::from_mode(0o775)).unwrap();
        }
        let registry = Registry::open_state(&dir.0).unwrap();
        assert_eq!(
            registry.root,
            fs::canonicalize(dir.0.join("unrealizer-exports")).unwrap()
        );
        assert!(logs.is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let state = fs::metadata(&dir.0).unwrap();
            let root = fs::metadata(&registry.root).unwrap();
            assert_eq!(state.mode() & 0o777, 0o775);
            assert_eq!(root.uid(), state.uid());
            assert_eq!(root.mode() & 0o777, 0o700);
            assert_eq!(
                fs::metadata(logs.parent().unwrap()).unwrap().mode() & 0o777,
                0o775
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn world_writable_state_and_group_writable_registry_are_rejected() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TestDir::new();
        fs::set_permissions(&dir.0, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(
            matches!(Registry::open_state(&dir.0), Err(err) if err.kind() == ErrorKind::PermissionDenied)
        );

        fs::set_permissions(&dir.0, fs::Permissions::from_mode(0o775)).unwrap();
        let root = dir.0.join("unrealizer-exports");
        private_dir_builder().create(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o775)).unwrap();
        assert!(
            matches!(Registry::open_state(&dir.0), Err(err) if err.kind() == ErrorKind::PermissionDenied)
        );
    }

    #[test]
    fn damaged_journal_blocks_only_its_indexed_targets() {
        let dir = TestDir::new();
        let output = dir.0.join("output.gltf");
        let mut batch = StagedFiles::default();
        batch.stage(&output, b"new").unwrap();
        let registry = Registry::open_in(&dir.0.join("journals")).unwrap();
        let journal = registry.begin(&batch.entries).unwrap();
        fs::write(&journal, b"[{").unwrap();

        let unrelated = dir.0.join("other.gltf");
        registry.recover(&[&unrelated]).unwrap();
        let err = registry.recover(&[&batch.entries[0].target]).unwrap_err();
        assert!(err.to_string().contains(&journal.display().to_string()));
        assert!(journal.exists());
        assert!(journal.with_extension("index").exists());

        fs::remove_file(journal.with_extension("index")).unwrap();
        let err = registry.recover(&[&unrelated]).unwrap_err();
        assert!(err
            .to_string()
            .contains("Cannot determine affected targets"));
        assert!(journal.exists());
    }

    #[test]
    fn successful_recovery_removes_the_index_and_only_replays_matching_batches() {
        let dir = TestDir::new();
        let registry = Registry::open_in(&dir.0.join("journals")).unwrap();
        for committed in [false, true] {
            let output = dir.0.join(format!("output-{committed}.gltf"));
            fs::write(&output, b"old").unwrap();
            let mut batch = StagedFiles::default();
            batch.stage(&output, b"new").unwrap();
            let mut journal = registry.begin(&batch.entries).unwrap();
            batch.entries[0].install().unwrap();
            if committed {
                Registry::fail_next_marker_sync();
                let err = registry.mark_complete(&mut journal).unwrap_err();
                assert!(err
                    .to_string()
                    .contains("injected commit marker sync failure"));
                assert_eq!(journal.extension().unwrap(), "committed");
            }

            registry.recover(&[&dir.0.join("other.gltf")]).unwrap();
            assert!(journal.exists());
            let index = journal.with_extension("index");
            assert!(index.exists());

            registry.recover(&[&batch.entries[0].target]).unwrap();
            assert!(!journal.exists());
            assert!(!index.exists());
            assert_eq!(
                fs::read(&output).unwrap(),
                if committed { b"new" } else { b"old" }
            );
        }
    }
}
