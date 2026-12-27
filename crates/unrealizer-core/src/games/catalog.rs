// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Every Unreal series game in one table: how to recognise its files, what
//! Unrealizer can do with each kind of asset today, and the conversion quirks
//! learned from real game packages.
//!
//! This is the data behind `unrealizer scan` and `unrealizer support`. Treat a
//! quirk as a checked fact for that game, not a rule for every game.

use std::path::Path;

use serde::Serialize;

use crate::package::{EngineGeneration, PackageHeader};

/// One Unreal series title (plus the generic UE4/UE5 targets).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Title {
    Unreal,
    Ut99,
    Ut99Dreamcast,
    Ut99Ps2,
    Ut2003,
    Unreal2,
    Ut2004,
    Uc1,
    Uc2,
    Ut3,
    Ut3Ps3,
    Ut3Xbox360,
    Udk,
    Ut4,
    Ue5,
}

/// What Unrealizer does with one kind of asset for one game.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    /// Converts today and has been checked on real game files.
    Works,
    /// Opens and lists, or converts in part; the note says what is missing.
    Partial,
    /// Not supported yet; the note names the workaround.
    No,
}

impl Level {
    pub fn label(self) -> &'static str {
        match self {
            Level::Works => "yes",
            Level::Partial => "partly",
            Level::No => "not yet",
        }
    }
}

/// Asset kinds a user thinks in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetKind {
    Characters,
    Weapons,
    Maps,
    StaticMeshes,
    Textures,
    Sounds,
}

impl AssetKind {
    pub const ALL: [AssetKind; 6] = [
        AssetKind::Characters,
        AssetKind::Weapons,
        AssetKind::Maps,
        AssetKind::StaticMeshes,
        AssetKind::Textures,
        AssetKind::Sounds,
    ];

