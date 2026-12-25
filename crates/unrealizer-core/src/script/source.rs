// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Getting UnrealScript source: the `ScriptText` text buffers that UE1/UE2
//! (and uncooked UE3) script packages carry, and plain `.uc` files on disk.
//!
//! This is what `ucc batchexport <Pkg>.u class uc` reads: the compiler keeps
//! each class's original source in a `TextBuffer` export named `ScriptText`
//! whose outer is the class. Shipped UE3 games (UT3) cook it out, so for
//! those we report that the source is stripped rather than guessing.
//! Decompiling bytecode back to source is not attempted here.

use std::path::{Path, PathBuf};

use crate::assets::common::object_name;
use crate::binary::BinaryReader;
use crate::package::compact_index::read_compact_index;
use crate::package::EngineGeneration;
use crate::package::ObjectRef;
use crate::package::Package;

use super::Dialect;

/// One class's source text, wherever it came from.
#[derive(Debug, Clone)]
pub struct ClassSource {
    /// Class name (`Weapon`, `xMutator`...).
    pub class: String,
    /// Package the class lives in (`Engine`, `XWeapons`...).
    pub package: String,
    pub dialect: Dialect,
    pub text: String,
    /// The `.uc` file, or the `.u` package the text was read from.
    pub origin: PathBuf,
    /// True when the text came out of a compiled package (read-only).
    pub from_package: bool,
}

/// What a script package holds, for the class browser.
#[derive(Debug, Clone)]
pub struct PackageScripts {
    pub package: String,
    pub dialect: Dialect,
    pub sources: Vec<ClassSource>,
    /// Class exports that carry no source text (cooked/stripped).
    pub stripped_classes: Vec<String>,
}

impl PackageScripts {
    /// Why there is nothing to show, when the package holds no class source.
    pub fn empty_reason(&self) -> Option<String> {
        if !self.sources.is_empty() {
            return None;
        }
        Some(if self.stripped_classes.is_empty() {
            format!(
                "{} has no UnrealScript. It holds content only, such as meshes, textures or sounds.",
                self.package
            )
        } else {
            format!(
                "{} has {} classes but no UnrealScript source. The source was removed when the package was cooked.",
                self.package,
                self.stripped_classes.len()
            )
        })
    }
}

/// Read every class's `ScriptText` from a compiled script package (`.u`).
pub fn read_package_scripts(path: &Path) -> std::io::Result<PackageScripts> {
    let (pkg, data) = Package::open(path).map_err(|e| {
        std::io::Error::other(format!(
            "{}: {e}. Shipped UE3 script packages are compressed and cooked without source.",
            path.display()
        ))
    })?;
    let package = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let dialect = Dialect::from_generation(pkg.header.generation);
    if !pkg.header.compressed_chunks.is_empty() {
        return Err(std::io::Error::other(format!(
            "{} is a compressed cooked package; its script source was stripped when the game shipped",
            path.display()
        )));
    }

    let mut sources = Vec::new();
    let mut classes_with_text = std::collections::HashSet::new();
    for export in &pkg.exports {
        if !export.object_name.eq_ignore_ascii_case("ScriptText") {
            continue;
        }
        if !object_name(&pkg, export.class).eq_ignore_ascii_case("TextBuffer") {
            continue;
        }
        let ObjectRef::Export(owner) = export.outer else {
            continue;
        };
        let Some(owner_export) = pkg.exports.get(owner as usize) else {
            continue;
        };
        // Only class-level buffers (a class export has a null class ref);
        // some games also keep a buffer per function.
        if owner_export.class != ObjectRef::Null {
            continue;
        }
        let start = export.serial_offset.max(0) as usize;
        let end = start.saturating_add(export.serial_size.max(0) as usize);
        let Some(bytes) = data.get(start..end) else {
            continue;
        };
        if let Some(text) = package_text_buffer(bytes, &pkg.header) {
            classes_with_text.insert(owner_export.object_name.to_ascii_lowercase());
            sources.push(ClassSource {
                class: owner_export.object_name.clone(),
                package: package.clone(),
                dialect,
                text: normalize_newlines(&text),
                origin: path.to_path_buf(),
                from_package: true,
            });
        }
    }
    let mut stripped_classes: Vec<String> = pkg
        .exports
        .iter()
        .filter(|e| e.class == ObjectRef::Null && !e.object_name.eq_ignore_ascii_case("None"))
        .filter(|e| !classes_with_text.contains(&e.object_name.to_ascii_lowercase()))
        .map(|e| e.object_name.clone())
        .collect();
    stripped_classes.sort_unstable_by_key(|s| s.to_ascii_lowercase());
    sources.sort_unstable_by_key(|s| s.class.to_ascii_lowercase());
    Ok(PackageScripts {
        package,
        dialect,
        sources,
        stripped_classes,
    })
}

