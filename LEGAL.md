# Bring your own game files

Unrealizer is a tool for reading files from games you own. It contains no
game content and none is distributed with it.

This page explains the project's policy. It is not legal advice; if you are
planning something commercial, ask a lawyer.

## What Unrealizer is

- Free software under the GNU GPL, version 3 or later ([LICENSE](LICENSE)).
  The license covers Unrealizer's code only, never game content.
- Original code that reads documented and reverse-engineered file formats,
  in the tradition of UEViewer (UModel) and CUE4Parse.
- No textures, models, sounds, maps, scripts or other files from any game
  are included in releases, and none are downloaded by the tool.
- "Unreal", "Unreal Tournament" and "Unreal Engine" are trademarks of Epic
  Games, Inc. Unrealizer is a community project, not made, endorsed or
  supported by Epic Games or any other publisher.

## What you need

A legitimately obtained copy of each game whose files you open: a retail
disc, Steam, GOG or another store, or a UE5 project you are entitled to use.

## What you may share

- **Recipes** (`*.recipe.json`): they hold only names and paths, so anyone
  without the game gets nothing from them. Share them freely, under any
  license you choose for the recipe text.
- **Your own original work**: models, textures and code you made yourself,
  including work you made in Blender or UE5 *using* converted files as
  reference.
- **Screenshots and renders** for showing off, reviewing or reporting bugs,
  as fan sites and mod communities have always done.

## What you should not share

- **Converted game assets**: the glTF, FBX, PNG, WAV and other files
  Unrealizer writes from game packages are still the publisher's assets.
  Changing the format does not change who owns them. Do not upload them to
  asset stores, model sites, or public repositories, and do not ship them in
  a standalone game.
- **Packages built from them for a different game**, unless that game's
  publisher allows it. Mods that stay inside the same game follow that
  game's own mod rules (its EULA and editor license).
- **Game files in bug reports.** Describe the file (game, path, patch
  version) and attach the `--json` output instead.

Fan projects that move characters between games of the same series exist
because publishers have often tolerated them. That tolerance is the
publisher's choice and can change; check the current EULA for the games
involved before releasing such a mod.

## Contributing

- Do not commit game files to this repository.
- Tests that need real game files should skip cleanly when the files are
  not present, so anyone can build and test without owning every game.
- Format knowledge from other open projects is welcome with credit; copying
  their code must respect their license (UEViewer is MIT, CUE4Parse is
  GPL-3.0, SurrealEngine is zlib).

## Before the repository goes public

The repository is private today and keeps real game samples for testing.
These must be done before it is made public or a release is published:

1. **Remove game files from the repository and its history.** `test-assets/`
   holds 46 tracked files (about 61 MB) copied from the games. Deleting
   them in a commit is not enough, because they stay in git history: rewrite
   history (for example with `git filter-repo --path test-assets
   --invert-paths`) or publish from a fresh repository, and keep the samples
   in a local folder that tests read through an environment variable.
2. **Make real-sample tests skip when that folder is absent.** Today they
   fail instead (for example `crates/unrealizer-core/tests/mixer_real.rs`).
3. **Keep converted files out of git.** As of 2026-12-01 no converted
   asset (glTF, bin, TGA, WAV, uasset) is tracked outside `test-assets/`;
   `.gitignore` already excludes stage outputs. Screenshots of renders, like
   `docs/viewer/*.png`, are fine.