    pub fn label(self) -> &'static str {
        match self {
            AssetKind::Characters => "Characters",
            AssetKind::Weapons => "Weapons",
            AssetKind::Maps => "Maps",
            AssetKind::StaticMeshes => "Static meshes",
            AssetKind::Textures => "Textures",
            AssetKind::Sounds => "Sounds",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Support {
    pub kind: AssetKind,
    pub level: Level,
    pub note: &'static str,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Quirk {
    pub topic: &'static str,
    pub text: &'static str,
    /// Where the fact was verified (e.g. engine format notes or UE Viewer).
    pub source: &'static str,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct TitleInfo {
    pub title: Title,
    /// Short id for the command line (`ut2004`, `uc2`...).
    pub id: &'static str,
    pub name: &'static str,
    pub year: u16,
    pub platform: &'static str,
    pub engine: &'static str,
    /// Package version / licensee numbers, as text for people.
    pub versions: &'static str,
    /// File extensions this game ships content in.
    pub extensions: &'static [&'static str],
    /// Where the files are inside an install or disc.
    pub layout: &'static str,
    pub support: &'static [Support],
    pub quirks: &'static [Quirk],
}

use AssetKind::*;
use Level::*;

const fn s(kind: AssetKind, level: Level, note: &'static str) -> Support {
    Support { kind, level, note }
}

const fn q(topic: &'static str, text: &'static str, source: &'static str) -> Quirk {
    Quirk {
        topic,
        text,
        source,
    }
}

const UT99_FINDINGS: &str = "UT99 format notes";
const UT3_FINDINGS: &str = "UT3 / UT2004 format notes";
const UC1_FINDINGS: &str = "UC1 format notes";
const U2_FINDINGS: &str = "Unreal II format notes";
const PACK_FINDINGS: &str = "UT2004 format notes";
const ROBOTS_FINDINGS: &str = "UT3 editor notes";
const UNREALIZER_FINDINGS: &str = "Unrealizer format notes";
const UEVIEWER: &str = "UE Viewer GameDatabase.cpp / UnPackage2.cpp";

const UE1_SHARED: &[Support] = &[
    s(
        Characters,
        Works,
        "LodMesh/Mesh (vertex anim as morph targets) and Bonus Pack 4 SkeletalMesh/Animation (SkeletalChars.u) to glTF",
    ),
    s(
        Weapons,
        Works,
        "same path as characters (first- and third-person meshes)",
    ),
    s(
        Maps,
        Works,
        "BSP, actors, textures and placed meshes to a glTF scene",
    ),
    s(
        StaticMeshes,
        No,
        "UE1 has no static meshes; decorations are vertex meshes",
    ),
    s(Textures, Works, "PNG/TGA/EXR, palettes and masked index 0"),
    s(Sounds, Works, "first WAV in a .uax"),
];

const UE1_QUIRKS: &[Quirk] = &[
    q("mesh", "Packed vertices are X 11, Y 11, Z 10 bits (signed); apply the LodMesh MeshScale from the package (Soldier 0.0625, 0.0625, 0.125).", UT99_FINDINGS),
    q("axes", "RotOrigin (0,16384,-16384) means pawn space = (Zm, Xm, Ym): up is +Y and forward is +Z in mesh space. RotOrigin (0,0,0) is already pawn space.", UT99_FINDINGS),
    q("mesh", "umodel drops the 3 weapon-triangle verts and splits one vertex per wedge; weld wedges by identical packed values across all frames.", UT99_FINDINGS),
    q("weapon", "The weapon triangle (first SpecialVerts of every frame): v0->v1 points along the barrel, v2->v0 points up.", UT99_FINDINGS),
    q("skins", "Skin slots: 0 = <set>1, 1 = <set>2, 2 = <set>3, 3 = face <set>4<Name>. Team skins are <slot>T_<n> or <slot>_<n> depending on the set.", UT99_FINDINGS),
    q("textures", "Masked texels are palette index 0; the alpha umodel writes for Unreal 1 skins is junk. Two-sided polygons need two faces in a skeletal export.", UT99_FINDINGS),
    q("animation", "Vertex animation does convert to bones: per-bone rigid clustering reproduced Soldier's 700 frames at 0.5 UU mean error.", UT99_FINDINGS),
    q("containers", "UMOD containers mix folder case (System\\ and system\\ in Bonus Pack 4); `unrealizer unpack` keeps the first spelling so Linux gets one folder.", "Unrealizer unpack of UTBonusPack4.umod, 2026-12-01"),
    q("winding", "An axis mapping with determinant -1 mirrors the mesh; check triangle winding against an Epic PSK in a real client, front and back. Blender draws both sides and hides it.", UT99_FINDINGS),
];

const UT2_SUPPORT: &[Support] = &[
    s(Characters, Works, "skeletal mesh, skeleton, animations and slot skins to one glTF folder"),
    s(Weapons, Works, "Weapons.ukx with WeaponSkins.utx, same path as characters"),
    s(Maps, Works, "BSP, static meshes, blended terrain layers (rotation, inversion, edge turn, hidden quads, pan and alpha maps), movers with their skins, skeletal mesh actors and lights; no emitters yet"),
    s(StaticMeshes, Works, ".usx to glTF or FBX"),
    s(Textures, Works, "DXT1/3/5, P8, RGBA8; shaders resolve to their diffuse"),
    s(Sounds, Works, "first WAV in a .uax"),
];

const UT2_QUIRKS: &[Quirk] = &[
    q("skeleton", "Stock Bip01 sits at pelvis height (about 50-56 UU); all body motion is on the root Bip01 and Bip01 Pelvis is constant.", PACK_FINDINGS),
    q("actorx", "ActorX .psk triangles are clockwise. Child bone local orientation uses the transposed matrix of the quaternion; .psa bone 0 must have ParentIndex 0.", UT3_FINDINGS),
    q("actorx", "umodel-exported .psa files carry parent_index 0, zero bind translations and identity rotations on every bone; take the hierarchy and bind pose from the matching .psk.", UT3_FINDINGS),
    q("import", "ucc make zeroes FMeshMaterial.TextureIndex on multi-material SkeletalMesh imports (Body maps onto Head); patch the indices back to 0..N-1 after import.", UT3_FINDINGS),
    q("ragdoll", "Karma (.ka) bone ids must be lower case: the engine lowercases RefSkeleton names before a case-sensitive lookup. LevelInfo.MaxRagdolls defaults to 4.", UT3_FINDINGS),
    q("packages", "Never give a .u and a .uax/.ukx the same package name: packages resolve by name across extensions and shadow each other.", UT3_FINDINGS),
    q("menu", "A UPL record with any Menu= value other than \"\" or \"SP\" is a lock key on retail 3369: the character shows a question mark and cannot be picked.", UT99_FINDINGS),
    q("menu", "Characters are found by DefaultName; a name already used by stock or another pack shadows it. Suffix clashes (for example Name_UT3).", UT99_FINDINGS),
    q("team", "SpeciesType.SetTeamSkin only renames Skins[0] to BodySkinName_<team>; the face is tinted only with TeamFace=1. The player-select preview sets only Skins[0] and Skins[1].", U2_FINDINGS),
    q("imports", "Retail 3369 and OldUnreal 3374 ship different XGame defaults (PlayerSounds2.uax exists only in 3374). Check every shipped import against both installs.", UT3_FINDINGS),
    q("scale", "Match stock on-screen height: males about 92.4 UU, females 92.0, Skaarj 93.8 in Idle_Rifle.", UT99_FINDINGS),
    q("packages", "Not every UT2004 package is version 118-128: 30 textures packages are version 99 and Sounds/Announcer.uax is 68. Tell the game from the install, not the version alone.", "Unrealizer scan of the Steam UT2004 install, 2026-12-01"),
    q("prototype", "UE1-layout packages (version 94, licensee 14) store player bodies as ecaMesh/ecaSkin/ecaAnim, not SkeletalMesh. convert/render take the ecaMesh name (mBotD); skins come from PlayerSkins.utx by name (<Name>BodyA, <Name>HeadA).", UNREALIZER_FINDINGS),
];

pub static CATALOG: &[TitleInfo] = &[
    TitleInfo {
        title: Title::Unreal,
        id: "unreal",
        name: "Unreal (1998) / Unreal Gold",
        year: 1998,
        platform: "PC",
        engine: "UE1",
        versions: "60-69",
        extensions: &["u", "unr", "utx", "uax", "umx", "3d"],
        layout: "System/*.u (meshes, classes), Maps/*.unr, Textures/*.utx, Sounds/*.uax, Music/*.umx",
        support: UE1_SHARED,
        quirks: UE1_QUIRKS,
    },
    TitleInfo {
        title: Title::Ut99,
        id: "ut99",
        name: "Unreal Tournament (UT99 / GOTY)",
        year: 1999,
        platform: "PC",
        engine: "UE1",
        versions: "68-69",
        extensions: &["u", "unr", "utx", "uax", "umx", "umod"],
        layout: "System/BotPack.u and UnrealShare.u/UnrealI.u (meshes), Maps/*.unr, Textures/*.utx (skins), Sounds/*.uax; bonus packs ship as .umod",
        support: UE1_SHARED,
        quirks: UE1_QUIRKS,
    },
    TitleInfo {
        title: Title::Ut99Dreamcast,
        id: "ut99dc",
        name: "Unreal Tournament (Dreamcast)",
        year: 2001,
        platform: "Dreamcast",
        engine: "UE1",
        versions: "69",
        extensions: &["u", "unr", "utx", "pvr", "adx", "dat"],
        layout: "GD-ROM Track 03/23: BOTPACK.U, DCEXTRA.U, DCTEX.UTX, DCMINITEX.UTX, *.UNR, *.PVR, VOICE*/*.ADX, *.DAT linear streams",
        support: &[
            s(Characters, Works, "BOTPACK.U LodMeshes use Secret Level's triangle strips + bit-15 delta vertex stream; convert to glTF"),
            s(Weapons, Works, "same stripped/compressed LodMesh format in BOTPACK.U"),
            s(Maps, Partial, "standalone .UNR maps and *_DC.DAT world BSP convert to glTF; .DAT actor meshes resolve from companion packages such as BOTPACK.U when their placements are recovered"),
            s(StaticMeshes, No, "UE1 has no static meshes"),
            s(Textures, Partial, "Sega PowerVR PVRT supports VQ and small VQ, twiddled and rectangular RGB/YUV422, and inline PAL4/PAL8 palettes"),
            s(Sounds, Works, ".U sounds (1-ch RIFF/WAVE Yamaha AICA ADPCM) and standalone VOICE*/*.ADX export to 16-bit PCM WAV"),
        ],
        quirks: &[
            q("textures", "Dreamcast .UTX mips store 16-byte PVRT headers (mostly VQ 256x4 codebook + twiddled indices, plus Twiddled ARGB1555/RGB565) with no Format tag on the UTexture.", UNREALIZER_FINDINGS),
            q("meshes", "Secret Level's DC ULodMesh leaves PC Verts and Faces empty and appends triangle strips, strip vertex indices, u16 bit-15 delta/full31 frame vertices, frame offsets, and strip UVs.", UNREALIZER_FINDINGS),
            q("sounds", "DCEXTRA.U prepends 4 zero bytes before a RIFF/WAVE header using wFormatTag=0x0020 (Yamaha AICA ADPCM); voice lines are CRI .ADX streams.", UNREALIZER_FINDINGS),
            q("dat", "ENTRY.DAT starts with UMOD magic 0x9FE3C5A3 and per-file headers; *_DC.DAT maps interleave dependency package headers mid-stream like PS2 .lin.", UNREALIZER_FINDINGS),
        ],
    },
    TitleInfo {
        title: Title::Ut99Ps2,
        id: "ut99ps2",
        name: "Unreal Tournament (PlayStation 2)",
        year: 2000,
        platform: "PS2",
        engine: "UE1",
        versions: "69 (inside .UMD and .lin)",
        extensions: &["umd", "lin"],
        layout: "Packages in .UMD containers (same format as .umod); levels as .lin linear-load recordings",
        support: &[
            s(Characters, Partial, "unpack the .UMD, then convert as UT99; Epic's PS2 ActorX drop is the better source for skeletal bodies"),
            s(Weapons, Partial, "unpack the .UMD, then convert as UT99"),
            s(Maps, Works, "world BSP in .lin linear-load streams converts to glTF (54/54 maps verified; pass --search <UT99 Textures> for skins, placed actors omitted)"),
            s(StaticMeshes, No, "UE1 has no static meshes"),
            s(Textures, Partial, "unpack standalone packages or use export-texture on embedded P8 textures in .lin streams. Keep common.lin beside the map for shared tables and palettes"),
            s(Sounds, Partial, "unpack the .UMD first"),
        ],
        quirks: &[
            q("textures", "PS2 textures are plain UE1 UTexture: 8-bit indices in row-major order, no GS swizzle; the Palette is a separate object with no CSM1 swap.", UT99_FINDINGS),
            q("lin", "A .lin is the bytes the game read while loading a level; export offsets point into the virtual package, not the .lin. common.lin holds Botpack's tables.", UT99_FINDINGS),
            q("actorx", "Epic's raw PS2 ActorX files import with no Y mirror; every face uses material 0 and the skin slot is on the wedge; bone names are space-padded to 31 chars.", UT99_FINDINGS),
            q("scale", "PS2 bodies stand about 265 units; MESHMAP SCALE 0.3443 gives 91.5 UU.", UT99_FINDINGS),
        ],
    },
    TitleInfo {
        title: Title::Ut2003,
        id: "ut2003",
        name: "Unreal Tournament 2003",
        year: 2002,
        platform: "PC",
        engine: "UE2",
        versions: "117-120, licensee 25-28",
        extensions: &["u", "ut2", "ukx", "usx", "utx", "uax"],
        layout: "Same folders as UT2004",
        support: UT2_SUPPORT,
        quirks: UT2_QUIRKS,
    },
    TitleInfo {
        title: Title::Unreal2,
        id: "unreal2",
        name: "Unreal II: The Awakening",
        year: 2003,
        platform: "PC",
        engine: "UE2",
        versions: "110, licensee 1331/1585/2481/2609",
        extensions: &["u", "un2", "utx", "usx", "uax", "gem"],
        layout: "Maps/*.un2, Textures/*.utx, characters in Golem .gem files",
        support: &[
            s(
                Characters,
                Works,
                "native Golem .gem (LGEM) skeletal meshes, 5-byte compressed bone animations and .utx textures to glTF (146 model .gem files verified); use --skins for companion *Anims.gem if in another folder",
            ),
            s(
                Weapons,
                Works,
                "native Golem .gem (LGEM) meshes, textures and animations (as characters)",
            ),
            s(Maps, Works, "BSP, actors and the map's own static meshes; pass --search <install> for the shared .usx/.utx packages"),
            s(StaticMeshes, Works, "version 110 already uses the UT2004 static mesh layout"),
            s(Textures, Works, "one extra byte sits between the properties and the mips; includes G16 heightmaps"),
            s(Sounds, Works, "all 77 Steam .uax sound packages export to WAV"),
        ],
        quirks: &[
            q("golem", "Pass a real blueprint id to U2GemExport (-id SkaarjLight_Default); id 0 is the shared _Common part and crashes. The mesh-to-animation link is the GemScripts list the body imports.", U2_FINDINGS),
            q("axes", "Golem space is Y-up facing +Z, and Golem bones point down local +Z. One constant re-base C = [[0,1,0],[0,0,1],[1,0,0]] plus renaming Merc * to Bip01 * makes stock UT2004 aim and ragdolls work.", U2_FINDINGS),
            q("weapon", "Use the LG (Large) stance for rifle and locomotion slots; SM makes stock rifles point straight up.", U2_FINDINGS),
            q("materials", "Golem material slot names are unreliable; check slot geometry and the MattT.utx shader order. Shaders use the diffuse alpha as SpecularityMask.", U2_FINDINGS),
        ],
    },
    TitleInfo {
        title: Title::Ut2004,
        id: "ut2004",
        name: "Unreal Tournament 2004",
        year: 2004,
        platform: "PC",
        engine: "UE2",
        versions: "118-128, licensee 25-29 (ships some UT2003-era packages)",
        extensions: &["u", "ut2", "ukx", "usx", "utx", "uax", "ka", "ut4mod"],
        layout: "Animations/*.ukx (characters, weapons), Textures/PlayerSkins.utx and WeaponSkins.utx, StaticMeshes/*.usx, Maps/*.ut2, Sounds/*.uax, KarmaData/*.ka",
        support: UT2_SUPPORT,
        quirks: UT2_QUIRKS,
    },
    TitleInfo {
        title: Title::Uc1,
        id: "uc1",
        name: "Unreal Championship (Xbox)",
        year: 2002,
        platform: "Xbox",
        engine: "UE2",
        versions: "119, licensee 28/29/30",
        extensions: &["umd", "lin", "ukx", "utx"],
        layout: "System/XBoxGame.umd holds 139 whole packages (all characters); System/*.lin are only the load cache",
        support: &[
            s(Characters, Works, "unpack XBoxGame.umd, then convert the .ukx (7/7 real packages pass)"),
            s(Weapons, Partial, "unpack XBoxGame.umd (as characters)"),
            s(Maps, Partial, "world BSP in chunked-zlib .lin linear-load streams converts to glTF (32/32 playable maps verified); placed StaticMeshActors also recover in .lin maps (BR-Adrift verified)"),
            s(StaticMeshes, Partial, "v119 static meshes (standalone and .lin linear streams) convert to glTF/FBX"),
            s(Textures, Works, "the top mip is often empty; the first mip with data is exported"),
            s(Sounds, Partial, "export-sound converts XACT .xwb wave banks to WAV. Companion .xsb banks supply cue names. Package audio is unsupported"),
        ],
        quirks: &[
            q("container", "Ignore the .lin streams for characters: System/XBoxGame.umd is a plain UMOD with whole, uncompressed v119 packages.", UC1_FINDINGS),
            q("names", "Name entries are u16 length + chars + NUL + u32 flags, not an FString.", UEVIEWER),
            q("content", "All 24 UC1 meshes are lower-poly Xbox cuts of the UT2004 meshes; skins are the same art at Xbox resolution, except JuggFemaleBBodyA (yellow) and EgyptFemaleAHeadB.", UC1_FINDINGS),
            q("animation", "Each UC1 animation set has 11-15 sequences UT2004 lacks (Death_Impact*, Death_Fly, Slide*, Gesture_Cheer).", UC1_FINDINGS),
        ],
    },
    TitleInfo {
        title: Title::Uc2,
        id: "uc2",
        name: "Unreal Championship 2: The Liandri Conflict (Xbox)",
        year: 2005,
        platform: "Xbox",
        engine: "UE2 (2X branch)",
        versions: "140-151, licensee 0/1",
        extensions: &["ukx", "utx", "usx", "unr", "uax", "u"],
        layout: "Extracted disc: Animations/*.ukx, XboxAnimations/*.ukx, Textures/*.utx, XboxTextures/*_uma.xpr, Maps/*.unr, Sounds/*.xwb",
        support: &[
            s(Characters, Works, "meshes and animations; skins come from T_CharacterSkins.utx (pass --skins), matched by mesh name"),
            s(Weapons, Works, "XboxAnimations/K_Weapons.ukx (24/24 weapons, 376 external _uma.xpr animations) verified to glTF"),
            s(Maps, Partial, "BSP and actors; static meshes draw when their packages are found (--search) and store geometry in the package"),
            s(StaticMeshes, Partial, "licensee 0 (triangle strips) and licensee 1 (Xbox _uma.xpr/_pb.xpr companions) convert to glTF/FBX"),
            s(Textures, Works, "every texture in T_CharacterSkins.utx converts"),
            s(Sounds, Partial, "export-sound converts standard and compact XACT .xwb wave banks (182/183 UC2 banks, 7,211 WAVs verified; WMA unsupported). Companion .xsb banks supply cue names. Package audio is unsupported"),
        ],
        quirks: &[
            q("packages", "From version 145 there is no compact index: FName indices, FString lengths and array counts are int32. From 150 the import/export PackageIndex is int16.", UEVIEWER),
            q("objects", "From version 148 every property tag starts with a UseObject byte; UseObject 1 with object 0 ends the list (None), which is how struct properties end.", UEVIEWER),
            q("animation", "From version 147 animation keys sit in one byte buffer; the package stream holds each key array's byte size. Tracks are UE2.5 flex tracks (packed 48-bit quaternions).", UEVIEWER),
            q("meshes", "Static mesh index buffers are triangle strips and a section's NumFaces counts indices. Actors saved in a state store a 16-bit code offset.", "Unrealizer, checked on DM-Praxis.unr"),
            q("tools", "umodel needs -game=uc2 for UC2 packages; -game=ut2 for UT2004, -game=ue1 for UT99, and no -game for UT3.", PACK_FINDINGS),
        ],
    },
    TitleInfo {
        title: Title::Ut3,
        id: "ut3",
        name: "Unreal Tournament 3",
        year: 2007,
        platform: "PC",
        engine: "UE3",
        versions: "512",
        extensions: &["upk", "ut3", "u"],
        layout: "UTGame/CookedPC/Characters/*.upk, CookedPC/Weapons/WP_*.upk, CookedPC/Maps/*.ut3",
        support: &[
            s(Characters, Works, "skeletal mesh, animations and diffuse texture to glTF (single packages; modular parts are not assembled)"),
            s(Weapons, Works, "all 32 stock WP_*.upk skeletal weapons with animations and sockets"),
            s(Maps, Works, "world BSP, blended terrain, placed static meshes and lights (KHR_lights_punctual) to glTF (DM-Deck 7233 BSP tris / 4772 actors / 659 lights, WAR-Torlan 106390 terrain tris)"),
            s(StaticMeshes, Works, "meshes, sections and RB_BodySetup collision to glTF (Environments/*.upk verified)"),
            s(Textures, Works, "inline mips and companion .tfc streamed mips decode to PNG (export-texture --all works)"),
            s(Sounds, Works, "all 17 SoundNodeWave packs in Sounds/INT/ export to .ogg (2036 files)"),
        ],
        quirks: &[
            q("assembly", "UT3 characters are modular: DefaultCustomChar.ini lists the parts; XShoPad expands to both LShoPad and RShoPad. Parts composite into 2048x2048 body and head atlases.", UT3_FINDINGS),
            q("materials", "Normal maps are DirectX (-Y): invert green before a tangent-space normal node. Necris and Corrupt _E01 emissives keep the glow in R only; G and B are masks.", UT3_FINDINGS),
            q("uv", "Some meshes wrap mirrored UV islands outside [0,1] (Reaper U up to 2.0); sample modulo 1.", UT3_FINDINGS),
            q("skeleton", "UT3 cloth and hair bones are unkeyed PhysX bones: give every frame their bind translation, not (0,0,0).", UT3_FINDINGS),
            q("import", "UT3 has no import commandlet and exec scripts are fatal; type NEW TextureFactory / SkeletalMeshFactory commands into the editor command bar, creating material instances before meshes so PSK import auto-assigns them.", ROBOTS_FINDINGS),
            q("import", "After every PSK import check Launch.log for \"N active bones\": a skinned mesh with 1 active bone has a broken weight table.", ROBOTS_FINDINGS),
            q("tools", "umodel has no -game=ut3; leave -game out and it detects UT3 (version 512).", ROBOTS_FINDINGS),
            q("text", "Four DefaultCustomChar.ini entries misspell their description keys (Archane, Blaine, Nocture, Rock); fall back to <name>_description.", UT3_FINDINGS),
        ],
    },
    TitleInfo {
        title: Title::Ut3Ps3,
        id: "ut3-ps3",
        name: "Unreal Tournament 3 (PS3)",
        year: 2007,
        platform: "PS3",
        engine: "UE3",
        versions: "512 (big-endian, zlib)",
        extensions: &["xxx"],
        layout: "PS3_GAME/USRDIR/UTGAME/COOKEDPS3/*.XXX",
        support: &[
            s(Characters, Works, "zlib-compressed .XXX characters convert to glTF (CH_IRONGUARD_MALE_SF.XXX verified); modular parts are not assembled"),
            s(Weapons, Works, "skeletal weapons with animations and sockets convert cleanly from cooked .XXX packages (SK_WP_BioRifle_1P verified)"),
            s(Maps, Works, "world BSP, blended terrain, console StaticMeshCollectionActor/StaticLightCollectionActor groups and lights convert to glTF (DM-DECK.XXX 7233 BSP tris / 4666 actors / 659 lights, WAR-TORLAN.XXX 106390 terrain tris)"),
            s(StaticMeshes, Works, "big-endian v512 static meshes convert cleanly (DM-DECK.XXX verified)"),
            s(Textures, Works, "reads companion CHARTEXTURES.TFC / TEXTURES.TFC top mips (up to 1024x1024, 155 PNGs) plus inline RSX DXT lower mips"),
            s(Sounds, Works, "SoundNodeWave extracts Sony .msf and transcodes to 16-bit PCM WAV via ffmpeg"),
        ],
        quirks: &[],
    },
    TitleInfo {
        title: Title::Ut3Xbox360,
        id: "ut3-xbox360",
        name: "Unreal Tournament 3 (Xbox 360)",
        year: 2008,
        platform: "Xbox 360",
        engine: "UE3",
        versions: "514 (big-endian, LZX)",
        extensions: &["xxx"],
        layout: "UTGame/CookedXenon/*.xxx",
        support: &[
            s(Characters, Works, "LZX-compressed .xxx characters convert to glTF with untiled .tfc textures (CH_IRNM_Blaine_SF.xxx verified); modular parts are not assembled"),
            s(Weapons, Works, "LZX-compressed .xxx skeletal weapons with animations convert cleanly (SK_WP_BioRifle_1P verified)"),
            s(Maps, Works, "world BSP, blended terrain, console StaticMeshCollectionActor/StaticLightCollectionActor groups and lights convert to glTF (DM-Sanctuary.xxx 6016 BSP tris / 524288 terrain tris / 4415 actors / 551 lights, WAR-Torlan.xxx 106390 terrain tris)"),
            s(StaticMeshes, Works, "v514 big-endian static meshes (which omit FStaticMeshSection3::f30) and collision convert cleanly (DM-Sanctuary.xxx verified)"),
            s(Textures, Works, "streams high-res CharTextures.tfc / Textures.tfc mips (up to 1024x1024, 18 PNGs) and untiles via XGAddress2DTiledOffset"),
            s(Sounds, Works, "SoundNodeWave extracts Xbox 360 .xma (wraps XMA2 into RIFF/WAVE and transcodes to 16-bit PCM WAV via ffmpeg)"),
        ],
        quirks: &[],
    },
    TitleInfo {
        title: Title::Udk,
        id: "udk",
        name: "UDK (Unreal Development Kit)",
        year: 2009,
        platform: "PC",
        engine: "UE3",
        versions: "664-868",
        extensions: &["upk", "udk", "umap", "u"],
        layout: "UDKGame/Content and CookedPC",
        support: &[
            s(Characters, Works, "v664-868 skeletal meshes (including v806+ FMultisizeIndexContainer) + materials/textures to glTF/FBX (CH_LIAM_Cathode.upk, CH_IronGuard_Male.upk verified)"),
            s(Weapons, Works, "UDK weapon skeletal meshes + materials/textures to glTF/FBX (WP_LinkGun.upk verified)"),
            s(Maps, Works, "v868 .udk/.umap/.upk maps with UModel BSP, StaticMesh actors, and Content/ + Engine/Content/ lookup (20/20 converted in UDK sweep; some texture warnings)"),
            s(StaticMeshes, Works, "v868 StaticMesh with compact FkDOPBounds and 2/4-byte index buffers to glTF/FBX (671/671 converted in UDK sweep)"),
            s(Textures, Works, "inline mips plus ancestor/sibling CookedPC .tfc streamed mips to PNG/TGA/EXR"),
            s(Sounds, Works, "SoundNodeWave Ogg/WAV extraction via export-sound (701 sounds verified in UDK sweep)"),
        ],
        quirks: &[q("packages", "UE3 names and FNames are int32 index + number; object flags are 64-bit from version 195.", UNREALIZER_FINDINGS)],
    },
    TitleInfo {
        title: Title::Ut4,
        id: "ut4",
        name: "Unreal Tournament (2014-2017 pre-alpha, UE4)",
        year: 2014,
        platform: "PC",
        engine: "UE4",
        versions: "UE4 file version 4xx-5xx",
        extensions: &["uasset", "uexp", "umap", "pak"],
        layout: "UnrealTournament/Content/Paks/*.pak",
        support: &[
            s(Characters, Works, "skeletal mesh + skeleton + skin weights + materials/textures + AnimSequence (--anim) to glTF (convert --to gltf, export-mesh, mix, print, render, batch, viewer, Blender); checked on real UT4 paks (Bio_Rifle_1p + Idle_BIO/Shoot_BIO) and Code Vein UE4.18"),
            s(Weapons, Works, "as characters (including 1P/3P weapons with AnimSequence animations)"),
            s(Maps, Works, ".umap static, instanced/foliage, and skeletal placements, Landscape heightmaps, punctual/sky lights, and cached PBR materials/textures to glTF (convert --to gltf, print, render, viewer); checked on UT4 Example_Map (59/60 placements), CTF-Face (2229/2334 placements, 147 lights), and Bloodstained"),
            s(StaticMeshes, Works, "LOD0 with materials and textures to glTF/FBX (convert --to gltf, export-mesh, batch, viewer, Blender), from loose files or .pak (--game)"),
            s(Textures, Works, "cooked Texture2D to PNG/TGA/EXR, inline or .ubulk mips, straight from .pak (--game)"),
            s(Sounds, Works, "cooked SoundWave (Ogg Vorbis, Opus, ADPCM, inline/.ubulk PCM -> WAV) via export-sound and batch --game"),
        ],
        quirks: &[q("packages", "UT4 archives use a hybrid UE4.16/4.15 layout (pre-split skeletal mesh v5 with UE4.16 export tables) and auto-detect under --game or in the viewer; for loose version-less .uasset files pass --ue ut4 (do not use 4.15, which sets file_version_ue4=510 and misreads 64-bit export tables).", UNREALIZER_FINDINGS)],
    },
    TitleInfo {
        title: Title::Ue5,
        id: "ue5",
        name: "Unreal Engine 5 project",
        year: 2022,
        platform: "PC",
        engine: "UE5",
        versions: "UE5 file version 1000+",
        extensions: &["uasset", "uexp", "umap", "uproject"],
        layout: "<Project>/Content",
        support: &[
            s(Characters, Partial, "cooked SkeletalMesh + AnimSequence (--anim) + materials to glTF, and UE5.7 Skeleton payload round-trip; inline ACL animations; full .uasset SkeletalMesh writer not yet"),
            s(Weapons, Partial, "as characters"),
            s(Maps, Partial, ".umap static, instanced/foliage, skeletal placements, landscapes, World Partition cells and lights to glTF (UE5.9 OpenWorld/FourCubes/Template_Default verified)"),
            s(StaticMeshes, Works, "cooked and uncooked static meshes with materials/textures (UE5.1 Clay and UE5.9 v1010 verified) to glTF/FBX, from loose files or .pak/.utoc (--game); unversioned games need --usmap"),
            s(Textures, Works, "read cooked and uncooked textures (inline or .ubulk); write cooked Texture2D .uasset (convert --to ue45)"),
            s(Sounds, Partial, "cooked and uncooked SoundWave (Ogg/Opus/PCM/ADPCM/BINKA -> WAV; RADA raw extract) via export-sound and batch; verified on UT4 and UE5.9 samples"),
        ],
        quirks: &[q("import", "The reliable route into UE5 today is glTF: convert the old asset with --to gltf and import the folder with Interchange.", UNREALIZER_FINDINGS)],
    },
];

pub fn info(title: Title) -> &'static TitleInfo {
    CATALOG
        .iter()
        .find(|t| t.title == title)
        .expect("every Title has a catalog entry")
}

