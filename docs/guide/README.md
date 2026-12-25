# Unrealizer user guide

> **Still in testing.** No feature in Unrealizer is confirmed perfect yet. Check what you convert before you share it, and please [report problems](https://github.com/urpackage-org/Unrealizer/issues).

This guide teaches Unrealizer v0.3.36 from the start. You don't need any modding experience. Each page walks through one part of the program step by step, with a screenshot of what you should see.

Unrealizer opens the game files of Unreal games (Unreal, UT99, UT2004, Unreal Championship, Unreal II, UT3, UT4 and Unreal Engine 5 games) and lets you look at their characters, weapons, maps, textures and sounds, save them in formats other programs use, mix parts into new characters and weapons, build maps, render pictures, 3D print figures and write UnrealScript mods.

## If you are new, read these in order

1. [Install Unrealizer](install.md) on Windows or Linux.
2. [Unreal files explained](basics.md): what a package, mesh, skin and the other words in this guide mean.
3. [Your first 10 minutes](first-steps.md): open a character, look at it, and save it for Blender.
4. [The viewer](viewer.md): every panel, button and mouse control in the main window.

## Making things

| Page | What you'll learn |
|---|---|
| [Character Builder](character-builder.md) | Take a head from one character and arms from another, then save or install the result |
| [Weapon Builder](weapon-builder.md) | Combine barrels, bodies and stocks from different weapons and give them any projectile |
| [Photo Mode](photo-mode.md) | Pose, light and render a showcase picture |
| [Movie Mode](../movie.md) | Play map Matinee cutscenes, keyframe shots and export video |
| [Port to UT2004](../ut2004-porting.md) | Port characters from UE1-UE5 into calibrated UT2004 builds |
| [3D printing](3d-print.md) | Turn a character or weapon into a file for your 3D printer |
| [Map Builder](map-builder.md) | Lay out a playable UT99 or UT2004 map without learning UnrealEd first |
| [UnrealScript editor](unrealscript.md) | Read the game's code, start a mod from a template and compile it |
| [Recipes](recipes.md) | Share a mix as a small file that holds no game content |
| [Moving to Unreal Editor](unreal-editor.md) | Take a model to Unreal Engine 5 or a map to UnrealEd, and which editor feature matches each Unrealizer tool |

## Reference

| Page | Use it when |
|---|---|
| [Keyboard shortcuts and action search](shortcuts.md) | You want to work faster, or can't find a command (press Ctrl+K) |
| [Command line](command-line.md) | You want to convert many files, script a job, or use every option |
| [Blender add-on](blender.md) | You want to import game files straight into Blender |
| [Games and what works](games.md) | You want to know what converts for your game, including UE4/UE5 `.pak` files, AES keys and `.usmap` files |
| [Missing packages](missing-packages.md) | A model has no textures or a map has grey surfaces |
| [Troubleshooting](troubleshooting.md) | Something won't open, looks wrong, or the window won't start |
| [For contributors](contributing.md) | You want to build from source, run the tests, or cut a release |

## One rule before you start

Unrealizer ships no game content. You point it at games you own. Share what you make from scratch and share [recipes](recipes.md), but don't post converted models, textures, sounds or maps from the games: they still belong to the publisher in any format. [LEGAL.md](../../LEGAL.md) has the details.
