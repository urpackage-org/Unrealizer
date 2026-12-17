// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
use std::path::PathBuf;

use unrealizer_core::assets::golem_agent::{
    gal_actions, read_gem_agent, read_gem_scripts, resolve_actions, GemValue,
};

fn put(raw: &mut [u8], pos: usize, word: u32) {
    raw[pos..pos + 4].copy_from_slice(&word.to_le_bytes());
}

const OBJECT: usize = 128;
const PROPS: usize = OBJECT + 2 * 64 + 16;
const SOURCE: usize = PROPS + 5 * 16;
const SCRIPT: usize = SOURCE + 8;
const ITEM: usize = SCRIPT + 48;
const PARAM: usize = ITEM + 32;
const VALUE: usize = PARAM + 5 * 16;
const STRINGS: usize = VALUE + 8 * 4;

// A padded GemAgent alongside one script with indexed metadata and a disabled
// ability. Its object references cover a local object, an import, and null.
fn fixture() -> Vec<u8> {
    let names = [
        "Agent",
        "GemAgent",
        "GemScripts",
        "TextLength",
        "ScriptCount",
        "ItemCount",
        "ParamCount",
        "ValueCount",
        "Run",
        "TestAbility",
        "NotifyText",
        "Event",
        "Number",
        "Rate",
        "NodeNames",
        "Left",
        "Right",
        "Targets",
        "External",
    ];
    let mut raw = vec![0; STRINGS];
    for name in names {
        raw.extend_from_slice(name.as_bytes());
        raw.push(0);
    }
    raw[..4].copy_from_slice(b"LGEM");
    let size = raw.len();
    let header = [
        1,
        size,
        size - STRINGS,
        names.len(),
        STRINGS,
        2,
        OBJECT,
        1,
        PROPS - 16,
        0,
        0,
        5,
        PROPS,
    ];
    for (i, n) in header.into_iter().enumerate() {
        put(&mut raw, 4 + i * 4, n as u32);
    }
    for (i, (class, start, end, count, first)) in
        [(1, SOURCE, SCRIPT, 1, 0), (2, SCRIPT, STRINGS, 4, 1)]
            .into_iter()
            .enumerate()
    {
        let pos = OBJECT + i * 64;
        put(&mut raw, pos + 4, class);
        put(&mut raw, pos + 16, (end - start) as u32);
        put(&mut raw, pos + 20, start as u32);
        put(&mut raw, pos + 32, count);
        put(&mut raw, pos + 36, first);
    }
    put(&mut raw, PROPS - 16, 18);
    put(&mut raw, PROPS - 12, 2);
    for (i, value) in [5, 1, 1, 5, 8].into_iter().enumerate() {
        let pos = PROPS + 16 * i;
        put(&mut raw, pos, 3 + i as u32);
        put(&mut raw, pos + 4, value);
        put(&mut raw, pos + 8, 1);
    }
    raw[SOURCE..SCRIPT].copy_from_slice(b"//\xe9\r\nPAD");
    put(&mut raw, SCRIPT, 8);
    put(&mut raw, SCRIPT + 4, 1);
    put(&mut raw, SCRIPT + 8, 21f32.to_bits());
    put(&mut raw, SCRIPT + 12, 16f32.to_bits());
    put(&mut raw, SCRIPT + 16, 1);
    put(&mut raw, ITEM, 9);
    put(&mut raw, ITEM + 8, 4 << 16 | 2);
    put(&mut raw, ITEM + 12, 1);
    put(&mut raw, ITEM + 16, 3);
    let params = [
        (10, 3, 0, 0),
        (12, 1, 1, 1),
        (13, 2, 1, 2),
        (14, 3, 2, 3),
        (17, 4, 3, 5),
    ];
    for (i, (name, ty, count, first)) in params.into_iter().enumerate() {
        let pos = PARAM + i * 16;
        put(&mut raw, pos, name);
        put(&mut raw, pos + 4, ty | count << 16);
        put(&mut raw, pos + 8, first);
    }
    let words = [
        11,
        (-7i32) as u32,
        0.89f32.to_bits(),
        15,
        16,
        1,
        u32::MAX,
        0,
    ];
    for (i, word) in words.into_iter().enumerate() {
        put(&mut raw, VALUE + 4 * i, word);
    }
    raw
}