/// Look up a game by its command-line id or a loose name (`ut2k4`, `UC2`).
pub fn find(id: &str) -> Option<&'static TitleInfo> {
    let id = id.trim().to_ascii_lowercase();
    let alias = match id.as_str() {
        "ut" | "ut1" | "utgoty" => "ut99",
        "utdc" | "ut99-dc" | "dreamcast" => "ut99dc",
        "ut2k4" | "2004" => "ut2004",
        "ut2k3" | "2003" => "ut2003",
        "u1" | "unrealgold" | "unreal1" => "unreal",
        "u2" => "unreal2",
        "ut3-ps3" | "ut3ps3" => "ut3-ps3",
        "ut3-xbox360" | "ut3-360" | "ut3xbox360" => "ut3-xbox360",
        "ue4" => "ut4",
        "ue5project" => "ue5",
        other => other,
    };
    CATALOG.iter().find(|t| t.id == alias)
}

/// Which games a package header can belong to, most likely first. Version
/// and licensee ranges follow UE Viewer's `FArchive::DetectGame` and the
/// samples in `test-assets/`.
pub fn identify_package(h: &PackageHeader, path: &Path) -> Vec<Title> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let (v, lic) = (h.version, h.licensee_version);
    match h.generation {
        // UT2004 ships packages saved during UT2003 development at version 99
        // (30 .utx in Textures/); no UE1 game wrote 70-99.
        EngineGeneration::Ue1 if v >= 70 => vec![Title::Ut2004, Title::Ut2003],
        EngineGeneration::Ue1 => {
            if v >= 68 {
                vec![Title::Ut99, Title::Unreal]
            } else {
                vec![Title::Unreal, Title::Ut99]
            }
        }
        EngineGeneration::Ue2 => {
            if h.is_unreal2() {
                vec![Title::Unreal2]
            } else if h.uses_uc1_names() {
                vec![Title::Uc1]
            } else if (140..=151).contains(&v) && lic <= 1 {
                vec![Title::Uc2]
            } else if (117..=120).contains(&v) && (25..=28).contains(&lic) {
                vec![Title::Ut2004, Title::Ut2003]
            } else if (121..=128).contains(&v) && lic == 29 {
                vec![Title::Ut2004]
            } else if ext == "un2" {
                vec![Title::Unreal2]
            } else {
                Vec::new()
            }
        }
        EngineGeneration::Ue3 => {
            if v == 512 && ext == "xxx" {
                vec![Title::Ut3Ps3, Title::Ut3]
            } else if v == 512 {
                vec![Title::Ut3]
            } else if v == 514 {
                vec![Title::Ut3Xbox360, Title::Ut3]
            } else if (664..=868).contains(&v) {
                vec![Title::Udk]
            } else {
                Vec::new()
            }
        }
        EngineGeneration::Ue4 => vec![Title::Ut4],
        EngineGeneration::Ue5 => vec![Title::Ue5],
    }
}

