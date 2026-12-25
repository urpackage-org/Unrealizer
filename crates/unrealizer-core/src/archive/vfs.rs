// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! One view over a cooked UE4/UE5 game's archives: every `.pak` and
//! `.utoc` under a `Content/Paks` folder (or the files given), mounted
//! together so assets can be found by path and loaded as packages.
//!
//! Later archives win when two contain the same path, which matches how
//! patch paks (`*_P.pak`) override the base game.

use super::aes_key::AesKey;
use super::iostore::{ChunkId, IoStore};
use super::pak::PakFile;
use crate::error::{ParseError, Result};
use crate::ir::IrTexture;
use crate::package::zen::{
    is_zen_package, parse_zen, parse_zen_with_resolver, ScriptObjects, ZenImportResolver,
};
use crate::package::{ExportEntry, Package};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

enum Archive {
    Pak(PakFile),
    Io(IoStore),
}

#[derive(Debug, Clone)]
pub struct VfsEntry {
    pub path: String,
    pub size: u64,
    archive: usize,
}

/// A package loaded from the archives, ready for the asset readers.
pub struct LoadedPackage {
    pub path: String,
    pub package: Package,
    /// Bytes the package's `serial_offset`s index into.
    pub data: Vec<u8>,
    /// `.ubulk` bytes when the package has a companion bulk file.
    pub bulk: Option<Vec<u8>>,
    /// `.uptnl` bytes: optional payloads, such as a texture's top mips.
    pub optional: Option<Vec<u8>>,
    /// Zen packages only: see [`crate::package::zen::ZenPackage`].
    pub legacy_offset_delta: i64,
    pub zen: bool,
    /// Per mesh slot, the material a level gives a mesh that names none of
    /// its own (see `ue45::material::level_slot_materials`).
    pub slot_materials: Vec<Option<(String, String)>>,
}

impl LoadedPackage {
    /// Loads a package from disk: `.uasset`/`.umap` (+ `.uexp`, `.ubulk`
    /// beside it), or a zen package extracted from an IoStore container
    /// (class names then need the game's `global.utoc`: use [`GameFiles`]).
    pub fn open(path: &Path) -> Result<Self> {
        let bulk = std::fs::read(path.with_extension("ubulk")).ok();
        let optional = std::fs::read(path.with_extension("uptnl")).ok();
        let head = std::fs::read(path)?;
        if is_zen_package(&head) {
            let z = parse_zen(&head, None)?;
            return Ok(Self {
                path: path.display().to_string(),
                package: z.package,
                data: head,
                bulk,
                optional,
                legacy_offset_delta: z.legacy_offset_delta,
                zen: true,
                slot_materials: Vec::new(),
            });
        }
        let (package, data) = Package::open(path)?;
        Ok(Self {
            path: path.display().to_string(),
            package,
            data,
            bulk,
            optional,
            legacy_offset_delta: 0,
            zen: false,
            slot_materials: Vec::new(),
        })
    }

    /// Reads a texture export with every payload file the package has.
    pub fn read_texture(&self, export: &ExportEntry) -> Result<IrTexture> {
        crate::assets::ue45::texture::read_texture_with_optional(
            &self.package,
            export,
            &self.data,
            self.bulk.as_deref(),
            self.optional.as_deref(),
        )
    }
}

pub struct GameFiles {
    archives: Vec<(PathBuf, Archive)>,
    /// Lower-cased path -> entry.
    entries: BTreeMap<String, VfsEntry>,
    pub script_objects: Option<ScriptObjects>,
    /// PackageId -> Unreal mount path (e.g. `/Game/Meshes/SM_Box`).
    package_paths_by_id: HashMap<u64, String>,
    /// PackageId -> imported PackageIds (from IoStore `CONTAINER_HEADER`).
    package_imports_by_id: HashMap<u64, Vec<u64>>,
    /// PackageId -> `(archive_idx, ChunkId)` for fast on-demand Zen header reads.
    io_chunks_by_pkg: HashMap<u64, (usize, ChunkId)>,
    /// Cached `PackageId -> (PublicExportHash -> ExportName)` table.
    zen_export_names_cache: Mutex<HashMap<u64, HashMap<u64, String>>>,
    /// Archives that could not be opened, with the reason.
    pub skipped: Vec<(PathBuf, String)>,
}

