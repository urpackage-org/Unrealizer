// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Writing files without losing the ones the user already has.
//!
//! [`write_atomic`] keeps the old file when a write fails. [`OutputGuard`]
//! stops a command from writing over its own input, over a game file, or over
//! another file it has just written.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{Error, ErrorKind, Result, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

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

/// Stages related output files before replacing any of their destinations.
/// Dropping an uncommitted batch removes its staged files.
#[derive(Debug, Default)]
pub struct StagedFiles {
    entries: Vec<StagedFile>,
    outputs: OutputGuard,
}

#[derive(Debug)]
struct StagedFile {
    target: PathBuf,
    original: Option<FileState>,
    temporary: Option<PathBuf>,
    installed: Option<FileState>,
    backup: Option<PathBuf>,
}

impl StagedFiles {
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
        writable_file(&target)?;
        let original = FileState::read(&target)?;
        let (temporary, mut file) = create_temp(target.parent().unwrap())?;
        let entry = StagedFile {
            target,
            original,
            temporary: Some(temporary),
            installed: None,
            backup: None,
        };
        let written = (|| {
            if let Some(original) = &entry.original {
                set_permissions_if_different(&file, &original.permissions)?;
            }
            file.write_all(bytes)?;
            file.sync_all()
        })();
        drop(file);
        written?;
        self.outputs.claim(entry.target.clone())?;
        self.entries.push(entry);
        Ok(())
    }

    /// Installs the files in staging order. On an install error, restores the
    /// files it replaced and removes its new outputs. Any backup it cannot
    /// restore is kept on disk and reported in the error.
    pub fn commit(mut self) -> Result<()> {
        // Keep overlapping batches in this process from interleaving their
        // installs and rollbacks.
        static COMMIT: Mutex<()> = Mutex::new(());
        let _commit = COMMIT
            .lock()
            .map_err(|_| Error::other("another output batch failed during commit"))?;
        for index in 0..self.entries.len() {
            if let Err(error) = self.entries[index].install() {
                let target = self.entries[index].target.display();
                let mut message = format!("could not write {target}: {error}");
                for entry in self.entries[..=index].iter_mut().rev() {
                    if let Err(rollback) = entry.restore() {
                        use std::fmt::Write as _;
                        let _ = write!(message, "; {rollback}");
                    }
                }
                return Err(Error::new(error.kind(), message));
            }
        }

        let errors: Vec<_> = self
            .entries
            .iter()
            .filter_map(|entry| entry.discard_backup().err())
            .map(|error| error.to_string())
            .collect();
        if errors.is_empty() {
            Ok(())
        } else {
            Err(Error::other(format!(
                "outputs were written but backup cleanup failed: {}",
                errors.join("; ")
            )))
        }
    }
}

impl StagedFile {
    fn install(&mut self) -> Result<()> {
        writable_file(&self.target)?;
        self.check_original()?;
        let temporary = self.temporary.as_ref().unwrap();
        let staged = FileState::read(temporary)?
            .ok_or_else(|| Error::new(ErrorKind::NotFound, "staged output is missing"))?;

        if let Some(original) = &self.original {
            let backup = self.make_backup(original)?;
            self.backup = Some(backup);
            self.check_backup(self.backup.as_ref().unwrap())?;
        }
        self.check_original()?;
        fs::rename(temporary, &self.target)?;
        self.temporary = None;
        self.installed = Some(staged);
        Ok(())
    }

    fn check_original(&self) -> Result<()> {
        if FileState::read(&self.target)? != self.original {
            return Err(refuse(
                "destination changed while staging the output".into(),
            ));
        }
        Ok(())
    }

    fn make_backup(&self, original: &FileState) -> Result<PathBuf> {
        let parent = self.target.parent().unwrap();
        #[cfg(unix)]
        let builder = {
            use std::os::unix::fs::DirBuilderExt;
            let mut builder = fs::DirBuilder::new();
            builder.mode(0o700);
            builder
        };
        #[cfg(not(unix))]
        let builder = fs::DirBuilder::new();
        let dir = loop {
            let dir = temp_path(parent, "backup");
            match builder.create(&dir) {
                Ok(()) => break dir,
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        };
        let backup = dir.join(self.target.file_name().unwrap());
        let saved = (|| {
            if fs::hard_link(&self.target, &backup).is_err() {
                let mut source = fs::File::open(&self.target)?;
                let mut file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&backup)?;
                std::io::copy(&mut source, &mut file)?;
                set_permissions_if_different(&file, &original.permissions)?;
                file.set_times(fs::FileTimes::new().set_modified(original.modified))?;
                file.sync_all()?;
            }
            Ok(())
        })();
        if let Err(e) = saved {
            let _ = fs::remove_file(&backup);
            let _ = fs::remove_dir(&dir);
            return Err(e);
        }
        Ok(backup)
    }