pub(crate) const UT99_PS2_MARKERS: &[&str] = &["PSX2SHIP.UMD", "PSX2LINS.UMD", "PSX2GAME.INI"];

/// Files whose presence under a folder identifies an install (or extracted
/// disc) of a game. Checked in this order, so console/UT99 markers win cleanly.
const INSTALL_MARKERS: &[(Title, &[&str])] = &[
    (Title::Ut99Ps2, UT99_PS2_MARKERS),
    (
        Title::Ut99Dreamcast,
        &["UTDC.BIN", "DCTEX.UTX", "DCEXTRA.U"],
    ),
    (
        Title::Ut99,
        &[
            "System/UnrealTournament.exe",
            "System/UnrealTournament.ini",
            "System64/UnrealTournament.ini",
            "System/ut-bin",
        ],
    ),
    (
        Title::Ut2004,
        &[
            "System/UT2004.exe",
            "System/UT2004.ini",
            "System/ut2004-bin",
        ],
    ),
    (Title::Ut2003, &["System/UT2003.exe", "System/UT2003.ini"]),
    (Title::Unreal2, &["System/Unreal2.exe"]),
    (Title::Unreal, &["System/Unreal.exe", "System/Unreal.ini"]),
    (Title::Uc1, &["System/XBoxGame.umd"]),
    (Title::Ut3Ps3, &["PS3_GAME/USRDIR/UTGAME/COOKEDPS3"]),
    (Title::Ut3Xbox360, &["UTGame/CookedXenon"]),
    (
        Title::Ut3,
        &["Binaries/UT3.exe", "UTGame/Config/DefaultEngine.ini"],
    ),
    (
        Title::Ut4,
        &[
            "UnrealTournament/UnrealTournament.uproject",
            "UnrealTournament/Content/Paks",
        ],
    ),
];

