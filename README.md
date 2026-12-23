<p align="center">
  <img src="docs/assets/unrealizer-banner.svg" alt="Unrealizer by urPackage — Classic Unreal Engine Converter, 3D Viewer, and Character &amp; Weapon Mixer" width="100%">
</p>

<p align="center">
  <a href="https://github.com/urpackage-org/Unrealizer/releases"><img src="https://img.shields.io/badge/release-v0.3.34-FFB61C?style=for-the-badge&amp;labelColor=090808" alt="Release v0.3.34"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-GPL--3.0-FFB61C?style=for-the-badge&amp;labelColor=090808" alt="GPL-3.0 License"></a>
  <a href="docs/games.md"><img src="https://img.shields.io/badge/engines-UE1%20%C2%B7%20UE2%20%C2%B7%20UE3%20%C2%B7%20UE4%20%C2%B7%20UE5%20%2B%20Consoles-22120C?style=for-the-badge&amp;labelColor=090808&amp;color=FFB61C" alt="Engines UE1 UE2 UE3 UE4 UE5 + Consoles"></a>
  <a href="https://github.com/urpackage-org/Unrealizer/releases"><img src="https://img.shields.io/badge/platforms-Windows%20%C2%B7%20Linux-22120C?style=for-the-badge&amp;labelColor=090808&amp;color=969CA6" alt="Windows and Linux"></a>
</p>

<p align="center">
  <a href="https://www.nexusmods.com/profile/urPackage"><img src="https://img.shields.io/badge/Nexus%20Mods-urPackage-FFB61C?style=flat-square&amp;labelColor=19100B" alt="Nexus Mods"></a>
  <a href="https://www.moddb.com/members/urpackage"><img src="https://img.shields.io/badge/ModDB-urPackage-FFB61C?style=flat-square&amp;labelColor=19100B" alt="ModDB"></a>
  <a href="https://gamebanana.com/members/808304"><img src="https://img.shields.io/badge/GameBanana-urPackage-FFB61C?style=flat-square&amp;labelColor=19100B" alt="GameBanana"></a>
  <a href="https://www.youtube.com/@urPackage"><img src="https://img.shields.io/badge/YouTube-%40urPackage-FFB61C?style=flat-square&amp;labelColor=19100B" alt="YouTube"></a>
  <a href="https://steamcommunity.com/id/urpackage"><img src="https://img.shields.io/badge/Steam-urPackage-FFB61C?style=flat-square&amp;labelColor=19100B" alt="Steam"></a>
  <a href="https://dev.epicgames.com/community/profile/2zz21/jfishh"><img src="https://img.shields.io/badge/Epic%20Dev-jfishh-FFB61C?style=flat-square&amp;labelColor=19100B" alt="Epic Developer Community"></a>
  <a href="https://discord.gg/uz86aNuJX6"><img src="https://img.shields.io/badge/Discord-urPackage-FFB61C?style=flat-square&amp;logo=discord&amp;logoColor=FFB61C&amp;labelColor=19100B" alt="urPackage Discord"></a>
  <a href="https://x.com/urPackage"><img src="https://img.shields.io/badge/X-%40urPackage-FFB61C?style=flat-square&amp;labelColor=19100B" alt="X"></a>
  <a href="https://bsky.app/profile/urpackage.bsky.social"><img src="https://img.shields.io/badge/Bluesky-urpackage.bsky.social-FFB61C?style=flat-square&amp;labelColor=19100B" alt="Bluesky"></a>
  <a href="https://urpackage.net/"><img src="https://img.shields.io/badge/Mod%20Hub-urpackage.net-FFDE80?style=flat-square&amp;labelColor=19100B" alt="Mod Hub"></a>
</p>

<p align="center">
  <a href="https://urpackage.net/support.html"><img src="https://img.shields.io/badge/Support-urPackage-FFB61C?style=for-the-badge&amp;labelColor=FFB61C&amp;color=19100B" alt="Support urPackage"></a>
  <br><sub>Unrealizer is free and stays free. Support is voluntary.</sub>
</p>

## What Unrealizer does

Open-source asset converter, 3D viewer, and mixer for classic and modern Unreal Engine games. Point it at game folders you own ([LEGAL.md](LEGAL.md)).

