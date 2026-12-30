// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors

//! Track temporary files before the batch is ready to install. No original
//! can be displaced while this record is the only record of the export.

use std::fs::TryLockError;
use std::io::{BufRead, BufReader};

use super::*;

#[derive(Debug)]
pub(super) struct Tracker {
    path: PathBuf,
    file: fs::File,
    failed: bool,
}

#[derive(Serialize, Deserialize)]
struct Incoming {
    #[serde(with = "super::native_path")]
    path: PathBuf,
    parent: FileId,
    directory: FileId,
    file: FileId,
}

impl Tracker {
    // Creation and collection run under the registry lock. Writing a large
    // export only holds a lock on its own record, never on the whole registry.
    pub(super) fn start(registry: &journal::Registry) -> Result<Self> {
        for item in fs::read_dir(&registry.root)? {
            let item = item?;
            let path = item.path();
            if path.extension().is_some_and(|ext| ext == "writing") && item.file_type()?.is_file() {
                if let Err(error) = collect(&path) {
                    tracing::warn!(
                        "could not reclaim staged export {}: {error}",
                        path.display()
                    );
                }
            }
        }
        loop {
            let path = temp_path(&registry.root, "writing");
            match OpenOptions::new()
                .create_new(true)
                .write(true)
                .read(true)
                .open(&path)
            {
                Ok(file) => {
                    file.lock()?;
                    sync_dir(&registry.root)?;
                    return Ok(Self {
                        path,
                        file,
                        failed: false,
                    });
                }
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
    }

    pub(super) fn record(&mut self, path: &Path, parent: &FileId, id: &FileId) -> Result<()> {
        if self.failed {
            return Err(Error::other(
                "staging registration failed, start a new batch",
            ));
        }
        let entry = Incoming {
            path: path.to_owned(),
            parent: parent.clone(),
            directory: directory_id(path.parent().unwrap())?,
            file: id.clone(),
        };
        let mut line = serde_json::to_vec(&entry)?;
        line.push(b'\n');
        // A short final line can only refer to a file that is still empty.
        self.failed = true;
        self.file.write_all(&line)?;
        self.file.sync_all()?;
        self.failed = false;
        Ok(())
    }

    pub(super) fn finish(self) -> Result<()> {
        // Delete while locked. Rust's Windows file handles allow sharing delete.
        remove_if_present(&self.path)?;
        drop(self.file);
        sync_dir(self.path.parent().unwrap())
    }
}

fn collect(path: &Path) -> Result<()> {
    let file = OpenOptions::new().read(true).write(true).open(path)?;
    match file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Ok(()),
        Err(TryLockError::Error(error)) => return Err(error),
    }
    let mut reader = BufReader::new(&file);
    let mut line = Vec::new();
    let mut result = Ok(());
    while reader.read_until(b'\n', &mut line)? != 0 {
        if line.last() != Some(&b'\n') {
            break;
        }
        if let Err(e) = serde_json::from_slice::<Incoming>(&line)
            .map_err(Error::from)
            .and_then(|entry| entry.discard())
        {
            result = Err(e);
        }
        line.clear();
    }
    result?;
    remove_if_present(path)
}

impl Incoming {
    fn discard(&self) -> Result<()> {
        let dir = self
            .path
            .parent()
            .ok_or_else(|| Error::other("invalid staging path"))?;
        let parent = dir
            .parent()
            .ok_or_else(|| Error::other("invalid staging parent"))?;
        if directory_id(parent)? != self.parent {
            return Err(refuse("staging volume or parent has changed".into()));
        }
        if !present(dir)? {
            return Ok(());
        }
        if directory_id(dir)? != self.directory || matches!(self.directory, FileId::Path(_)) {
            return Err(refuse("cannot identify original staging directory".into()));
        }
        if present(&self.path)? {
            if !fs::symlink_metadata(&self.path)?.is_file()
                || matches!(self.file, FileId::Path(_))
                || file_id(&self.path).as_ref() != Some(&self.file)
            {
                return Err(refuse(format!(
                    "preserving changed file {}",
                    self.path.display()
                )));
            }
            fs::remove_file(&self.path)?;
        }
        fs::remove_dir(dir)?;
        sync_dir(parent)
    }
}