/// Which game `root` is an install (or extracted disc) of, if any.
pub fn identify_install(root: &Path) -> Option<Title> {
    for (title, markers) in INSTALL_MARKERS {
        if markers.iter().any(|m| root.join(m).exists()) {
            return Some(*title);
        }
    }
    let uproject = std::fs::read_dir(root).ok()?.flatten().any(|e| {
        e.path()
            .extension()
            .is_some_and(|x| x.eq_ignore_ascii_case("uproject"))
    });
    uproject.then_some(Title::Ue5)
}

/// What kind of file this is, from its first and last bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FileKind {
    /// An Unreal package (`.u`, `.utx`, `.ukx`, `.upk`, `.uasset`...).
    Package,
    /// A UMOD container (`.umod`, `.ut4mod`, UC1/PS2 `.umd`).
    Umod,
    /// Unreal II Golem model (`.gem`).
    Golem,
    /// UE4/UE5 `.pak` archive.
    Pak,
    /// UE4/UE5 IoStore container (`.utoc`/`.ucas`).
    IoStore,
    /// Console linear-load stream (`.lin`, Dreamcast `.dat`).
    LinearLoad,
    /// Sega Dreamcast PowerVR texture (`.pvr`).
    Pvr,
    /// CRI `.adx` audio stream (Dreamcast voice lines).
    Adx,
    /// Original Xbox XACT wave bank (.xwb).
    XactWaveBank,
    /// Original Xbox XACT sound bank (.xsb).
    XactSoundBank,
    /// Karma ragdoll XML (`.ka`).
    Karma,
    /// UE1 vertex mesh pair (`_d.3d` / `_a.3d`).
    Vertex3d,
    /// 1995 "Unreal Resource" container (tech-demo `.UNR`).
    UnrealResource,
    /// ActorX skeletal mesh (`.psk`).
    Psk,
    /// ActorX skeletal animation archive (`.psa`).
    Psa,
    Unknown,
}

