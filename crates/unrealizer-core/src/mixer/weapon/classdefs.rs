// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Script class defaults (`defaultproperties`) of weapon and projectile
//! classes, merged down the class hierarchy.
//!
//! UE1/UE2 keep a class's defaults at the end of its `UClass` export
//! ([`crate::assets::level::read_class_defaults`]); UE3 keeps them in a
//! `Default__<Class>` object whose archetype is the parent's default object.
//! Either way a class only stores what differs from its parent, so the
//! parents are read first (from the same package, else from a package of
//! that name found next to it) and the child's values win.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::assets::common::{export_reader, object_name, Ue12Property};
use crate::assets::ue3::props;
use crate::convert::map::{default_search_dirs, find_package_file, PackageSearch};
use crate::error::{ParseError, Result};
use crate::package::ObjectRef;
use crate::package::{EngineGeneration, Package};

/// An object a default points at: `package` is the outermost package of an
/// import (`None` = the package the class lives in).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ObjectPath {
    pub package: Option<String>,
    pub name: String,
}

impl std::fmt::Display for ObjectPath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.package {
            Some(p) => write!(f, "{p}.{}", self.name),
            None => f.write_str(&self.name),
        }
    }
}

/// A class's merged defaults. Keys are property names; static-array
/// elements past the first are `Name[i]`.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ClassDefaults {
    pub class: String,
    /// Package file stem the class was found in.
    pub package: String,
    /// Classes read, child first (`Projectile` parents outside the search
    /// path are simply missing).
    pub chain: Vec<String>,
    pub numbers: BTreeMap<String, f32>,
    pub bools: BTreeMap<String, bool>,
    pub objects: BTreeMap<String, ObjectPath>,
}

// An explicit null in a child clears the inherited object.
#[derive(Default)]
struct Layer {
    class: String,
    numbers: BTreeMap<String, f32>,
    bools: BTreeMap<String, bool>,
    objects: BTreeMap<String, Option<ObjectPath>>,
}

impl Layer {
    fn qualify(&mut self, package: &str) {
        for object in self.objects.values_mut().flatten() {
            object.package.get_or_insert_with(|| package.to_string());
        }
    }
}

impl ClassDefaults {
    /// A number by property name, any letter case (`Speed` vs `speed`).
    pub fn number(&self, name: &str) -> Option<f32> {
        self.numbers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| *v)
    }

    pub fn object(&self, name: &str) -> Option<&ObjectPath> {
        self.objects
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v)
    }

    pub fn flag(&self, name: &str) -> Option<bool> {
        self.bools
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| *v)
    }

    fn absorb(&mut self, other: Layer) {
        fn clear_overrides<T, U>(parent: &mut BTreeMap<String, T>, child: &BTreeMap<String, U>) {
            let keys: std::collections::HashSet<_> =
                child.keys().map(|k| k.to_ascii_lowercase()).collect();
            parent.retain(|k, _| !keys.contains(&k.to_ascii_lowercase()));
        }

        clear_overrides(&mut self.numbers, &other.numbers);
        clear_overrides(&mut self.bools, &other.bools);
        clear_overrides(&mut self.objects, &other.objects);
        self.numbers.extend(other.numbers);
        self.bools.extend(other.bools);
        self.objects
            .extend(other.objects.into_iter().filter_map(|(k, v)| Some((k, v?))));
    }
}

/// Where to look for a class: the package it is in plus the folders the
/// game searches (`System`, `Textures`, ... next to it).
pub struct ClassSearch {
    dirs: Vec<PathBuf>,
    search: PackageSearch,
}

impl ClassSearch {
    pub fn new(package: &Path) -> ClassSearch {
        let mut dirs = default_search_dirs(package, &[]);
        // A `.u` lives in `System/`; `default_search_dirs` expects a map
        // path, so also add the package's own folder and its siblings.
        if let Some(dir) = package.parent() {
            dirs.insert(0, dir.to_path_buf());
            dirs.extend(default_search_dirs(&dir.join("x"), &[]));
        }
        dirs.dedup();
        ClassSearch {
            search: PackageSearch::new(dirs.clone()),
            dirs,
        }
    }