#[test]
fn golem_agent_text_and_typed_script_tables() {
    let raw = fixture();
    assert_eq!(read_gem_agent(&raw).unwrap().as_deref(), Some("//é\r\n"));
    let tables = read_gem_scripts(&raw).unwrap().unwrap();
    assert_eq!(tables.values.len(), 8);
    assert_eq!(tables.params[0].array_index, Some(0));
    let actions = resolve_actions(&tables);
    let run = &actions[0];
    assert_eq!(run.name, "Run");
    assert_eq!((run.fps, run.frames), (21.0, 16.0));
    assert_eq!(run.params["NotifyText"], [GemValue::String("Event".into())]);
    let item = &run.items[0];
    assert_eq!(item.ability, "TestAbility");
    assert_eq!(item.thread, 2);
    assert!(item.disabled);
    assert_eq!(item.params["Number"], [GemValue::Int(-7)]);
    assert_eq!(item.params["Rate"], [GemValue::Float(0.89)]);
    assert_eq!(
        item.params["NodeNames"],
        [
            GemValue::String("Left".into()),
            GemValue::String("Right".into())
        ]
    );
    assert_eq!(
        item.params["Targets"],
        [
            GemValue::ObjectRef {
                index: 1,
                name: Some("Agent".into())
            },
            GemValue::ObjectRef {
                index: -1,
                name: Some("External".into())
            },
            GemValue::ObjectRef {
                index: 0,
                name: None
            },
        ]
    );
    serde_json::to_string(&actions).unwrap();
}

#[test]
fn golem_agent_rebases_split_tables() {
    let mut raw = fixture();
    // Replace the first object with a second copy of the script payload.
    let start = raw.len();
    raw.extend_from_within(SCRIPT..STRINGS);
    let size = raw.len() as u32;
    put(&mut raw, 8, size);
    raw.copy_within(OBJECT + 64..OBJECT + 128, OBJECT);
    put(&mut raw, OBJECT + 20, start as u32);
    put(&mut raw, start + VALUE - SCRIPT + 4, 42);
    let tables = read_gem_scripts(&raw).unwrap().unwrap();
    assert_eq!(tables.scripts[1].items, 1..2);
    assert_eq!(tables.scripts[1].params, 5..6);
    assert_eq!(tables.items[1].params, 6..10);
    assert_eq!(tables.params[6].first_value, 9);
    let actions = resolve_actions(&tables);
    assert_eq!(actions[0].items[0].params["Number"], [GemValue::Int(42)]);
    assert_eq!(actions[1].items[0].params["Number"], [GemValue::Int(-7)]);
}