> **Still in testing.** No feature is confirmed perfect yet. Unrealizer reads formats that Epic never documented, and every game bends them a little. Check what you convert before you share or ship it, and please [report problems](https://github.com/urpackage-org/Unrealizer/issues). [Feature status](#feature-status) says how far each part has been tested.

What it does:

- **Convert and export:** Characters, weapons, maps, static meshes, textures, and sounds to glTF 2.0, FBX, PNG, WAV, 3D-printable STL/3MF, or UT2004 `.usx` packages.
- **3D viewer and material editor:** Browse packages and `.pak`/`.utoc` archives, inspect skeletons and animations, swap textures and shaders per slot, and export edited models to glTF.
- **Character and Weapon Mixer:** Combine heads, limbs, weapon parts, and projectiles across Unreal games, and save shareable `.recipe.json` files that store only package paths and part picks (`unrealizer recipe check`) with no copyrighted game data.
- **Map Builder, Photo Mode, and UnrealScript:** Lay out `.t3d` and glTF arenas, render showcase PNGs, and inspect or compile `.uc` scripts.

New here? The [user guide](docs/guide/README.md) walks through everything step by step, with screenshots, starting from install. For a short version, read the [quick start](docs/quick-start.md); for answers to specific questions, the [wiki](docs/wiki/README.md).

### A note on AI

AI was used to help build Unrealizer and write the code. I designed what the program does, and I plan to keep maintaining it.

Starting in v0.3.13, you can plug Unrealizer into an AI assistant if you want, or ignore AI completely and just run the 3D viewer and commands yourself. Everything runs locally either way, and you can turn off the live viewer bridge with `--no-bridge`.

**Watch & Download:** [YouTube Walkthrough (3:17)](https://youtu.be/OVXuEYosCtg) · [GitHub Releases](https://github.com/urpackage-org/Unrealizer/releases/tag/v0.3.34) · [Nexus Mods](https://www.nexusmods.com/unrealtournament2004/mods/2516) · [ModDB](https://www.moddb.com/games/unreal-tournament-2004/downloads/unrealizer-v010) · [GameBanana](https://gamebanana.com/tools/25223) · [urPackage Mod Hub](https://urpackage.net/)

---

## Interface & 3D viewer

<table>
  <tr>
    <td width="50%" valign="top">
      <a href="docs/viewer/content-tree.png"><img src="docs/viewer/content-tree.png" alt="Unrealizer 3D Viewer and Content Browser showing MercFemaleB with skeleton overlay" width="100%"></a>
      <br><strong>3D Asset Browser &amp; Skeleton Inspector</strong><br>
      <sub>Scan installs and inspect meshes, animations, bones, and materials side by side.</sub>
    </td>
    <td width="50%" valign="top">
      <a href="docs/viewer/character-builder.png"><img src="docs/viewer/character-builder.png" alt="Corrupt Merc preset mixing UT2004 MercMaleA with UT3 Welding Robot parts" width="100%"></a>
      <br><strong>Character Part Mixer</strong><br>
      <sub>Mix heads, torsos, arms, hands, legs, and feet across packages, then export glTF or recipes (<a href="docs/character-mixer.md">guide</a>).</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <a href="docs/viewer/weapon-builder.png"><img src="docs/viewer/weapon-builder.png" alt="Eightball Minigun preset combining UT99, UT2004 and UT3 weapon parts" width="100%"></a>
      <br><strong>Weapon &amp; Projectile Mixer</strong><br>
      <sub>Swap bodies, barrels, stocks, and grips, attach custom projectiles, and tune fire modes (<a href="docs/weapon-mixer.md">guide</a>).</sub>
    </td>
    <td width="50%" valign="top">
      <a href="docs/viewer/map-builder.png"><img src="docs/viewer/map-builder.png" alt="Unrealizer Map Builder carving BSP rooms and placing lights and pickups" width="100%"></a>
      <br><strong>Map Builder</strong><br>
      <sub>Carve rooms, drop in meshes from any classic game, place lights and starts, and export `.t3d` + glTF (<a href="docs/map-builder.md">guide</a>).</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <a href="docs/viewer/photo-mode.png"><img src="docs/viewer/photo-mode.png" alt="Unrealizer Photo Mode rendering Corrupt Merc with Studio lighting, shadows and ambient occlusion" width="100%"></a>
      <br><strong>Showcase Photo Mode</strong><br>
      <sub>Showcase PNGs from the viewer or CLI, with shadows, ambient occlusion, normal maps and metal/roughness shading in Studio, Neon and other styles (<a href="docs/viewer/photo-mode.md">guide</a>).</sub>
    </td>
    <td width="50%" valign="top">
      <a href="docs/viewer/unrealscript.png"><img src="docs/viewer/unrealscript.png" alt="Unrealizer UnrealScript workspace showing class tree and syntax-highlighted editor" width="100%"></a>
      <br><strong>UnrealScript Workspace</strong><br>
      <sub>Browse extracted classes, trace inheritance, and compile mutators through `ucc make` (<a href="docs/unrealscript.md">guide</a>).</sub>
    </td>
  </tr>
</table>

---

## Cross-engine character and weapon mixes

These 12 mixes combine parts from UT99, UT2004, and UT3 using shareable `.recipe.json` files. Open the [example recipe gallery](docs/recipes/examples/index.html) or post your own mixes on [GitHub Discussions](https://github.com/urpackage-org/Unrealizer/discussions).

### Characters (6)

<table>
  <tr>
    <td width="50%" valign="top">
      <a href="docs/showcases/characters/necris-valkyrie.png"><img src="docs/showcases/characters/necris-valkyrie.png" alt="Necris Valkyrie combining UT3 IronGuard helmet and arms, UT3 RTeam torso, and UT2004 EgyptFemale legs" width="100%"></a>
      <br><strong>Necris Valkyrie (UT2004 + UT3)</strong><br>
      <sub><a href="docs/recipes/examples/necris-valkyrie.recipe.json">necris-valkyrie.recipe.json</a></sub>
    </td>
    <td width="50%" valign="top">
      <a href="docs/showcases/characters/iron-commander.png"><img src="docs/showcases/characters/iron-commander.png" alt="Iron Commander combining UT3 RTeam head and chestplate, UT3 IronGuard arms, and UT2004 EgyptMale boots" width="100%"></a>
      <br><strong>Iron Commander (UT2004 + UT3)</strong><br>
      <sub><a href="docs/recipes/examples/iron-commander.recipe.json">iron-commander.recipe.json</a></sub>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <a href="docs/showcases/characters/gold-corrupt-merc.png"><img src="docs/showcases/characters/gold-corrupt-merc.png" alt="Gold Corrupt Merc combining UT3 Corrupt head, UT2004 JuggFemale chest armor, UT3 RTeam arms, and UT2004 MercMale legs" width="100%"></a>
      <br><strong>Gold Corrupt Merc (UT2004 + UT3)</strong><br>
      <sub><a href="docs/recipes/examples/gold-corrupt-merc.recipe.json">gold-corrupt-merc.recipe.json</a></sub>
    </td>
    <td width="50%" valign="top">
      <a href="docs/showcases/characters/cyber-merc-guard.png"><img src="docs/showcases/characters/cyber-merc-guard.png" alt="Cyber Merc Guard combining UT3 IronGuard helmet, UT3 Necris chestplate, UT3 RTeam arms, and UT2004 NightMale boots" width="100%"></a>
      <br><strong>Cyber Merc Guard (UT2004 + UT3)</strong><br>
      <sub><a href="docs/recipes/examples/cyber-merc-guard.recipe.json">cyber-merc-guard.recipe.json</a></sub>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <a href="docs/showcases/characters/heavy-welder-bot.png"><img src="docs/showcases/characters/heavy-welder-bot.png" alt="Heavy Welder Bot combining UT3 RTeam helmet, UT3 Welding Robot torso, UT3 Corrupt arms, and UT2004 MercMale legs" width="100%"></a>
      <br><strong>Heavy Welder Bot (UT2004 + UT3)</strong><br>
      <sub><a href="docs/recipes/examples/heavy-welder-bot.recipe.json">heavy-welder-bot.recipe.json</a></sub>
    </td>
    <td width="50%" valign="top">
      <a href="docs/showcases/characters/krall-bio-mercenary.png"><img src="docs/showcases/characters/krall-bio-mercenary.png" alt="Krall Bio Mercenary combining UT3 Krall head, UT2004 JuggFemale torso, UT3 Necris arms, and UT2004 AlienMale legs" width="100%"></a>
      <br><strong>Krall Bio Mercenary (UT2004 + UT3)</strong><br>
      <sub><a href="docs/recipes/examples/krall-bio-mercenary.recipe.json">krall-bio-mercenary.recipe.json</a></sub>
    </td>
  </tr>
</table>

### Lego-style part breakdowns

Character mixes snap heads, torsos, arms, and legs from separate games onto one skeleton, like Lego pieces on a minifigure.

<p>
  <a href="docs/showcases/characters/lego-breakdown-necris-valkyrie.png"><img src="docs/showcases/characters/lego-breakdown-necris-valkyrie.png" alt="Lego-style part breakdown for Necris Valkyrie showing UT3 helmet, UT3 torso, UT3 arms, and UT2004 legs assembled" width="100%"></a>
</p>
<p>
  <a href="docs/showcases/characters/lego-breakdown-iron-commander.png"><img src="docs/showcases/characters/lego-breakdown-iron-commander.png" alt="Lego-style part breakdown for Iron Commander showing UT3 head, UT3 torso, UT3 arms, and UT2004 legs assembled" width="100%"></a>
</p>
<p>
  <a href="docs/showcases/characters/lego-breakdown-krall-bio-mercenary.png"><img src="docs/showcases/characters/lego-breakdown-krall-bio-mercenary.png" alt="Lego-style part breakdown for Krall Bio Mercenary showing UT3 Krall head, UT2004 torso, UT3 arms, and UT2004 legs assembled" width="100%"></a>
</p>

### Weapons (6)

<table>
  <tr>
    <td width="50%" valign="top">
      <a href="docs/showcases/weapons/tri-era-sniper.png"><img src="docs/showcases/weapons/tri-era-sniper.png" alt="Tri-Era Sniper Rifle combining UT3 Sniper receiver, UT2004 Sniper barrel, and UT99 Sniper stock" width="100%"></a>
      <br><strong>Tri-Era Sniper Rifle (UT99 + UT2004 + UT3)</strong><br>
      <sub><a href="docs/recipes/examples/tri-era-sniper.recipe.json">tri-era-sniper.recipe.json</a></sub>
    </td>
    <td width="50%" valign="top">
      <a href="docs/showcases/weapons/stinger-rotary-minigun.png"><img src="docs/showcases/weapons/stinger-rotary-minigun.png" alt="Stinger Rotary Minigun combining UT3 Stinger body, UT2004 Minigun barrel, and UT99 Shock Rifle stock" width="100%"></a>
      <br><strong>Stinger Rotary Minigun (UT99 + UT2004 + UT3)</strong><br>
      <sub><a href="docs/recipes/examples/stinger-rotary-minigun.recipe.json">stinger-rotary-minigun.recipe.json</a></sub>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <a href="docs/showcases/weapons/crimson-rocket-cannon.png"><img src="docs/showcases/weapons/crimson-rocket-cannon.png" alt="Crimson Rocket Cannon combining UT3 Rocket Launcher frame, UT2004 tri-barrel Minigun assembly, and UT99 Minigun rear grip" width="100%"></a>
      <br><strong>Crimson Rocket Cannon (UT99 + UT2004 + UT3)</strong><br>
      <sub><a href="docs/recipes/examples/crimson-rocket-cannon.recipe.json">crimson-rocket-cannon.recipe.json</a></sub>
    </td>
    <td width="50%" valign="top">
      <a href="docs/showcases/weapons/plasma-rail-lance.png"><img src="docs/showcases/weapons/plasma-rail-lance.png" alt="Plasma Rail Lance combining UT3 Link Gun receiver, UT2004 Translauncher emitter prongs, and UT99 Impact Hammer rear stock" width="100%"></a>
      <br><strong>Plasma Rail Lance (UT99 + UT2004 + UT3)</strong><br>
      <sub><a href="docs/recipes/examples/plasma-rail-lance.recipe.json">plasma-rail-lance.recipe.json</a></sub>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <a href="docs/showcases/weapons/lightning-sniper-carbine.png"><img src="docs/showcases/weapons/lightning-sniper-carbine.png" alt="Lightning Sniper Carbine combining UT99 Sniper receiver, UT2004 Lightning Gun barrel, and UT3 Sniper stock" width="100%"></a>
      <br><strong>Lightning Sniper Carbine (UT99 + UT2004 + UT3)</strong><br>
      <sub><a href="docs/recipes/examples/lightning-sniper-carbine.recipe.json">lightning-sniper-carbine.recipe.json</a></sub>
    </td>
    <td width="50%" valign="top">
      <a href="docs/showcases/weapons/tactical-assault-shock.png"><img src="docs/showcases/weapons/tactical-assault-shock.png" alt="Tactical Assault Shock combining UT2004 Assault Rifle drum receiver, UT3 Shock Rifle barrel, and UT99 Shock Rifle stock" width="100%"></a>
      <br><strong>Tactical Assault Shock (UT99 + UT2004 + UT3)</strong><br>
      <sub><a href="docs/recipes/examples/tactical-assault-shock.recipe.json">tactical-assault-shock.recipe.json</a></sub>
    </td>
  </tr>
</table>

---

## Supported games & consoles

Run `unrealizer support` (or read [docs/games.md](docs/games.md)) for the full per-game breakdown.

| Era | Titles & Console Editions | Highlights |
|---|---|---|
| **UE1** | Unreal Gold, UT99 PC, UT99 PS2 (`.umd`, `.lin`, AICA audio), UT99 Dreamcast (`.u`, `.unr`, `.utx`, `.pvr`, `.adx`, `.dat`), pre-release packages, in testing (pre-tag `Unrealfile` packages `v23`–`v30`: meshes and textures; `v35` to `v42`, `v54`–`v55`, aligned `.3d`) | Vertex & LOD meshes (including loose `*_d.3d`/`*_a.3d` pairs), BSP maps, textures, sounds/music, `.umod`/`.umd` unpacking |
| **UE2** | Unreal Championship 1 (`v119/29`), UT2003, UT2004, Unreal II (`.un2`, Golem `.gem`), Unreal Championship 2 (Xbox, default character and prop skins, cooked map BSP in v150–151 licensee 1), pre-release packages, in testing (UE1-layout `v69`–`v94`, UE2 `v100`–`v194`) | Rigged characters & animations, loose ActorX `.psk`/`.psa` import, static meshes (glTF / FBX), maps (terrain, movers, lights), mixer, `.usx` export |
| **UE3** | Unreal Tournament 3 PC, UT3 PS3 (big-endian `.xxx`, zlib, RSX textures, `.msf` audio), UT3 Xbox 360 (big-endian `.xxx`, LZX, tiled textures, `.xma` audio), other UE3 PC and Xbox 360 packages, in testing (`v373`+, `FSoftVertex3`, double-tag streams) | Skeletal meshes, animations, static meshes + collision hulls, BSP/terrain maps, audio, `--to ut2004` |
| **UE4 / UE5** | Status: **UE4.0–4.27 supported**, UE5 cooked content readable | `.pak` v1–v11 & IoStore (`.utoc`/`.ucas`) browsing, AES & `.usmap` support, UT4 auto-detection, static & skeletal meshes, animations (including inline ACL), PBR materials & batch textures, `.umap` scenes + lights (including World Partition cells), Blender & 3D-print ready ([docs/ue4-ue5.md](docs/ue4-ue5.md)) |

## Extra tools included

- **Customizable 3D viewer & quick asset inspector:** Switch between 5 UI themes (`Slate`, `Light`, `Warm Paper`, `High Contrast`, `Unreal Dark`), 7 viewport backdrops + custom color picker, studio lighting presets, brightness slider, and Clay shading mode; export the live 3D scene (with custom textures, tints, blend tweaks, and active pose) to glTF (`Ctrl+E`); double-click or drop `.recipe.json` files to build mixes immediately; right-click any package, mesh, texture, or sound for **Quick export**; or double-click images, audio, UnrealScript, and text right inside the browser.

- **Movie mode** *(new, still in testing)*: film a map's own cutscenes, turntables, or a two-fighter action scene to video ([docs/movie.md](docs/movie.md)).
- **Mixer in the viewer:** 12 built-in presets, per-part nudges, recipe load/save/copy, and UE4/UE5 weapons as donors.
- **Unreal II Golem agents** — `unrealizer golem-agent ArmorAnimsAgent.gem --source-out Armor.gal` summarizes local scripts and saves the original GAL bytes. Embedded agents such as `Aida.gem` work too. Add `--json` for source, the four script tables, resolved binary `actions` and an ordered `gal_actions` index with source lines. For UT2004 ports, `--golem-bake --golem-rules-uc --compile` builds the character and [shared animation mutator](runtime/U2AnimRuntime/README.md). The index preserves alternative branches. Runtime conditions and imported clip files are left to the caller.
- **UT2004 character porting & verification:** *(still in testing, not perfect yet)* `unrealizer port-ut2004` ports characters from UE1–UE5 (UT99, UC1, UC2, Unreal II, UT3, UE4, and UE5) into calibrated UT2004 build sources, with `--precision` / `--retarget-mode auto|rebind|preserve` (auto-enabled for UE4/UE5 `.uasset`), optional `--export-glb` visual proof, `--compile` via `ucc make`, automatic `FMeshMaterial.TextureIndex` patching, and `unrealizer verify-ut2004` binary auditing — [docs/ut2004-porting.md](docs/ut2004-porting.md).
- **Weight transfer** *(new, still in testing)*: `unrealizer transfer-weights` copies skin weights from one `.psk` onto another mesh and fills armpits, legs and loose clothing smoothly ([docs/weight-transfer.md](docs/weight-transfer.md)).
- **UT2004 installs:** mixed characters and weapons install with meshes and `.psa` animations. The viewer or `mix --install ... --compile` builds them with `ucc make`. Back up your game folder before you install ports or mixes.

- **Blender add-on:** Imports packages directly into Blender with skeletons, animations, and textures ([blender/](blender/README.md)).
- **3D printing:** `unrealizer print` builds watertight STL, 3MF, and OBJ meshes ready for slicers ([docs/3d-printing.md](docs/3d-printing.md)).
- **Batch export:** `unrealizer batch` converts an entire install or mod folder and generates `batch-report.json` ([docs/batch.md](docs/batch.md)).
- **Built-in MCP server & live viewer bridge:** `unrealizer mcp` (easy config via `unrealizer mcp setup` or `Help -> AI Assistant Setup...`) exposes 35 tools for scanning, conversion, mathematical UT2004 character porting and verification, character & weapon mixing, map building, 3D printing, inline PNG previews, and live 3D viewer control (open packages or `.recipe.json` mixes, camera, materials, animations, screenshots, and glTF export) to Claude, Cursor, VS Code, Gemini, and other MCP clients ([docs/mcp.md](docs/mcp.md)).
- **Large test sweeps:** `scripts/sweep.py` runs batch conversion, renders, and script extraction over whole official game installs and writes a pass/fail report with contact sheets ([docs/sweep.md](docs/sweep.md)).
- **Shareable recipes gallery:** `unrealizer recipe check` and `unrealizer recipe gallery` validate mixes and build a static gallery page ([docs/recipes/](docs/recipes/README.md), [built-in examples](docs/recipes/examples/index.html)).
- **Update check:** the viewer asks GitHub for a newer release when it starts. Turn it off with **Help > Check for updates on startup**.
- **Bug reporter, logs & update checker:** **Help > Report a Problem…** copies a pre-filled GitHub issue report with local paths redacted and an optional asset header snapshot, alongside rolling 5-session logs and a background release update check.

---

## Feature status

Everything is still in testing. On 2026-12-17 we ran 13 official game installs through it: 17,270 of 17,448 packages opened, and 99% of about 257,000 assets converted, 6% of them with warnings. That was just before v0.3.33. [Full results and known problems](docs/test-results.md).

| Feature | Status | Tested so far |
| --- | --- | --- |
| Converting characters, weapons, textures and sounds (UE1-UE3) | In testing | 12 game installs. No mesh or texture failed; 1,968 Unreal Championship sounds did. |
| Maps and static meshes (UE1-UE3) | In testing | 1,041 of 1,042 maps converted, most with warnings. All 45,547 static meshes converted, a quarter with warnings. |
| UE4 / UE5 games | In testing | All 13,354 UT4 packages opened. No official UE5 game tested. Many UE4/UE5 games change the format, so some won't read. |
| Pre-release package versions | New, in testing | Only a few package versions per engine; see [docs/games.md](docs/games.md). |
| 3D viewer and Photo mode | In testing | Automated UI tests and regular use. `unrealizer render` draws many static meshes white. |
| Character and weapon mixer | In testing | The showcase mixes are rebuilt and checked each release. Other combinations can come out wrong. |
| UT2004 installs (`mix --install`) | In testing | Automated checks, plus in-game checks on some characters and weapons. |
| UT2004 character porting | New, in testing | UT99, UC1, UC2, Unreal II and UT3 characters, checked by automated measurements; some also checked in game. Not perfect yet. |
| Movie mode | New, in testing | A few sample scenes. |
| Weight transfer (`transfer-weights`) | New, in testing | Epic's PS2 UT99 characters, scored against Epic's own weights. |
| Map builder, UnrealScript, 3D printing, batch, Blender add-on, MCP server | In testing | Automated tests on sample files. Splitting a 3D print can hang on a tiny broken mesh. |

## Roadmap

[ROADMAP.md](ROADMAP.md) lists what's being worked on now, next and later. Vote for what you want by upvoting it in [Discussions > Ideas](https://github.com/urpackage-org/Unrealizer/discussions/categories/ideas?discussions_q=category%3AIdeas+sort%3Atop).

## Contributing

Bug fixes, interface polish and docs are welcome. [CONTRIBUTING.md](CONTRIBUTING.md) says what we take during the feature freeze, how to build and test without any game files, and the ground rules. Using an AI coding agent? Point it at [AGENTS.md](AGENTS.md).

## Install

Prebuilt downloads are on the [Releases](https://github.com/urpackage-org/Unrealizer/releases) page:

- **Windows:** Run `unrealizer-<version>-windows-x86_64-setup.exe`. It installs per user without an admin prompt, adds `unrealizer` to PATH, and creates a Start menu shortcut for the viewer. A standalone `.zip` is available alongside it.
- **Linux:** Unpack `unrealizer-<version>-linux-x86_64.tar.gz` and run `./install.sh` (installs to `~/.local/bin`; `./install.sh --uninstall` removes it).

Every download includes `LICENSE`, `LEGAL.md`, `CREDITS.md`, `THIRD-PARTY-LICENSES.txt`, and `BRING-YOUR-OWN-GAME-FILES.txt`. Building and cutting releases: [docs/releasing.md](docs/releasing.md).

## First steps

```
unrealizer scan <any game file or folder>   # detect the game, list contents, and print the convert command
unrealizer convert <file> --asset <Name>    # convert character, weapon, static mesh, or map to glTF
unrealizer support                          # list supported games; `support ut2004` shows per-game notes
```

## Commands

```
cargo test --workspace
cargo run -p unrealizer-cli -- info <package>
cargo run -p unrealizer-cli -- list <package>
cargo run -p unrealizer-cli -- export-texture <package> [object] -o out.png
cargo run -p unrealizer-cli -- export-sound <package> [--all] [--wav] -o out-dir/
cargo run -p unrealizer-cli -- export-sound <wave-bank.xwb> --all -o wavs/  # Xbox XACT (UC1/UC2)
cargo run -p unrealizer-cli -- convert <ukx> --to gltf --asset <Mesh> --skins <utx> -o out-dir/
cargo run -p unrealizer-cli -- convert <upk> --to ut2004 --asset <StaticMesh> -o out-dir/
cargo run -p unrealizer-cli -- export <pkg> -o out.gltf
cargo run -p unrealizer-cli -- export-mesh <pkg> -o out.gltf   # or .fbx
cargo run -p unrealizer-cli -- convert <pkg> --to fbx --asset <Mesh> -o out-dir/   # binary FBX 7.4 in Unreal centimetres
cargo run -p unrealizer-cli -- unpack <file.umod|file.umd|dir> -o files/
cargo run --release -p unrealizer-cli -- batch <install-or-mod-dir> -o out-dir/ [--check]
cargo run --release -p unrealizer-viewer -- [folder|package|.gltf]
cargo run --release -p unrealizer-cli -- render <asset> --style neon --title "Name" -o shot.png
python3 -m unittest discover blender/tests
cargo run -p unrealizer-cli -- mix <recipe.json> -o out-dir/
cargo run -p unrealizer-cli -- weapon-info <pkg> [--class <C>|--asset <Mesh>]
cargo run -p unrealizer-cli -- print <pkg|.gltf|recipe.json> [--anim A --frame N] [--height 120] [--base round] -o out.3mf
cargo run -p unrealizer-cli -- build-map <map.json> -o out-dir/ [--game ut99|ut2004]
cargo run -p unrealizer-cli -- games [<install-or-project-dir>...]
cargo run -p unrealizer-cli -- recipe check <x.recipe.json>...
cargo run -p unrealizer-cli -- recipe gallery <dir> -o <dir>/index.html
cargo run -p unrealizer-cli -- port-ut2004 <pkg|.gem|.upk|.umd|.uasset> [--from ue1..ue5] [--precision] [--retarget-mode auto|rebind|preserve] [--asset A] [--skins S] [--anim-pkg P] [--export-glb out.glb] [--keep-source-grip] [--compile] -o out-dir/
cargo run -p unrealizer-cli -- port-ut2004 <character.gem> --from unreal2 --golem-bake [--golem-donor-agent MercFem] [--golem-rules-uc] -o out-dir/
cargo run -p unrealizer-cli -- verify-ut2004 <built.ukx|built.u> [--mesh M] [--upl U] [--strict]
cargo run -p unrealizer-cli -- mcp setup
cargo run -p unrealizer-cli -- mcp --output-dir ./mcp-out
```

To run optional tests that read real game packages, set `UNREALIZER_TEST_ASSETS` to your local sample directory before `cargo test --workspace`.
`scripts/test-all` runs every check in one go and reports what changed since the last run ([testing guide](docs/testing.md)). Speed work and how to measure it: [docs/performance.md](docs/performance.md). To batch-test across game installs, run `python3 scripts/sweep.py` ([sweep guide](docs/sweep.md)).

---

## urPackage™ links

More Unreal Engine character packs, trailers, and WIPs from **urPackage**:

- **Discord:** [discord.gg/uz86aNuJX6](https://discord.gg/uz86aNuJX6) · Unrealizer help and ideas live in **#unrealizer-help** and **#unrealizer-ideas**, news in **#unrealizer-news**. Bugs still go to [Issues](https://github.com/urpackage-org/Unrealizer/issues).
- **ModDB:** [moddb.com/members/urpackage](https://www.moddb.com/members/urpackage)
- **Nexus Mods:** [nexusmods.com/profile/urPackage](https://www.nexusmods.com/profile/urPackage)
- **GameBanana:** [gamebanana.com/members/808304](https://gamebanana.com/members/808304)
- **YouTube:** [@urPackage](https://www.youtube.com/@urPackage)
- **Steam:** [steamcommunity.com/id/urpackage](https://steamcommunity.com/id/urpackage)
- **Epic Developer Community:** [dev.epicgames.com/community/profile/2zz21/jfishh](https://dev.epicgames.com/community/profile/2zz21/jfishh)
- **Epic Forums (Unrealizer):** [forums.unrealengine.com](https://forums.unrealengine.com/t/unrealizer-free-open-source-tool-to-bring-classic-ut-assets-into-ue5-as-gltf/2879313)
- **GitHub & Mod Hub:** [github.com/urpackage](https://github.com/urpackage) · [urpackage.net](https://urpackage.net/)
- **Bugs in a character pack (not Unrealizer):** [known issues](https://urpackage.net/known-issues.html) · [report a bug](https://github.com/urpackage-org/mod-packs-issues/issues/new/choose)

urPackage is made by Jared Fisher (jf1shh). Contact: [urpackage@gmail.com](mailto:urpackage@gmail.com).

## Credits

Unrealizer's format readers draw on UE Viewer (UModel), SurrealEngine,
CUE4Parse, FModel, repak, OldUnreal, the Unreal Wiki and others. Full list,
with licenses: [CREDITS.md](CREDITS.md).

## License

Copyright (C) 2026 Jared Fisher and Unrealizer contributors.

Unrealizer is free software under the [GNU General Public License v3.0 or later](LICENSE).
Source files carry an `SPDX-License-Identifier` header, and release downloads include
`THIRD-PARTY-LICENSES.txt` for the open source crates compiled into the binaries.
It ships no game assets: supply files from games you own.

urPackage™ and the “up” badge are trademarks of Jared Fisher. Third-party trademarks are covered in [LEGAL.md](LEGAL.md).