/// The `Text` FString of a serialized `UTextBuffer`.
///
/// The buffer is `[object header][properties]Pos Top Text`, and the header
/// differs across versions (UE3 adds a net index, some licensees add more).
/// `Text` is always the last field and runs to the end of the export, so
/// instead of modelling every header we look for the string length prefix
/// that ends exactly at the export end, after at least `Pos` and `Top`.
pub(crate) fn package_text_buffer(
    bytes: &[u8],
    header: &crate::package::PackageHeader,
) -> Option<String> {
    let compact = matches!(
        header.generation,
        EngineGeneration::Ue1 | EngineGeneration::Ue2
    ) && !header.uses_int32_indices();
    // Some UE1 packages write this one length as a plain int32.
    let int32_too = header.generation == EngineGeneration::Ue1;
    let search = bytes.len().min(96);
    // The first prefix that fits wins: a later one could be inside the text.
    (8..search).find_map(|at| {
        text_at(bytes, at, compact)
            .or_else(|| int32_too.then(|| text_at(bytes, at, false)).flatten())
    })
}

/// The string at `at`, if its length prefix ends exactly at the end of `bytes`.
fn text_at(bytes: &[u8], at: usize, compact: bool) -> Option<String> {
    let mut r = BinaryReader::new(&bytes[at..]);
    let count = if compact {
        read_compact_index(&mut r).ok()?
    } else {
        r.read_i32().ok()?
    };
    let body = &bytes[at + r.position() as usize..];
    if count > 1 && body.len() == count as usize && body[body.len() - 1] == 0 {
        // ANSI: decode as Latin-1, which is what the games wrote.
        return Some(body[..body.len() - 1].iter().map(|&b| b as char).collect());
    }
    if count < -1 && body.len() == (-(count as i64) as usize) * 2 {
        let units: Vec<u16> = body
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return Some(String::from_utf16_lossy(&units[..units.len() - 1]));
    }
    None
}

fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// How a script or ini file stores its text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextEncoding {
    Utf8,
    /// UTF-8 after a byte order mark.
    Utf8Bom,
    /// One byte per character, like the games.
    Latin1,
    /// Two bytes per character after a byte order mark. Unreal's own tools
    /// save text this way when one byte is not enough.
    Utf16Le,
    Utf16Be,
    /// UTF-16 with no byte order mark.
    Utf16LeNoBom,
    Utf16BeNoBom,
}

impl TextEncoding {
    /// The encoding of a file that starts with (or is) `bytes`.
    pub fn of(bytes: &[u8]) -> Self {
        let wide = match bytes {
            [0xFF, 0xFE, ..] => TextEncoding::Utf16Le,
            [0xFE, 0xFF, ..] => TextEncoding::Utf16Be,
            // Unmarked UTF-16 goes first: NUL is a character in UTF-8, so
            // ASCII stored as UTF-16 passes for UTF-8 too.
            _ => match [TextEncoding::Utf16LeNoBom, TextEncoding::Utf16BeNoBom]
                .into_iter()
                .find(|wide| wide.mostly_narrow(bytes))
            {
                Some(wide) => wide,
                None if std::str::from_utf8(bytes).is_err() => return TextEncoding::Latin1,
                None if bytes.starts_with(b"\xEF\xBB\xBF") => return TextEncoding::Utf8Bom,
                None => return TextEncoding::Utf8,
            },
        };
        // Text that is not really UTF-16 must survive being saved again.
        let valid = bytes.len().is_multiple_of(2)
            && char::decode_utf16(wide.units(bytes)).all(|c| c.is_ok());
        if valid {
            wide
        } else {
            TextEncoding::Latin1
        }
    }