fn find_archives(dir: &Path, out: &mut Vec<PathBuf>, depth: usize) {
    if depth > 8 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut items: Vec<_> = rd.flatten().map(|e| e.path()).collect();
    items.sort();
    for p in items {
        if p.is_dir() {
            find_archives(&p, out, depth + 1);
        } else if is_archive(&p) {
            out.push(p);
        }
    }
}

pub fn is_archive(p: &Path) -> bool {
    matches!(
        p.extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("pak") | Some("utoc")
    )
}

impl GameFiles {
    /// Mounts every `.pak`/`.utoc` in `inputs` (files or folders, searched
    /// recursively). Archives that fail to open are listed in `skipped`.
    pub fn open(inputs: &[PathBuf], key: Option<AesKey>) -> Result<Self> {
        let mut files = Vec::new();
        for i in inputs {
            if i.is_dir() {
                find_archives(i, &mut files, 0);
            } else {
                files.push(i.clone());
            }
        }
        // Base archives first, patches (`_P`) last so they override, using
        // natural numeric ordering on patch indices (_1_P < _2_P < _10_P).
        files.sort_by_key(|p| archive_sort_key(p));
        let mut vfs = Self {
            archives: Vec::new(),
            entries: BTreeMap::new(),
            script_objects: None,
            package_paths_by_id: HashMap::new(),
            package_imports_by_id: HashMap::new(),
            io_chunks_by_pkg: HashMap::new(),
            zen_export_names_cache: Mutex::new(HashMap::new()),
            skipped: Vec::new(),
        };
        for f in files {
            let is_utoc = f
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("utoc"));
            let opened = if is_utoc {
                IoStore::open(&f, key.clone()).map(Archive::Io)
            } else {
                PakFile::open(&f, key.clone()).map(Archive::Pak)
            };
            match opened {
                Ok(a) => vfs.mount(f, a),
                Err(e) => vfs.skipped.push((f, e.to_string())),
            }
        }
        if vfs.archives.is_empty() {
            let why = vfs
                .skipped
                .first()
                .map(|(p, e)| format!(" ({}: {e})", p.display()))
                .unwrap_or_default();
            return Err(ParseError::Unsupported(format!(
                "no readable .pak or .utoc archives found{why}"
            )));
        }
        Ok(vfs)
    }

    fn mount(&mut self, path: PathBuf, a: Archive) {
        let idx = self.archives.len();
        if let Archive::Pak(pak) = &a {
            for path in &pak.deleted {
                self.entries.remove(&path.to_ascii_lowercase());
            }
        }
        let mut add = |p: &str, size: u64| {
            self.entries.insert(
                p.to_ascii_lowercase(),
                VfsEntry {
                    path: p.to_string(),
                    size,
                    archive: idx,
                },
            );
        };
        match &a {
            Archive::Pak(p) => p.entries.iter().for_each(|e| add(&e.name, e.size)),
            Archive::Io(s) => {
                for e in &s.entries {
                    add(&e.name, e.size);
                    if e.chunk.kind == ChunkId::EXPORT_BUNDLE_DATA {
                        let mount_pkg = vfs_path_to_game_package(&e.name);
                        self.package_paths_by_id.insert(e.chunk.id, mount_pkg);
                        self.io_chunks_by_pkg.insert(e.chunk.id, (idx, e.chunk));
                    }
                }
                if let Some(hdr) = s.container_header() {
                    for (pid, deps) in hdr.imported_packages {
                        if !deps.is_empty() {
                            self.package_imports_by_id.insert(pid, deps);
                        } else {
                            self.package_imports_by_id.entry(pid).or_default();
                        }
                    }
                }
                let global = ChunkId {
                    id: 0,
                    index: 0,
                    kind: ChunkId::SCRIPT_OBJECTS,
                };
                if self.script_objects.is_none() && s.has_chunk(&global) {
                    if let Ok(so) = s.read_chunk(&global).and_then(|c| ScriptObjects::parse(&c)) {
                        self.script_objects = Some(so);
                    }
                }
            }
        }
        self.archives.push((path, a));
    }

    pub fn archive_count(&self) -> usize {
        self.archives.len()
    }

    pub fn archive_paths(&self) -> impl Iterator<Item = &Path> {
        self.archives.iter().map(|(p, _)| p.as_path())
    }

    pub fn entries(&self) -> impl Iterator<Item = &VfsEntry> {
        self.entries.values()
    }

    /// Finds a file by exact path, case-insensitively, or by `/Game/...`,
    /// `/Engine/...`, or plugin mount paths, or by unique path suffix.
    pub fn find(&self, path: &str) -> Option<&VfsEntry> {
        self.lookup(path).ok().flatten()
    }

    fn lookup(&self, path: &str) -> Result<Option<&VfsEntry>> {
        let p = path
            .replace('\\', "/")
            .trim_start_matches('/')
            .to_ascii_lowercase();
        if p.is_empty() {
            return Ok(None);
        }
        if let Some(e) = self.entries.get(&p) {
            return Ok(Some(e));
        }
        let is_game = p.starts_with("game/");
        let candidates = virtual_mount_candidates(&p);
        for cand in &candidates {
            if let Some(e) = self.entries.get(cand) {
                return Ok(Some(e));
            }
        }
        // A `/Game/...` path as typed only fits archives that keep a `Game/Content` folder.
        let as_typed = (!is_game || p.starts_with("game/content/")).then_some(&p);
        for cand in candidates.iter().chain(as_typed) {
            let tail = format!("/{cand}");
            let mut matches = self.entries.iter().filter(|(key, _)| {
                key.strip_suffix(&tail)
                    .is_some_and(|root| !is_game || project_root(root))
            });
            if let Some((_, entry)) = matches.next() {
                if matches.next().is_some() {
                    return Err(ParseError::Unsupported(format!(
                        "ambiguous archive path {path}, give the full path"
                    )));
                }
                return Ok(Some(entry));
            }
        }
        Ok(None)
    }

    /// True if the mounted archives appear to be Unreal Tournament 4 (`UnrealTournament/Content/...`).
    pub fn detect_ut4(&self) -> bool {
        self.entries
            .keys()
            .any(|k| k.starts_with("unrealtournament/content/"))
    }

    pub fn read(&self, path: &str) -> Result<Vec<u8>> {
        let e = self
            .lookup(path)?
            .ok_or_else(|| ParseError::Unsupported(format!("no file {path} in the archives")))?;
        match &self.archives[e.archive].1 {
            Archive::Pak(p) => p.read(&e.path),
            Archive::Io(s) => s.read(&e.path),
        }
    }

    /// Every `.uasset` / `.umap` path, in sorted order.
    pub fn packages(&self) -> Vec<&str> {
        self.entries
            .values()
            .filter(|e| {
                let l = e.path.to_ascii_lowercase();
                l.ends_with(".uasset") || l.ends_with(".umap")
            })
            .map(|e| e.path.as_str())
            .collect()
    }

    /// Resolve the package or folder requested by an archive batch.
    pub fn select_packages(&self, selection: &str) -> Result<Vec<&str>> {
        let normalized = selection.replace('\\', "/").to_ascii_lowercase();
        let path = normalized.trim_matches('/');
        if path.is_empty() || path == "." {
            return Ok(self.packages());
        }
        if path.ends_with(".uasset") || path.ends_with(".umap") {
            if let Some(e) = self.lookup(path)? {
                return Ok(vec![&e.path]);
            }
        } else {
            for ext in ["uasset", "umap"] {
                if let Some(e) = self.lookup(&format!("{path}.{ext}"))? {
                    return Ok(vec![&e.path]);
                }
            }
            let prefix = format!("{path}/");
            let mount = prefix
                .strip_prefix("content/")
                .map_or_else(|| prefix.clone(), |rest| format!("game/{rest}"));
            let virtual_game = normalized.starts_with("/game/") || normalized == "/game";
            let packages: Vec<_> = self
                .packages()
                .into_iter()
                .filter(|p| {
                    (!virtual_game && p.to_ascii_lowercase().starts_with(&prefix))
                        || vfs_path_to_game_package(p)
                            .trim_start_matches('/')
                            .to_ascii_lowercase()
                            .starts_with(&mount)
                })
                .collect();
            if !packages.is_empty() {
                return Ok(packages);
            }
        }
        Err(ParseError::Unsupported(format!(
            "no package or folder {selection} in the archives"
        )))
    }

    /// A package whose file was renamed with a suffix after it was saved
    /// (`T_Head_D_2.uasset` still holding the object `T_Head_D` that other
    /// packages import as `.../T_Head_D`): the file beside the missing path
    /// that starts with its name and holds an export of that name.
    fn load_renamed_package(&self, missing: &str) -> Option<LoadedPackage> {
        let lower = missing.replace('\\', "/").to_ascii_lowercase();
        let lower = lower.trim_start_matches('/');
        let (stem, _) = lower.rsplit_once('.')?;
        let (dir, name) = stem.rsplit_once('/')?;
        let game = lower.starts_with("game/");
        let dir = match dir.split_once('/') {
            Some((_, rest)) if game => format!("content/{rest}"),
            Some((_, rest)) => rest.to_owned(),
            None if game => "content".to_owned(),
            None => dir.to_owned(),
        };
        let tail = format!("/{dir}");
        let prefix = format!("{name}_");
        let candidates: Vec<String> = self
            .entries
            .iter()
            .filter(|(k, _)| {
                k.rsplit_once('/').is_some_and(|(d, file)| {
                    let same_dir = d == dir
                        || d.strip_suffix(&tail)
                            .is_some_and(|root| !game || project_root(root));
                    same_dir && file.starts_with(&prefix) && file.ends_with(".uasset")
                })
            })
            .map(|(_, e)| e.path.clone())
            .take(8)
            .collect();
        candidates.iter().find_map(|path| {
            let lp = self.load_package(path).ok()?;
            lp.package
                .exports
                .iter()
                .any(|e| e.object_name.eq_ignore_ascii_case(name))
                .then_some(lp)
        })
    }

    /// Loads `.uasset`/`.umap` (+ `.uexp`, `.ubulk`) or a zen package.
    pub fn load_package(&self, path: &str) -> Result<LoadedPackage> {
        let mut p = path.to_string();
        if !p.to_ascii_lowercase().ends_with(".uasset")
            && !p.to_ascii_lowercase().ends_with(".umap")
        {
            if self.lookup(&format!("{p}.uasset"))?.is_some() {
                p.push_str(".uasset");
            } else {
                p.push_str(".umap");
            }
        }
        let Some(entry) = self.lookup(&p)?.cloned() else {
            return self.load_renamed_package(&p).ok_or_else(|| {
                ParseError::Unsupported(format!("no package {path} in the archives"))
            });
        };
        let stem = &entry.path[..entry.path.rfind('.').unwrap_or(entry.path.len())];
        // A broken .ubulk is not fatal: smaller mips may sit in the package itself.
        let companion = |ext: &str| {
            let path = format!("{stem}.{ext}");
            self.entries.get(&path.to_ascii_lowercase()).map(|e| {
                self.read(&e.path).map_err(|err| ParseError::InvalidData {
                    offset: 0,
                    message: format!("could not read {}: {err}", e.path),
                })
            })
        };
        let bulk = companion("ubulk").and_then(Result::ok);
        let optional = companion("uptnl").and_then(Result::ok);
        let mut data = self.read(&entry.path)?;
        if is_zen_package(&data) {
            let pkg_id = match &self.archives[entry.archive].1 {
                Archive::Io(s) => s.find(&entry.path).map(|e| e.chunk.id),
                _ => None,
            };
            let imported_ids = pkg_id
                .and_then(|id| self.package_imports_by_id.get(&id))
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let resolve_export =
                |target_pid: u64, pub_hash: u64| self.resolve_zen_export_name(target_pid, pub_hash);
            let resolver = ZenImportResolver {
                imported_package_ids: imported_ids,
                package_paths: &self.package_paths_by_id,
                resolve_export: &resolve_export,
            };
            let z = parse_zen_with_resolver(&data, self.script_objects.as_ref(), Some(&resolver))?;
            return Ok(LoadedPackage {
                path: entry.path,
                package: z.package,
                data,
                bulk,
                optional,
                legacy_offset_delta: z.legacy_offset_delta,
                zen: true,
                slot_materials: Vec::new(),
            });
        }
        if let Some(uexp) = companion("uexp").transpose()? {
            data.extend_from_slice(&uexp);
        }
        let package = Package::parse(&data)?;
        Ok(LoadedPackage {
            path: entry.path,
            package,
            data,
            bulk,
            optional,
            legacy_offset_delta: 0,
            zen: false,
            slot_materials: Vec::new(),
        })
    }

    fn resolve_zen_export_name(&self, pkg_id: u64, pub_hash: u64) -> Option<String> {
        {
            let cache = self
                .zen_export_names_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(map) = cache.get(&pkg_id) {
                return map.get(&pub_hash).cloned();
            }
        }
        let mut map = HashMap::new();
        if let Some(&(arch_idx, chunk)) = self.io_chunks_by_pkg.get(&pkg_id) {
            if let Some((_, Archive::Io(store))) = self.archives.get(arch_idx) {
                if let Ok(bytes) = store.read_chunk(&chunk) {
                    if let Ok(z) = parse_zen(&bytes, self.script_objects.as_ref()) {
                        for (hash, export) in
                            z.public_export_hashes.into_iter().zip(&z.package.exports)
                        {
                            if hash != 0 {
                                map.insert(hash, export.object_name.clone());
                            }
                        }
                    }
                }
            }
        }
        let found = map.get(&pub_hash).cloned();
        let mut cache = self
            .zen_export_names_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        cache.insert(pkg_id, map);
        found
    }

    /// World Partition `__ExternalActors__` / `_Generated_` `.uasset` cell
    /// paths for `map_path` (capped at 4096 files).
    pub fn external_actor_packages(&self, map_path: &str) -> Vec<&str> {
        const MAX_WP_PACKAGES: usize = 4096;
        let Some(prefix) = crate::assets::ue45::level::external_actor_prefix_for_map(map_path)
        else {
            return Vec::new();
        };
        let norm = prefix.trim_start_matches('/').to_ascii_lowercase();
        let mut prefixes = vec![norm.clone()];
        let gen_prefix = map_path
            .replace('\\', "/")
            .trim_start_matches('/')
            .to_ascii_lowercase();
        if let Some(stem) = gen_prefix.strip_suffix(".umap") {
            prefixes.push(format!("{stem}/_generated_/"));
        }
        let mut candidates = prefixes.clone();
        for p in &prefixes {
            candidates.extend(virtual_mount_candidates(p));
        }
        self.entries
            .values()
            .filter(|e| {
                let low = e.path.to_ascii_lowercase();
                low.ends_with(".uasset")
                    && candidates
                        .iter()
                        .any(|c| low.starts_with(c.as_str()) || low.contains(&format!("/{c}")))
            })
            .take(MAX_WP_PACKAGES)
            .map(|e| e.path.as_str())
            .collect()
    }
}

