// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors

//! List an Unreal II Golem file's blueprints and what each attaches where.
//! Usage: gem_blueprints <file.gem>...
use unrealizer_core::assets::golem::{GolemFile, GolemRef};

fn main() {
    for p in std::env::args().skip(1) {
        println!("== {p}");
        let Ok(b) = std::fs::read(&p) else { continue };
        let Ok(f) = GolemFile::parse(&b) else {
            println!("  (not a golem file)");
            continue;
        };
        for o in f.objects.iter().filter(|o| o.class_name == "GemBlueprint") {
            let node = f.prop_str(o, "AttachNode").unwrap_or_default();
            let bp = match f.prop_ref(o, "AttachBlueprint") {
                Some(GolemRef::Import(i)) => {
                    f.imports.get(i).map(|x| x.name.clone()).unwrap_or_default()
                }
                Some(GolemRef::Object(i)) => {
                    f.objects.get(i).map(|x| x.name.clone()).unwrap_or_default()
                }
                _ => String::new(),
            };
            println!("  {}  node={node}  attach={bp}", o.name);
            if std::env::var("ALL").is_ok() {
                for (k, pr) in f.obj_props(o) {
                    let v = match pr.val_type {
                        4 => match f.resolve_ref(pr.val_u32 as i32) {
                            GolemRef::Import(i) => format!("imp {}", f.imports[i].name),
                            GolemRef::Object(i) => format!("obj {}", f.objects[i].name),
                            GolemRef::Null => "null".into(),
                        },
                        3 => format!("\"{}\"", f.prop_strings(o, k).join("|")),
                        _ => format!("t{} {}", pr.val_type, pr.val_u32),
                    };
                    println!("      {k}[{}] = {v}", pr.array_index);
                }
            }
        }
    }
}