#[test]
fn golem_agent_gal_preserves_branches_and_skips_comments() {
    let source = r#"/* action Ignored { rate 5; } */
action Test {
    set(2) AnimAll {
        if (Ready) script str("} // rate", Direction);
        else script "Café"; // blend 2;
        keepset .4 .4;
        chance 3 script "A";
        blendin .2; blendout .3; waitblendout 1;
    }
}
action Test { call Other; }"#;
    let actions = gal_actions(source);
    assert_eq!(actions.len(), 2);
    assert_eq!(actions[0].name, "Test");
    assert_eq!(actions[1].directives[0].arguments, "Other");
    let directives = &actions[0].directives;
    assert_eq!(directives.len(), 9);
    assert_eq!(directives[4].arguments, "3");
    assert_eq!(directives[6].command, "blendin");
    assert_eq!(directives[7].command, "blendout");
    assert_eq!(directives[8].command, "waitblendout");
    assert_eq!(directives[1].arguments, r#"str("} // rate", Direction)"#);
    assert_eq!(directives[2].arguments, r#""Café""#);
    assert_eq!(directives[3].line, 6);
    assert_eq!(directives[3].arguments, ".4 .4");
}

#[test]
fn golem_agent_absent_and_malformed_tables() {
    let mut raw = fixture();
    put(&mut raw, 24, 0); // import without local objects
    assert!(read_gem_agent(&raw).unwrap().is_none());
    assert!(read_gem_scripts(&raw).unwrap().is_none());

    let raw = fixture();
    for end in 0..raw.len() {
        assert!(read_gem_agent(&raw[..end]).is_err());
        assert!(read_gem_scripts(&raw[..end]).is_err());
    }
    let mut bad = raw.clone();
    put(&mut bad, PROPS + 4, 9);
    assert!(read_gem_agent(&bad).is_err());
    for (pos, word) in [
        (OBJECT + 64 + 16, (STRINGS - SCRIPT - 1) as u32),
        (PARAM + 16 + 4, 1 << 16 | 9), // unknown value type
        (PARAM + 16 + 8, 0),           // reuses the metadata value
        (ITEM + 12, 0),                // reuses the metadata parameter
    ] {
        let mut bad = raw.clone();
        put(&mut bad, pos, word);
        assert!(read_gem_scripts(&bad).is_err(), "at {pos:#x}");
    }
    for pos in [
        PROPS + 20,
        PROPS + 36,
        PROPS + 52,
        PROPS + 68,
        SCRIPT,
        SCRIPT + 4,
        SCRIPT + 16,
        ITEM,
        ITEM + 12,
        PARAM,
        PARAM + 16 + 4,
        PARAM + 16 + 8,
        VALUE,
        VALUE + 12,
        VALUE + 20,
    ] {
        let mut bad = raw.clone();
        put(&mut bad, pos, i32::MIN as u32);
        assert!(read_gem_scripts(&bad).is_err(), "at {pos:#x}");
    }
}

fn installed_character(relative: &str) -> Option<Vec<u8>> {
    let path = PathBuf::from(std::env::var_os("HOME")?)
        .join(".local/share/Steam/steamapps/common/Unreal II The Awakening/Meshes/Characters")
        .join(relative);
    match std::fs::read(&path) {
        Ok(raw) => Some(raw),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => panic!("{}: {e}", path.display()),
    }
}

#[test]
fn golem_agent_armor_if_installed() {
    let Some(raw) = installed_character("Biped/ArmorAnimsAgent.gem") else {
        return;
    };
    let source = read_gem_agent(&raw).unwrap().unwrap();
    assert!(source.contains("action A_S_Run"));
    assert!(source.contains("rate 0.89"));
    let gal = gal_actions(&source);
    let dodge = gal.iter().find(|a| a.name == "Event_A_Dodge").unwrap();
    assert!(dodge
        .directives
        .iter()
        .any(|d| d.command == "keepset" && d.arguments == "0.4 0.4"));
    let tables = read_gem_scripts(&raw).unwrap().unwrap();
    assert_eq!(tables.scripts.len(), 228);
    let actions = resolve_actions(&tables);
    let run = actions.iter().find(|s| s.name == "A_S_RunFrwd").unwrap();
    assert!((run.fps - 21.0).abs() < 0.001);
    assert_eq!(run.frames, 16.0);
    assert_eq!(
        run.items[0].params["ScriptName"],
        [GemValue::String("RunFrwd02_SS".into())]
    );
    assert_eq!(run.items[0].params["StartFrame"], [GemValue::Float(5.0)]);
    let upper = actions
        .iter()
        .find(|s| s.name == "X_UpperBodyOnly")
        .unwrap();
    assert_eq!(upper.items[0].params["NodeNames"].len(), 4);
    assert!(actions
        .iter()
        .flat_map(|s| &s.items)
        .any(|i| i.ability == "NodeLook" && i.disabled));
}

#[test]
fn golem_agent_merc_fem_if_installed() {
    let Some(raw) = installed_character("Biped/MercFemAnimsAgent.gem") else {
        return;
    };
    assert_eq!(read_gem_scripts(&raw).unwrap().unwrap().scripts.len(), 126);
}

#[test]
fn golem_agent_embedded_aida_if_installed() {
    let Some(raw) = installed_character("Aida/Aida.gem") else {
        return;
    };
    let source = read_gem_agent(&raw).unwrap().unwrap();
    assert!(source.contains("Aida") && source.contains("action "));
    let tables = read_gem_scripts(&raw).unwrap().unwrap();
    assert!(tables.params.iter().any(|p| matches!(
        p.values.first(),
        Some(GemValue::ObjectRef { name: Some(_), .. })
    )));
}