    fn units(self, bytes: &[u8]) -> impl Iterator<Item = u16> + '_ {
        bytes.as_chunks::<2>().0.iter().map(move |&c| match self {
            TextEncoding::Utf16Be | TextEncoding::Utf16BeNoBom => u16::from_be_bytes(c),
            _ => u16::from_le_bytes(c),
        })
    }

    /// Whether `bytes`, read this way, look like BOM-less UTF-16: either at
    /// least half are characters below U+0100, or there is a consistent run of
    /// ASCII text characters padded with NULs in this endianness only.
    fn mostly_narrow(self, bytes: &[u8]) -> bool {
        let mut narrow = 0usize;
        let mut ascii_text = 0usize;
        let mut null_units = 0usize;
        let mut other_nuls = 0usize;
        let mut other_ascii_nuls = 0usize;
        for &chunk in bytes.as_chunks::<2>().0 {
            let (lo, hi) = match self {
                TextEncoding::Utf16Be | TextEncoding::Utf16BeNoBom => (chunk[1], chunk[0]),
                _ => (chunk[0], chunk[1]),
            };
            let u = u16::from_le_bytes([lo, hi]);
            if (1..0x100).contains(&u) {
                narrow += 1;
            }
            if matches!(u, 0x09 | 0x0A | 0x0D | 0x20..=0x7E) {
                ascii_text += 1;
            }
            if u == 0 {
                null_units += 1;
            } else if lo == 0 {
                other_nuls += 1;
                if matches!(hi, 0x09 | 0x0A | 0x0D | 0x20..=0x7E) {
                    other_ascii_nuls += 1;
                }
            }
        }
        if narrow > 0 && narrow * 2 >= bytes.len() / 2 {
            return true;
        }
        bytes.len().is_multiple_of(2)
            && null_units == 0
            && ascii_text >= 4
            && other_ascii_nuls == 0
            && narrow > other_nuls * 4
    }

    /// The text of a file, without its byte order mark.
    pub fn decode(self, bytes: &[u8]) -> String {
        let text: String = match self {
            TextEncoding::Utf8 | TextEncoding::Utf8Bom => {
                String::from_utf8_lossy(bytes).into_owned()
            }
            TextEncoding::Latin1 => bytes.iter().map(|&b| b as char).collect(),
            _ => char::decode_utf16(self.units(bytes))
                .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
                .collect(),
        };
        match text.strip_prefix('\u{feff}') {
            Some(rest) => rest.to_string(),
            None => text,
        }
    }

    /// The bytes to write for `text`. Text that has no Latin-1 form is written
    /// as UTF-8 instead.
    pub fn encode(self, text: &str) -> Vec<u8> {
        let units = || std::iter::once(0xFEFF).chain(text.encode_utf16());
        match self {
            TextEncoding::Latin1 if text.chars().all(|c| (c as u32) < 256) => {
                text.chars().map(|c| c as u8).collect()
            }
            TextEncoding::Utf8 | TextEncoding::Latin1 => text.as_bytes().to_vec(),
            TextEncoding::Utf8Bom => format!("\u{feff}{text}").into_bytes(),
            TextEncoding::Utf16Le => units().flat_map(u16::to_le_bytes).collect(),
            TextEncoding::Utf16Be => units().flat_map(u16::to_be_bytes).collect(),
            TextEncoding::Utf16LeNoBom => text.encode_utf16().flat_map(u16::to_le_bytes).collect(),
            TextEncoding::Utf16BeNoBom => text.encode_utf16().flat_map(u16::to_be_bytes).collect(),
        }
    }
}

/// Read a `.uc` file. Bytes that are neither UTF-8 nor UTF-16 are taken as
/// Latin-1, like the games.
pub fn read_uc_file(path: &Path, dialect: Dialect) -> std::io::Result<ClassSource> {
    let bytes = std::fs::read(path)?;
    let text = TextEncoding::of(&bytes).decode(&bytes);
    let class = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    // <Package>/Classes/<Class>.uc
    let package = path
        .parent()
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case("Classes"))
        })
        .and_then(Path::parent)
        .and_then(Path::file_name)
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Scripts".to_string());
    Ok(ClassSource {
        class,
        package,
        dialect,
        text: normalize_newlines(&text),
        origin: path.to_path_buf(),
        from_package: false,
    })
}

