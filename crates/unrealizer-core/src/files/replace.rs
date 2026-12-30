// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors

use std::io::{Error, ErrorKind, Result};
use std::path::Path;

/// Replaces an existing destination and saves the actual displaced object.
/// Source and backup must be distinct names reserved in the caller's private
/// recovery directory, with backup initially absent.
///
/// An error does not imply that the destination is unchanged. On Unix, if
/// moving the displaced object to backup fails after the exchange, it remains
/// at source. On Windows, ReplaceFileW error 1177 can leave the displaced file
/// at backup and the replacement at source, with the destination missing.
pub(super) fn replace(source: &Path, destination: &Path, backup: &Path) -> Result<()> {
    platform::replace(source, destination, backup)
}

/// Moves a source to an unoccupied destination on the same filesystem.
pub(super) fn no_replace(source: &Path, destination: &Path) -> Result<()> {
    platform::no_replace(source, destination)
}

#[cfg(any(
    all(target_os = "linux", any(target_env = "gnu", target_env = "musl")),
    target_os = "macos"
))]
mod platform {
    use super::*;
    #[cfg(target_env = "musl")]
    use std::ffi::c_long;
    #[cfg(any(target_env = "gnu", target_os = "macos"))]
    use std::ffi::{c_char, c_int};
    use std::ffi::{c_uint, CString};
    use std::os::unix::ffi::OsStrExt;

    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe extern "C" {
        fn renameat2(
            source_dir: c_int,
            source: *const c_char,
            destination_dir: c_int,
            destination: *const c_char,
            flags: c_uint,
        ) -> c_int;
    }

    #[cfg(target_env = "musl")]
    unsafe extern "C" {
        fn syscall(number: c_long, ...) -> c_long;
    }

    #[cfg(target_os = "macos")]
    unsafe extern "C" {
        fn renamex_np(source: *const c_char, destination: *const c_char, flags: c_uint) -> c_int;
    }

    #[cfg(target_os = "linux")]
    const NO_REPLACE: c_uint = 1; // RENAME_NOREPLACE
    #[cfg(target_os = "macos")]
    const NO_REPLACE: c_uint = 4; // RENAME_EXCL
    const EXCHANGE: c_uint = 2; // RENAME_EXCHANGE on Linux, RENAME_SWAP on macOS

    fn rename(source: &Path, destination: &Path, flags: c_uint) -> Result<()> {
        let encode = |path: &Path| {
            CString::new(path.as_os_str().as_bytes())
                .map_err(|_| Error::new(ErrorKind::InvalidInput, "path contains a NUL byte"))
        };
        let source = encode(source)?;
        let destination = encode(destination)?;

        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        let status = {
            const AT_FDCWD: c_int = -100;
            // SAFETY: Both C strings remain valid for the call. AT_FDCWD
            // selects the working directory for any relative path.
            unsafe {
                renameat2(
                    AT_FDCWD,
                    source.as_ptr(),
                    AT_FDCWD,
                    destination.as_ptr(),
                    flags,
                )
            }
        };
        #[cfg(target_env = "musl")]
        let status = {
            // Linux UAPI: SYS_renameat2 for the supported musl ABIs.
            let number: c_long = match std::env::consts::ARCH {
                "x86_64" => 316,
                "aarch64" => 276,
                "x86" => 353,
                "arm" => 382,
                _ => {
                    return Err(Error::new(
                        ErrorKind::Unsupported,
                        "atomic rename is unavailable on this Linux musl architecture",
                    ));
                }
            };
            const AT_FDCWD: c_long = -100;
            // SAFETY: On the listed ABIs pointers fit in a C long, musl's
            // variadic syscall argument type. Both strings live for the call.
            unsafe {
                syscall(
                    number,
                    AT_FDCWD,
                    source.as_ptr() as c_long,
                    AT_FDCWD,
                    destination.as_ptr() as c_long,
                    flags as c_long,
                )
            }
        };
        #[cfg(target_os = "macos")]
        // SAFETY: Both C strings remain valid for the duration of the call.
        let status = unsafe { renamex_np(source.as_ptr(), destination.as_ptr(), flags) };

        if status == 0 {
            Ok(())
        } else {
            let error = Error::last_os_error();
            if matches!(
                error.kind(),
                ErrorKind::Unsupported | ErrorKind::InvalidInput
            ) {
                let operation = if flags == EXCHANGE {
                    "exchange"
                } else {
                    "move without replacement"
                };
                return Err(Error::new(error.kind(), format!(
                    "filesystem rejected atomic {operation}, use a local volume that supports it: {error}"
                )));
            }
            Err(error)
        }
    }

    pub(super) fn replace(source: &Path, destination: &Path, backup: &Path) -> Result<()> {
        rename(source, destination, EXCHANGE)?;
        no_replace(source, backup).map_err(|error| {
            Error::new(
                error.kind(),
                format!(
                    "replacement installed, could not move displaced file from {} to {}: {error}",
                    source.display(),
                    backup.display()
                ),
            )
        })
    }

    pub(super) fn no_replace(source: &Path, destination: &Path) -> Result<()> {
        rename(source, destination, NO_REPLACE)
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::null_mut;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn ReplaceFileW(
            destination: *const u16,
            source: *const u16,
            backup: *const u16,
            flags: u32,
            exclude: *mut c_void,
            reserved: *mut c_void,
        ) -> i32;
        fn MoveFileExW(source: *const u16, destination: *const u16, flags: u32) -> i32;
    }