fn project_root(root: &str) -> bool {
    !root
        .split('/')
        .any(|part| matches!(part, "plugins" | "content" | "engine"))
}

fn vfs_path_to_game_package(path: &str) -> String {
    let clean = path.replace('\\', "/");
    let stem = clean.rsplit_once('.').map_or(clean.as_str(), |(s, _)| s);
    let low = stem.to_ascii_lowercase();
    if low.starts_with("content/") {
        return format!("/Game/{}", &stem[8..]);
    }
    if let Some(pos) = low.find("/content/") {
        let prefix = &low[..pos];
        let rel = &stem[pos + 9..];
        if prefix.starts_with("plugins/") || prefix.contains("/plugins/") {
            if let Some((_, plugin)) = stem[..pos].rsplit_once('/') {
                if !plugin.is_empty() {
                    return format!("/{plugin}/{rel}");
                }
            }
        }
        if prefix == "engine" || prefix.ends_with("/engine") {
            return format!("/Engine/{rel}");
        }
        return format!("/Game/{rel}");
    }
    if stem.starts_with('/') {
        stem.to_string()
    } else {
        format!("/{stem}")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum NatSeg {
    Text(String),
    Num(u64),
}

fn natural_key(s: &str) -> Vec<NatSeg> {
    let mut out = Vec::new();
    let mut buf = String::new();
    let mut digits = false;
    for c in s.chars() {
        let is_d = c.is_ascii_digit();
        if !buf.is_empty() && is_d != digits {
            if digits {
                out.push(NatSeg::Num(buf.parse().unwrap_or(u64::MAX)));
            } else {
                out.push(NatSeg::Text(std::mem::take(&mut buf)));
            }
            buf.clear();
        }
        digits = is_d;
        buf.push(c);
    }
    if !buf.is_empty() {
        if digits {
            out.push(NatSeg::Num(buf.parse().unwrap_or(u64::MAX)));
        } else {
            out.push(NatSeg::Text(buf));
        }
    }
    out
}

fn archive_sort_key(p: &Path) -> (bool, bool, Vec<NatSeg>, PathBuf) {
    let stem = p
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    // Dedicated server packages can contain stripped versions of client assets.
    let server = stem
        .split(['-', '_'])
        .any(|s| matches!(s, "windowsserver" | "linuxserver"));
    (
        !server,
        stem.ends_with("_p"),
        natural_key(&stem),
        p.to_path_buf(),
    )
}

fn virtual_mount_candidates(p: &str) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(rest) = p.strip_prefix("game/") {
        out.push(format!("content/{rest}"));
    } else if let Some(rest) = p.strip_prefix("engine/") {
        out.push(format!("engine/content/{rest}"));
        out.push(format!("engine/{rest}"));
    } else if let Some((mount, rest)) = p.split_once('/') {
        if !matches!(mount, "content" | "plugins") {
            out.push(format!("{mount}/content/{rest}"));
            out.push(format!("plugins/{mount}/content/{rest}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_vfs(paths: &[&str]) -> GameFiles {
        let mut entries = BTreeMap::new();
        for &p in paths {
            entries.insert(
                p.to_ascii_lowercase(),
                VfsEntry {
                    path: p.to_string(),
                    size: 16,
                    archive: 0,
                },
            );
        }
        GameFiles {
            archives: Vec::new(),
            entries,
            script_objects: None,
            package_paths_by_id: HashMap::new(),
            package_imports_by_id: HashMap::new(),
            io_chunks_by_pkg: HashMap::new(),
            zen_export_names_cache: Mutex::new(HashMap::new()),
            skipped: Vec::new(),
        }
    }

    // A v6 pak with uncompressed entries. None is a patch deletion.
    fn test_pak(files: &[(&str, Option<&[u8]>)]) -> PakFile {
        let mut bytes = Vec::new();
        let mut index = vec![0; 4]; // empty mount
        index.extend((files.len() as u32).to_le_bytes());
        for &(name, data) in files {
            let payload = data.unwrap_or_default();
            let mut header = (bytes.len() as u64).to_le_bytes().to_vec();
            header.extend((payload.len() as u64).to_le_bytes().repeat(2));
            header.extend([0; 24]); // method and hash
            header.push(if data.is_none() { 2 } else { 0 });
            header.extend([0; 4]);
            index.extend((name.len() as u32 + 1).to_le_bytes());
            index.extend(name.as_bytes());
            index.push(0);
            index.extend(&header);
            bytes.extend(header);
            bytes.extend(payload);
        }
        let offset = bytes.len() as u64;
        bytes.extend(&index);
        bytes.push(0);
        bytes.extend(super::super::pak::PAK_MAGIC.to_le_bytes());
        bytes.extend(6u32.to_le_bytes());
        bytes.extend(offset.to_le_bytes());
        bytes.extend((index.len() as u64).to_le_bytes());
        bytes.extend([0; 20]);
        PakFile::from_bytes(bytes, None).unwrap()
    }

    #[test]
    fn patch_deletions_remove_base_entries() {
        let mut vfs = test_vfs(&["Project/Content/Old.uasset", "Other.uasset"]);
        let patch = test_pak(&[("project/content/OLD.uasset", None)]);
        vfs.mount("Update_P.pak".into(), Archive::Pak(patch));
        assert!(vfs.find("Old.uasset").is_none());
        assert!(vfs.find("Other.uasset").is_some());
    }

    #[test]
    fn directory_index_deletions_remove_base_entries() {
        let mut data = Vec::new();
        data.extend(1u32.to_le_bytes()); // one directory
        data.extend(0u32.to_le_bytes()); // root
        data.extend(1u32.to_le_bytes()); // one file
        data.extend(11u32.to_le_bytes());
        data.extend(b"Old.uasset\0");
        data.extend(i32::MIN.to_le_bytes());

        let offset = data.len() as u64;
        data.extend(0u32.to_le_bytes()); // empty mount
        data.extend(1u32.to_le_bytes());
        data.extend([0; 12]); // seed, no path hash index
        data.extend(1u32.to_le_bytes()); // full directory index
        data.extend(0u64.to_le_bytes());
        data.extend(offset.to_le_bytes());
        data.extend([0; 28]); // hash, no encoded or plain entries
        let size = data.len() as u64 - offset;
        data.extend([0; 17]); // guid and encryption flag
        data.extend(super::super::pak::PAK_MAGIC.to_le_bytes());
        data.extend(10u32.to_le_bytes());
        data.extend(offset.to_le_bytes());
        data.extend(size.to_le_bytes());
        data.extend([0; 180]); // hash and compression methods
        let patch = PakFile::from_bytes(data, None).unwrap();
        let mut vfs = test_vfs(&["Old.uasset"]);
        vfs.mount("Update_P.pak".into(), Archive::Pak(patch));
        assert!(vfs.find("Old.uasset").is_none());
    }

    #[test]
    fn client_archives_override_server_copies() {
        let mut files = [
            "Game-WindowsNoEditor.pak",
            "Game-WindowsServer.pak",
            "Game-WindowsServer_1_P.pak",
        ];
        files.sort_by_key(|p| archive_sort_key(Path::new(p)));
        assert_eq!(files.last(), Some(&"Game-WindowsNoEditor.pak"));
    }

    #[test]
    fn plugin_markers_inside_content_are_folders() {
        assert_eq!(
            vfs_path_to_game_package("Project/Content/Plugins/Content/T.uasset"),
            "/Game/Plugins/Content/T"
        );
        assert_eq!(
            vfs_path_to_game_package("Project/Plugins/Tools/Foo/Content/T.uasset"),
            "/Foo/T"
        );
    }

    #[test]
    fn game_does_not_fall_back_to_plugins() {
        let vfs = test_vfs(&[
            "Project/Plugins/Furniture/Content/Props/Chair.uasset",
            "Root/Engine/Content/Props/Table.uasset",
        ]);
        assert!(vfs.find("/Game/Props/Chair.uasset").is_none());
        assert!(vfs.find("/Game/Props/Table.uasset").is_none());
        assert!(vfs.find("/Furniture/Props/Chair.uasset").is_some());
        let typed = test_vfs(&["Root/Game/Content/A.uasset"]);
        assert!(typed.find("Game/Content/A.uasset").is_some());

        let pkg = crate::convert::write::ue45::write_texture(
            "src.utx",
            &crate::ir::IrTexture::new("Chair"),
        )
        .unwrap();
        let patch = test_pak(&[(
            "Project/Plugins/Furniture/Content/Props/Chair_1.uasset",
            Some(&pkg.body_bytes),
        )]);
        let mut renamed = test_vfs(&[]);
        renamed.mount("renamed.pak".into(), Archive::Pak(patch));
        assert!(renamed.load_package("/Game/Props/Chair.uasset").is_err());
    }

    #[test]
    fn selects_archive_package_or_folder() {
        let a = "Project/Content/Props/Chair.uasset";
        let b = "Project/Content/Props/Table.uasset";
        let vfs = test_vfs(&[a, b, "Project/Content/Props2/Other.uasset"]);
        assert_eq!(
            vfs.select_packages("/Game/Props/Chair.uasset").unwrap(),
            [a]
        );
        assert_eq!(vfs.select_packages("/game/props/").unwrap(), [a, b]);
        assert_eq!(vfs.select_packages(".").unwrap().len(), 3);
        assert!(vfs.select_packages("missing").is_err());
        let game = test_vfs(&[
            "Game/Content/Props/A.uasset",
            "Game/Plugins/Tools/Content/Props/B.uasset",
        ]);
        for folder in ["/Game/", "Content/Props"] {
            assert_eq!(
                game.select_packages(folder).unwrap(),
                ["Game/Content/Props/A.uasset"]
            );
        }
    }

    #[test]
    fn ambiguous_suffix_requires_a_longer_path() {
        let pak = test_pak(&[
            ("Game/Content/A/Chair.uasset", Some(b"a")),
            ("Game/Content/B/Chair.uasset", Some(b"b")),
        ]);
        assert!(pak.find("Chair.uasset").is_none());
        let mut vfs = test_vfs(&[]);
        vfs.mount("base.pak".into(), Archive::Pak(pak));
        assert!(vfs.find("Chair.uasset").is_none());
        assert!(vfs
            .load_package("Chair")
            .err()
            .unwrap()
            .to_string()
            .contains("ambiguous"));
        assert_eq!(vfs.read("A/Chair.uasset").unwrap(), b"a");
        assert_eq!(vfs.read("B/Chair.uasset").unwrap(), b"b");
    }

    #[test]
    fn package_ignores_nested_sidecars() {
        let head = crate::package::build_minimal_ue1_package();
        let pak = test_pak(&[
            ("Foo.uasset", Some(&head)),
            ("Nested/Foo.uexp", Some(b"wrong")),
            ("Nested/Foo.ubulk", Some(b"wrong")),
        ]);
        let mut vfs = test_vfs(&[]);
        vfs.mount("base.pak".into(), Archive::Pak(pak));
        let loaded = vfs.load_package("Foo").unwrap();
        assert_eq!(loaded.data, head);
        assert!(loaded.bulk.is_none());
    }

    #[test]
    fn unreadable_export_companion_is_an_error() {
        let head = crate::package::build_minimal_ue1_package();
        let mut pak = test_pak(&[("Foo.uasset", Some(&head)), ("foo.UEXP", Some(b"data"))]);
        pak.entries
            .iter_mut()
            .find(|e| e.name == "foo.UEXP")
            .unwrap()
            .offset = 99999;
        let mut vfs = test_vfs(&[]);
        vfs.mount("base.pak".into(), Archive::Pak(pak));
        let err = vfs.load_package("Foo").err().unwrap();
        assert!(err.to_string().contains("foo.UEXP"));
    }

    #[test]
    fn stored_size_must_match_logical_size() {
        let mut pak = test_pak(&[("File", Some(b"ab"))]);
        pak.entries[0].size = 4;
        assert!(matches!(
            pak.read("File"),
            Err(ParseError::InvalidData { .. })
        ));
    }

    #[test]
    fn finds_world_partition_external_actors() {
        let vfs = test_vfs(&[
            "MyGame/Content/Maps/OpenWorld.umap",
            "MyGame/Content/__ExternalActors__/Maps/OpenWorld/0/AB/12345.uasset",
            "MyGame/Content/__ExternalActors__/Maps/OtherMap/0/00/99999.uasset",
            "MyGame/Content/__ExternalActors__/Maps/OpenWorld/0/AB/12345.uexp",
        ]);
        let found = vfs.external_actor_packages("/Game/Maps/OpenWorld.umap");
        assert_eq!(
            found,
            vec!["MyGame/Content/__ExternalActors__/Maps/OpenWorld/0/AB/12345.uasset"]
        );
    }

    #[test]
    fn resolves_game_engine_and_plugin_mount_paths() {
        let vfs = test_vfs(&[
            "UnrealTournament/Content/RestrictedAssets/Crate.uasset",
            "Engine/Content/EngineMaterials/DefaultMaterial.uasset",
            "UnrealTournament/Plugins/SamplePlugin/Content/Props/Chair.uasset",
        ]);
        assert_eq!(
            vfs.find("/Game/RestrictedAssets/Crate.uasset")
                .map(|e| e.path.as_str()),
            Some("UnrealTournament/Content/RestrictedAssets/Crate.uasset")
        );
        assert_eq!(
            vfs.find("/Engine/EngineMaterials/DefaultMaterial.uasset")
                .map(|e| e.path.as_str()),
            Some("Engine/Content/EngineMaterials/DefaultMaterial.uasset")
        );
        assert_eq!(
            vfs.find("/SamplePlugin/Props/Chair.uasset")
                .map(|e| e.path.as_str()),
            Some("UnrealTournament/Plugins/SamplePlugin/Content/Props/Chair.uasset")
        );
        assert!(vfs.detect_ut4());
    }

    #[test]
    fn natural_patch_sort_orders_numeric_patches_after_base() {
        let mut paks = [
            PathBuf::from("pakchunk0_10_P.pak"),
            PathBuf::from("pakchunk0_2_P.pak"),
            PathBuf::from("pakchunk0_1_P.pak"),
            PathBuf::from("pakchunk0.pak"),
        ];
        paks.sort_by_key(|p| archive_sort_key(p));
        let names: Vec<_> = paks
            .iter()
            .map(|p| p.file_name().unwrap().to_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "pakchunk0.pak",
                "pakchunk0_1_P.pak",
                "pakchunk0_2_P.pak",
                "pakchunk0_10_P.pak",
            ]
        );
    }

    #[test]
    fn mounts_a_folder_of_paks_and_reads_by_suffix() {
        let Some(dir) =
            crate::test_support::test_asset(env!("CARGO_MANIFEST_DIR"), "ue4/pak/packs")
        else {
            eprintln!("skipping: test-assets/ue4/pak/packs not present");
            return;
        };
        let key = AesKey::parse("lNJbw660IOC+kU7cnVQ1oeqrXyhk4J6UAZrCBbcnp94=").unwrap();
        let vfs = GameFiles::open(&[dir], Some(key)).unwrap();
        assert!(vfs.archive_count() >= 40);
        assert!(vfs.skipped.is_empty(), "{:?}", vfs.skipped);
        assert!(!vfs.read("directory/nested.txt").unwrap().is_empty());
    }
}