/// Find `.uc` files under a folder (a game root, a mod, or one `Classes/`).
pub fn find_uc_files(root: &Path, limit: usize) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if depth < 4 {
                    stack.push((path, depth + 1));
                }
            } else if path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("uc"))
            {
                out.push(path);
                if out.len() >= limit {
                    return out;
                }
            }
        }
    }
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uc2_text_buffers_follow_package_length_encoding() {
        for (version, prefix) in [(140, vec![9]), (151, 9i32.to_le_bytes().to_vec())] {
            let data =
                crate::package::fixtures::minimal_compact_package(version, false, "Class", "X");
            let mut header =
                crate::package::PackageHeader::parse(&mut BinaryReader::new(&data)).unwrap();
            header.licensee_version = 1;
            let mut buffer = vec![0; 8];
            buffer.extend(prefix);
            buffer.extend(b"class X;\0");
            assert_eq!(
                package_text_buffer(&buffer, &header).as_deref(),
                Some("class X;")
            );
        }
    }

    #[test]
    fn ue1_text_buffers_take_compact_or_int32_lengths() {
        let data = crate::package::fixtures::minimal_compact_package(68, false, "Class", "X");
        let header = crate::package::PackageHeader::parse(&mut BinaryReader::new(&data)).unwrap();
        assert_eq!(header.generation, EngineGeneration::Ue1);
        for prefix in [vec![9], 9i32.to_le_bytes().to_vec()] {
            let mut buffer = vec![0; 8];
            buffer.extend(prefix);
            buffer.extend(b"class X;\0");
            assert_eq!(
                package_text_buffer(&buffer, &header).as_deref(),
                Some("class X;")
            );
        }
    }

    #[test]
    fn unmarked_utf16_and_utf8_marks_survive_saving() {
        let text = "class X extends Actor;\r\n// é\r\n";
        let le: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let be: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
        let marked = format!("\u{feff}{text}").into_bytes();
        for bytes in [le, be, marked] {
            let encoding = TextEncoding::of(&bytes);
            assert_eq!(encoding.decode(&bytes), text, "{encoding:?}");
            assert_eq!(encoding.encode(text), bytes, "{encoding:?}");
        }
    }

    #[test]
    fn wide_text_files_are_read_and_written_back_unchanged() {
        let text = "class Größe extends Actor;\r\n// 重力 😀\r\n";
        for (encoding, start) in [
            (TextEncoding::Utf16Le, [0xFF, 0xFE, b'c', 0]),
            (TextEncoding::Utf16Be, [0xFE, 0xFF, 0, b'c']),
        ] {
            let bytes = encoding.encode(text);
            assert_eq!(bytes[..4], start);
            assert_eq!(TextEncoding::of(&bytes), encoding);
            assert_eq!(encoding.decode(&bytes), text);
        }
        let path = std::env::temp_dir().join(format!("unrealizer-wide-{}.uc", std::process::id()));
        std::fs::write(&path, TextEncoding::Utf16Le.encode(text)).unwrap();
        let read = read_uc_file(&path, Dialect::Ue3);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(read.unwrap().text, text.replace("\r\n", "\n"));

        // Half a character, or half a pair, is not UTF-16.
        for broken in [&[0xFF, 0xFE, b'c'][..], &[0xFF, 0xFE, 0x00, 0xD8]] {
            assert_eq!(TextEncoding::of(broken), TextEncoding::Latin1);
            let text = TextEncoding::Latin1.decode(broken);
            assert_eq!(TextEncoding::Latin1.encode(&text), broken);
        }
        assert_eq!(TextEncoding::of(b"caf\xe9"), TextEncoding::Latin1);
        assert_eq!(TextEncoding::of("café".as_bytes()), TextEncoding::Utf8);
        assert_eq!(
            TextEncoding::Latin1.encode("重"),
            "重".as_bytes(),
            "a character Latin-1 has no byte for"
        );
    }

    #[test]
    fn non_ascii_bomless_utf16le_ini_keeps_encoding() {
        let text = format!(
            ";{}\r\n[Editor.EditorEngine]\r\nEditPackages=Hero\r\n",
            "\u{65e5}".repeat(80)
        );
        let le: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let encoding = TextEncoding::of(&le);
        assert_eq!(encoding, TextEncoding::Utf16LeNoBom);
        assert_eq!(encoding.decode(&le), text);
        assert_eq!(encoding.encode(&text), le);

        let be: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
        assert_eq!(TextEncoding::of(&be), TextEncoding::Utf16BeNoBom);

        // Plain UTF-8 CJK, Latin-1, and NUL-delimited ASCII must not look like UTF-16.
        assert_eq!(TextEncoding::of(text.as_bytes()), TextEncoding::Utf8);
        let latin1 = format!(";{}\r\n[Sec]\r\nK=caf\u{e9}\r\n", "a".repeat(20))
            .chars()
            .map(|c| c as u8)
            .collect::<Vec<_>>();
        assert_eq!(TextEncoding::of(&latin1), TextEncoding::Latin1);
        assert_eq!(TextEncoding::of(b"abcd\0efgh\0"), TextEncoding::Utf8);
        assert_eq!(TextEncoding::of(b"abc\0defg\0hi\0"), TextEncoding::Utf8);
    }
}