    /// The file of the package called `name`.
    pub fn path_of(&self, name: &str) -> Option<PathBuf> {
        find_package_file(&self.dirs, name)
    }

    pub fn package(&mut self, name: &str) -> Option<&(Package, Vec<u8>)> {
        self.search.get(name)
    }
}

/// The outermost package of an import (`None` for exports and null).
pub fn import_package(pkg: &Package, r: ObjectRef) -> Option<String> {
    let ObjectRef::Import(i) = r else { return None };
    let mut outer = pkg.imports.get(i as usize)?.outer;
    let mut top = None;
    for _ in 0..64 {
        let ObjectRef::Import(j) = outer else { break };
        let parent = pkg.imports.get(j as usize)?;
        top = Some(parent.object_name.clone());
        outer = parent.outer;
    }
    top
}

fn object_path(pkg: &Package, r: ObjectRef) -> Option<ObjectPath> {
    (!r.is_null()).then(|| ObjectPath {
        package: import_package(pkg, r),
        name: object_name(pkg, r),
    })
}

/// Read `class` from `pkg` (and its parents through `search`).
pub fn class_defaults(
    pkg: &Package,
    data: &[u8],
    package_name: &str,
    class: &str,
    search: &mut ClassSearch,
) -> Result<ClassDefaults> {
    let mut out = ClassDefaults {
        class: class.to_string(),
        package: package_name.to_string(),
        ..Default::default()
    };
    // Child first, then each parent; merge from the root down.
    let mut layers = Vec::new();
    let first = read_layer(pkg, data, class)?;
    let mut next = first.1.clone();
    layers.push(first.0);
    for _ in 0..16 {
        let Some(parent) = next.take() else { break };
        let layer = match &parent.package {
            None => read_layer(pkg, data, &parent.name).ok(),
            Some(p) => search
                .package(p)
                .and_then(|(pp, pd)| read_layer(pp, pd, &parent.name).ok()),
        };
        let Some((mut layer, up)) = layer else { break };
        if let Some(package) = &parent.package {
            layer.qualify(package);
        }
        // A parent's own parent import names its package relative to the
        // parent's package; keep resolving by package name.
        next = up.map(|mut u| {
            if u.package.is_none() {
                u.package = parent.package.clone();
            }
            u
        });
        layers.push(layer);
    }
    out.chain = layers.iter().map(|l| l.class.clone()).collect();
    for layer in layers.into_iter().rev() {
        out.absorb(layer);
    }
    Ok(out)
}

/// One class's own defaults and its parent.
fn read_layer(pkg: &Package, data: &[u8], class: &str) -> Result<(Layer, Option<ObjectPath>)> {
    match pkg.header.generation {
        EngineGeneration::Ue1 | EngineGeneration::Ue2 => read_layer_ue12(pkg, data, class),
        EngineGeneration::Ue3 => read_layer_ue3(pkg, data, class),
        other => Err(ParseError::Unsupported(format!(
            "reading {other} class defaults is not supported"
        ))),
    }
}

fn read_layer_ue12(pkg: &Package, data: &[u8], class: &str) -> Result<(Layer, Option<ObjectPath>)> {
    let export = pkg
        .exports
        .iter()
        .find(|e| e.class.is_null() && e.object_name.eq_ignore_ascii_case(class))
        .ok_or_else(|| ParseError::MissingExport { name: class.into() })?;
    let props = crate::assets::level::read_class_defaults(pkg, export, data).ok_or_else(|| {
        ParseError::Unsupported(format!("could not read the defaults of class {class}"))
    })?;
    let mut layer = Layer {
        class: export.object_name.clone(),
        ..Default::default()
    };
    for p in &props {
        add_ue12(&mut layer, pkg, p);
    }
    Ok((layer, object_path(pkg, export.super_field)))
}