const UMOD_MAGIC: u32 = 0x9FE3_C5A3;

pub fn sniff_bytes(head: &[u8], tail: &[u8], path: &Path) -> FileKind {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let le32 = |b: &[u8]| -> Option<u32> { Some(u32::from_le_bytes(b.get(..4)?.try_into().ok()?)) };
    if ext == "dat"
        && (le32(head) == Some(UMOD_MAGIC) || le32(head) == Some(crate::package::PACKAGE_FILE_TAG))
    {
        return FileKind::LinearLoad;
    }
    // A UMOD starts with the first embedded file's signature.
    if tail.len() >= 20 && le32(&tail[tail.len() - 20..]) == Some(UMOD_MAGIC) {
        return FileKind::Umod;
    }
    if head.starts_with(b"ACTRHEAD") {
        return FileKind::Psk;
    }
    if head.starts_with(b"ANIMHEAD") {
        return FileKind::Psa;
    }
    if head.starts_with(b"WBND") {
        return FileKind::XactWaveBank;
    }
    if head.starts_with(b"SDBK") {
        return FileKind::XactSoundBank;
    }
    if head.starts_with(b"LGEM") {
        return FileKind::Golem;
    }
    if crate::package::unrealfile::Unrealfile::is_unrealfile(head) {
        return FileKind::Package;
    }
    if crate::assets::ue1::unreal_resource::is_unreal_resource(head) {
        return FileKind::UnrealResource;
    }
    if crate::codecs::texture::pvr::is_pvr(head) {
        return FileKind::Pvr;
    }
    if head.len() >= 4 && head[0] == 0x80 && head[1] == 0x00 && ext == "adx" {
        return FileKind::Adx;
    }
    if let Some(tag) = le32(head) {
        if tag == crate::package::PACKAGE_FILE_TAG
            || tag.swap_bytes() == crate::package::PACKAGE_FILE_TAG
        {
            return FileKind::Package;
        }
    }
    if tail.len() >= 44 {
        let pak = 0x5A6F_12E1u32;
        if (tail.len() - 44..tail.len() - 3).any(|i| le32(&tail[i..]) == Some(pak)) || ext == "pak"
        {
            return FileKind::Pak;
        }
    }
    match ext.as_str() {
        "utoc" | "ucas" => FileKind::IoStore,
        "lin" => FileKind::LinearLoad,
        "pvr" => FileKind::Pvr,
        "adx" => FileKind::Adx,
        "ka" if head.starts_with(b"<?xml") => FileKind::Karma,
        "3d" => FileKind::Vertex3d,
        "psk" | "pskx" => FileKind::Psk,
        "psa" => FileKind::Psa,
        "pak" => FileKind::Pak,
        _ => FileKind::Unknown,
    }
}