    fn encode(path: &Path) -> Result<Vec<u16>> {
        let mut wide: Vec<_> = path.as_os_str().encode_wide().collect();
        if wide.contains(&0) {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "path contains a NUL code unit",
            ));
        }
        wide.push(0);
        Ok(wide)
    }

    fn result(status: i32) -> Result<()> {
        if status == 0 {
            Err(Error::last_os_error())
        } else {
            Ok(())
        }
    }

    pub(super) fn replace(source: &Path, destination: &Path, backup: &Path) -> Result<()> {
        // The private recovery directory lets us check that the backup name
        // is unused without racing updates to the public destination.
        match std::fs::symlink_metadata(backup) {
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error),
            Ok(_) => {
                return Err(Error::new(
                    ErrorKind::AlreadyExists,
                    "backup already exists",
                ))
            }
        }
        let source = encode(source)?;
        let destination = encode(destination)?;
        let backup = encode(backup)?;
        // SAFETY: All path arguments are NUL-terminated wide strings that
        // remain valid for the call. Both reserved parameters must be null.
        result(unsafe {
            ReplaceFileW(
                destination.as_ptr(),
                source.as_ptr(),
                backup.as_ptr(),
                0,
                null_mut(),
                null_mut(),
            )
        })
    }

    pub(super) fn no_replace(source: &Path, destination: &Path) -> Result<()> {
        let source = encode(source)?;
        let destination = encode(destination)?;
        // SAFETY: Both path arguments are NUL-terminated wide strings. A zero
        // flags value disallows replacement and cross-volume copying.
        result(unsafe { MoveFileExW(source.as_ptr(), destination.as_ptr(), 0) })
    }
}

#[cfg(not(any(
    all(target_os = "linux", any(target_env = "gnu", target_env = "musl")),
    target_os = "macos",
    windows
)))]
mod platform {
    use super::*;

    pub(super) fn replace(_source: &Path, _destination: &Path, _backup: &Path) -> Result<()> {
        Err(Error::new(
            ErrorKind::Unsupported,
            "atomic replacement with backup is unavailable on this platform",
        ))
    }

    pub(super) fn no_replace(_source: &Path, _destination: &Path) -> Result<()> {
        Err(Error::new(
            ErrorKind::Unsupported,
            "atomic move without replacement is unavailable on this platform",
        ))
    }
}

#[cfg(all(
    test,
    any(
        all(target_os = "linux", target_env = "gnu"),
        all(
            target_os = "linux",
            target_env = "musl",
            any(
                target_arch = "x86_64",
                target_arch = "aarch64",
                target_arch = "x86",
                target_arch = "arm"
            )
        ),
        target_os = "macos",
        windows
    )
))]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let root = std::env::temp_dir();
            loop {
                let dir = super::super::temp_path(&root, "replacement-test");
                match fs::create_dir(&dir) {
                    Ok(()) => return Self(dir),
                    Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("could not create {}: {error}", dir.display()),
                }
            }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn replacement_requires_an_existing_destination_and_preserves_the_displaced_file() {
        let dir = TempDir::new();
        let source = dir.0.join("staged-é");
        let destination = dir.0.join("output-é");
        let backup = dir.0.join("recovery-é");
        fs::write(&source, b"new").unwrap();
        assert!(replace(&source, &destination, &backup).is_err());
        assert_eq!(fs::read(&source).unwrap(), b"new");
        assert!(!destination.exists());
        assert!(!backup.exists());

        fs::write(&destination, b"actual original").unwrap();
        replace(&source, &destination, &backup).unwrap();
        assert_eq!(fs::read(&destination).unwrap(), b"new");
        assert_eq!(fs::read(&backup).unwrap(), b"actual original");
        assert!(!source.exists());
    }

    #[test]
    fn moving_without_replacement_keeps_an_existing_destination() {
        let dir = TempDir::new();
        let source = dir.0.join("staged");
        let destination = dir.0.join("output");
        fs::write(&source, b"new").unwrap();
        fs::write(&destination, b"original").unwrap();
        assert!(no_replace(&source, &destination).is_err());
        assert_eq!(fs::read(&source).unwrap(), b"new");
        assert_eq!(fs::read(&destination).unwrap(), b"original");

        fs::remove_file(&destination).unwrap();
        no_replace(&source, &destination).unwrap();
        assert!(!source.exists());
        assert_eq!(fs::read(&destination).unwrap(), b"new");
    }

    #[cfg(unix)]
    #[test]
    fn failed_backup_move_leaves_the_displaced_file_at_source() {
        let dir = TempDir::new();
        let source = dir.0.join("staged");
        let destination = dir.0.join("output");
        let backup = dir.0.join("recovery");
        fs::write(&source, b"new").unwrap();
        fs::write(&destination, b"actual original").unwrap();
        fs::write(&backup, b"keep").unwrap();
        assert_eq!(
            replace(&source, &destination, &backup).unwrap_err().kind(),
            ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&source).unwrap(), b"actual original");
        assert_eq!(fs::read(&destination).unwrap(), b"new");
        assert_eq!(fs::read(&backup).unwrap(), b"keep");
    }
}