fn key(name: &str, index: u32) -> String {
    if index == 0 {
        name.to_string()
    } else {
        format!("{name}[{index}]")
    }
}

fn add_ue12(layer: &mut Layer, pkg: &Package, p: &Ue12Property) {
    let k = key(&p.name, p.array_index);
    match p.type_id {
        1 if p.value.len() == 1 => {
            layer.numbers.insert(k, p.value[0] as f32);
        }
        2 => {
            if let Some(v) = p.as_i32() {
                layer.numbers.insert(k, v as f32);
            }
        }
        3 => {
            layer.bools.insert(k, p.bool_value);
        }
        4 => {
            if let Some(v) = p.as_f32() {
                layer.numbers.insert(k, v);
            }
        }
        // ObjectProperty, ClassProperty.
        5 | 8 => {
            if let Some(r) = p.as_object() {
                layer.objects.insert(k, object_path(pkg, r));
            }
        }
        _ => {}
    }
}

/// UE3 float arrays named like these hold numbers; other 4-byte arrays are
/// object lists (`WeaponProjectiles`).
const UE3_FLOAT_ARRAYS: [&str; 6] = ["Interval", "Spread", "Damage", "Momentum", "Rate", "Speed"];

fn read_layer_ue3(pkg: &Package, data: &[u8], class: &str) -> Result<(Layer, Option<ObjectPath>)> {
    let default_name = format!("Default__{class}");
    let export = pkg
        .exports
        .iter()
        .find(|e| e.object_name.eq_ignore_ascii_case(&default_name))
        .ok_or_else(|| ParseError::MissingExport {
            name: default_name.clone(),
        })?;
    let mut layer = Layer {
        class: class.to_string(),
        ..Default::default()
    };
    let mut r = export_reader(pkg, export, data)?;
    props::skip_net_index(&mut r)?;
    while let Some(tag) = props::read_tag(&mut r, pkg)? {
        let start = r.pos();
        let k = key(&tag.name, tag.array_index.max(0) as u32);
        if tag.is_type("FloatProperty") {
            layer
                .numbers
                .insert(k, props::read_f32_value(&mut r, &tag)?);
        } else if tag.is_type("IntProperty") {
            layer
                .numbers
                .insert(k, props::read_i32_value(&mut r, &tag)? as f32);
        } else if tag.is_type("BoolProperty") {
            layer.bools.insert(k, tag.bool_value);
        } else if tag.is_type("ByteProperty") && tag.size == 1 {
            layer.numbers.insert(k, r.read_u8()? as f32);
        } else if (tag.is_type("ObjectProperty") || tag.is_type("ClassProperty")) && tag.size == 4 {
            layer
                .objects
                .insert(k, object_path(pkg, ObjectRef::from_raw(r.read_i32()?)));
        } else if tag.is_type("ArrayProperty") && tag.size >= 4 {
            let count = r.read_i32()?;
            if count > 0 && (tag.size - 4) == count * 4 {
                let floats = UE3_FLOAT_ARRAYS.iter().any(|w| tag.name.contains(w));
                for i in 0..count as u32 {
                    let k = key(&tag.name, i);
                    if floats {
                        layer.numbers.insert(k, r.read_f32()?);
                    } else {
                        layer
                            .objects
                            .insert(k, object_path(pkg, ObjectRef::from_raw(r.read_i32()?)));
                    }
                }
            }
        }
        // Whatever was (or was not) read, continue after the payload.
        if !tag.is_type("BoolProperty") {
            r.seek(start + tag.size.max(0) as u64)?;
        }
    }
    let parent = match export.archetype {
        r if r.is_null() => None,
        r => {
            let name = object_name(pkg, r);
            name.strip_prefix("Default__").map(|n| ObjectPath {
                package: import_package(pkg, r),
                name: n.to_string(),
            })
        }
    };
    Ok((layer, parent))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local(name: &str) -> ObjectPath {
        ObjectPath {
            package: None,
            name: name.into(),
        }
    }

    #[test]
    fn external_parent_keeps_its_local_mesh_and_sound() {
        let mut parent = Layer::default();
        parent.objects.insert("Mesh".into(), Some(local("Gun")));
        parent.objects.insert("Sound".into(), Some(local("Shot")));
        parent.qualify("B");
        let mut child = ClassDefaults::default();
        child.absorb(parent);
        assert_eq!(child.object("Mesh").unwrap().to_string(), "B.Gun");
        assert_eq!(child.object("Sound").unwrap().to_string(), "B.Shot");
    }

    #[test]
    fn explicit_null_clears_inherited_projectile() {
        let pkg = Package::parse(&crate::package::build_minimal_ue1_package()).unwrap();
        let mut d = ClassDefaults::default();
        d.objects.insert("ProjectileClass".into(), local("Rocket"));
        let mut layer = Layer::default();
        add_ue12(
            &mut layer,
            &pkg,
            &Ue12Property {
                name: "ProjectileClass".into(),
                type_id: 5,
                struct_name: None,
                array_index: 0,
                value: vec![0],
                bool_value: false,
                int32_indices: false,
            },
        );
        d.absorb(layer);
        assert!(d.object("ProjectileClass").is_none());
    }

    #[test]
    fn child_overrides_ignore_property_case() {
        let mut d = ClassDefaults::default();
        d.numbers.insert("Damage".into(), 10.0);
        d.bools.insert("Instant".into(), false);
        d.objects.insert("Mesh".into(), local("Old"));
        let mut child = Layer::default();
        child.numbers.insert("damage".into(), 20.0);
        child.bools.insert("instant".into(), true);
        child.objects.insert("mesh".into(), Some(local("New")));
        d.absorb(child);
        assert_eq!(d.number("Damage"), Some(20.0));
        assert_eq!(d.flag("Instant"), Some(true));
        assert_eq!(d.object("Mesh"), Some(&local("New")));
        assert_eq!((d.numbers.len(), d.bools.len(), d.objects.len()), (1, 1, 1));
    }

    fn upak() -> Option<(Package, Vec<u8>, PathBuf)> {
        let path = crate::test_support::test_asset(env!("CARGO_MANIFEST_DIR"), "ue1/UPak.u")?;
        let data = std::fs::read(&path).ok()?;
        Some((Package::parse(&data).ok()?, data, path))
    }

    #[test]
    fn reads_projectile_defaults_through_the_parent_class() {
        let Some((pkg, data, path)) = upak() else {
            return;
        };
        let mut search = ClassSearch::new(&path);
        // TowRocket extends UPakRocket: speed and damage come from the parent,
        // MomentumTransfer is its own.
        let d = class_defaults(&pkg, &data, "UPak", "TowRocket", &mut search).unwrap();
        assert_eq!(
            d.chain[..2],
            ["TowRocket".to_string(), "UPakRocket".to_string()]
        );
        assert_eq!(d.number("Speed"), Some(850.0));
        assert_eq!(d.number("Damage"), Some(80.0));
        assert_eq!(d.number("MomentumTransfer"), Some(9500.0));
        assert_eq!(d.object("Mesh").unwrap().name, "rocketL");
        assert_eq!(d.object("AmbientSound").unwrap().name, "RocketLoop2");
    }

    #[test]
    fn reads_weapon_meshes_and_projectile_classes() {
        let Some((pkg, data, path)) = upak() else {
            return;
        };
        let mut search = ClassSearch::new(&path);
        let d = class_defaults(&pkg, &data, "UPak", "RocketLauncher", &mut search).unwrap();
        assert_eq!(d.object("PlayerViewMesh").unwrap().name, "RL1st");
        assert_eq!(d.object("ProjectileClass").unwrap().name, "UPakRocket");
        assert_eq!(d.object("AltProjectileClass").unwrap().name, "TowRocket");
    }
}