    fn restore(&self) -> Result<()> {
        let Some(installed) = &self.installed else {
            return self.discard_backup();
        };
        let restored = (|| {
            if let Some(backup) = &self.backup {
                self.check_backup(backup)?;
            }
            if FileState::read(&self.target)?.as_ref() != Some(installed) {
                return Err(refuse("installed output changed before rollback".into()));
            }
            if let Some(backup) = &self.backup {
                fs::rename(backup, &self.target)?;
                let _ = remove_backup_dir(backup);
            } else {
                fs::remove_file(&self.target)?;
            }
            Ok(())
        })();
        restored.map_err(|e: Error| {
            let recovery = self.backup.as_ref().map_or_else(String::new, |backup| {
                format!(" (backup at {})", backup.display())
            });
            Error::new(
                e.kind(),
                format!(
                    "could not roll back {}{recovery}: {e}",
                    self.target.display()
                ),
            )
        })
    }

    fn check_backup(&self, backup: &Path) -> Result<()> {
        let unchanged = FileState::read(backup)?.is_some_and(|saved| {
            let original = self.original.as_ref().unwrap();
            saved.size == original.size
                && saved.permissions == original.permissions
                && saved.hash == original.hash
        });
        if !unchanged {
            return Err(refuse("backup has changed".into()));
        }
        Ok(())
    }

    fn discard_backup(&self) -> Result<()> {
        if let Some(backup) = &self.backup {
            self.check_backup(backup)
                .and_then(|()| fs::remove_file(backup))
                .and_then(|()| remove_backup_dir(backup))
                .map_err(|e| {
                    Error::new(
                        e.kind(),
                        format!("could not remove backup at {}: {e}", backup.display()),
                    )
                })?;
        }
        Ok(())
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        if let Some(temporary) = &self.temporary {
            let _ = fs::remove_file(temporary);
        }
    }
}

fn remove_backup_dir(backup: &Path) -> Result<()> {
    fs::remove_dir(backup.parent().unwrap())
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

#[derive(Debug, PartialEq, Eq)]
struct FileState {
    id: FileId,
    size: u64,
    permissions: fs::Permissions,
    modified: std::time::SystemTime,
    hash: u64,
}

impl FileState {
    fn read(path: &Path) -> Result<Option<Self>> {
        use std::hash::Hasher;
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
        let permissions = meta.permissions();
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        let mut buffer = [0; 16 * 1024];
        let mut left = size;
        while left > 0 {
            let count = left.min(buffer.len() as u64) as usize;
            file.read_exact(&mut buffer[..count])?;
            hash.write(&buffer[..count]);
            left -= count as u64;
        }
        let after = file.metadata()?;
        if after.len() != size
            || after.modified()? != modified
            || after.permissions() != permissions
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
#[cfg(unix)]
type FileId = (u64, u64);
#[cfg(windows)]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum FileId {
    Handle(u32, u32, u32),
    Path(String),
}
#[cfg(not(any(unix, windows)))]
type FileId = String;

#[cfg(windows)]
fn windows_handle_id(path: &Path) -> Option<(u32, u32, u32)> {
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

    let file = std::fs::File::open(path).ok()?;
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
        std::fs::metadata(path).ok().map(|m| (m.dev(), m.ino()))
    }
    #[cfg(windows)]
    {
        if let Some((vol, hi, lo)) = windows_handle_id(path) {
            return Some(FileId::Handle(vol, hi, lo));
        }
        let real = std::fs::canonicalize(path).ok()?;
        Some(FileId::Path(real.to_string_lossy().to_lowercase()))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let real = std::fs::canonicalize(path).ok()?;
        Some(real.to_string_lossy().to_lowercase())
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
        fs::remove_file(files.entries[2].temporary.as_ref().unwrap()).unwrap();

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
            if let Some(backup) = &entry.backup {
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