/// Read just enough of `path` to tell what it is.
pub fn sniff_file(path: &Path) -> std::io::Result<FileKind> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    let mut head = vec![0u8; 64.min(len as usize)];
    f.read_exact(&mut head)?;
    let tail_len = 4096.min(len);
    f.seek(SeekFrom::Start(len - tail_len))?;
    let mut tail = vec![0u8; tail_len as usize];
    f.read_exact(&mut tail)?;
    Ok(sniff_bytes(&head, &tail, path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::Package;

    #[test]
    fn every_title_has_one_entry_and_all_asset_kinds() {
        for t in CATALOG {
            assert_eq!(CATALOG.iter().filter(|o| o.title == t.title).count(), 1);
            for kind in AssetKind::ALL {
                assert!(
                    t.support.iter().any(|s| s.kind == kind),
                    "{} lacks {:?}",
                    t.id,
                    kind
                );
            }
            assert_eq!(find(t.id).unwrap().title, t.title);
        }
    }

    #[test]
    fn recognizes_all_unreal2_and_uc1_licensees() {
        for (v, licenses, title) in [
            (110, &[1331, 1585, 2481, 2609][..], Title::Unreal2),
            (119, &[28, 29, 30][..], Title::Uc1),
        ] {
            let data = crate::package::fixtures::minimal_compact_package(v, false, "Class", "Hero");
            let mut h = PackageHeader::parse(&mut crate::binary::BinaryReader::new(&data)).unwrap();
            for &lic in licenses {
                h.licensee_version = lic;
                assert_eq!(
                    identify_package(&h, Path::new("Game.u")).first(),
                    Some(&title)
                );
                assert!(info(title).versions.contains(&lic.to_string()));
            }
        }
    }

    #[test]
    fn umod_trailer_precedes_actorx_headers() {
        use crate::archive::umod::{read_umod, tests::build_umod};
        for head in [b"ACTRHEAD", b"ANIMHEAD"] {
            let data = build_umod(&[("Model", head), ("Other", b"other")]);
            assert_eq!(read_umod(&data).unwrap().entries.len(), 2);
            assert_eq!(
                sniff_bytes(&data, &data, Path::new("mod.umod")),
                FileKind::Umod
            );
        }
    }

    #[test]
    fn xbox_support_lists_wave_bank_export() {
        for title in [Title::Uc1, Title::Uc2] {
            let audio = info(title)
                .support
                .iter()
                .find(|s| s.kind == Sounds)
                .unwrap();
            assert_eq!(audio.level, Partial);
            assert!(audio.note.contains("XACT .xwb") && audio.note.contains("export-sound"));
        }
    }

    #[test]
    fn ps2_support_explains_embedded_textures() {
        let textures = info(Title::Ut99Ps2)
            .support
            .iter()
            .find(|s| s.kind == Textures)
            .unwrap();
        assert_eq!(textures.level, Partial);
        assert!(textures.note.contains("P8") && textures.note.contains("common.lin"));
    }

    #[test]
    fn find_accepts_aliases() {
        assert_eq!(find("UT2K4").unwrap().title, Title::Ut2004);
        assert_eq!(find("u2").unwrap().title, Title::Unreal2);
        assert!(find("quake").is_none());
    }

    fn header_of(rel: &str) -> Option<PackageHeader> {
        let path = crate::test_support::test_asset(env!("CARGO_MANIFEST_DIR"), rel)?;
        let data = std::fs::read(&path).unwrap();
        Some(Package::parse(&data).unwrap().header)
    }

    #[test]
    fn identifies_real_samples() {
        let cases = [
            ("HumanFemaleA.ukx", Title::Ut2004),
            ("ue2/PlayerFootSteps.uax", Title::Ut2004),
            ("ue1/UPak.u", Title::Ut99),
            ("ue1/Male1Skins.utx", Title::Unreal),
            ("PD_Hell.un2", Title::Unreal2),
            ("K_Female.ukx", Title::Uc2),
            ("uc1/AdriftML.utx", Title::Uc1),
            ("CH_Krall_Cine.upk", Title::Ut3),
            ("ue5/female_common.uasset", Title::Ue5),
        ];
        for (rel, want) in cases {
            let Some(hdr) = header_of(rel) else {
                eprintln!("skipping: test-assets/{rel} not present");
                return;
            };
            let got = identify_package(&hdr, Path::new(rel));
            assert_eq!(got.first(), Some(&want), "{rel}");
        }
    }

    #[test]
    fn identifies_install_folders() {
        let dir = std::env::temp_dir().join(format!("catalog-install-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("System")).unwrap();
        std::fs::write(dir.join("System/Unreal2.exe"), b"").unwrap();
        assert_eq!(identify_install(&dir), Some(Title::Unreal2));
        std::fs::write(dir.join("System/UnrealTournament.ini"), b"").unwrap();
        assert_eq!(identify_install(&dir), Some(Title::Ut99));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn sniffs_containers() {
        let mut umod = vec![0u8; 8];
        umod.extend_from_slice(&UMOD_MAGIC.to_le_bytes());
        umod.extend_from_slice(&[0u8; 16]);
        assert_eq!(
            sniff_bytes(&umod[..4], &umod, Path::new("x.umod")),
            FileKind::Umod
        );
        assert_eq!(
            sniff_bytes(b"LGEM\x01\0\0\0", b"", Path::new("a.gem")),
            FileKind::Golem
        );
        assert_eq!(
            sniff_bytes(b"\xC1\x83\x2A\x9E", b"", Path::new("a.utx")),
            FileKind::Package
        );
        assert_eq!(
            sniff_bytes(b"\x78\x9c", b"", Path::new("common.lin")),
            FileKind::LinearLoad
        );
    }

    #[test]
    fn catalog_has_no_local_project_paths() {
        let forbidden = [
            "findings.md",
            "Characters for UT2004",
            "Robots for UT3",
            "urPackage-UT2004-Pack",
            "ps2_textures",
            "/home/",
            "/mnt/",
        ];
        for t in CATALOG {
            for q in t.quirks {
                for pat in forbidden {
                    assert!(
                        !q.source.contains(pat),
                        "{} quirk `{}` source `{}` contains `{pat}`",
                        t.id,
                        q.topic,
                        q.source
                    );
                }
            }
            for s in t.support {
                for pat in forbidden {
                    assert!(
                        !s.note.contains(pat),
                        "{} support note `{}` contains `{pat}`",
                        t.id,
                        s.note
                    );
                }
            }
        }
    }
}
