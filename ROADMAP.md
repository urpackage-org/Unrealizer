# Roadmap

Work in progress, what comes next, and ideas for later. No dates. Everything is still in testing; [Feature status](README.md#feature-status) shows how far each part has been tested.

## Vote

Upvote the ideas you want in [Discussions > Ideas](https://github.com/urpackage-org/Unrealizer/discussions/categories/ideas?discussions_q=category%3AIdeas+sort%3Atop), or post a new one. The most-voted ideas get looked at first. Bugs go in [Issues](https://github.com/urpackage-org/Unrealizer/issues).

## Now

A feature freeze is on: bug fixes and interface polish only.

- **UT2004 character ports** (in testing): match every animation of UT99, UC2, UT3 and Unreal II characters joint by joint, then check them in game. After that, rebuild the urPackage character packs with Unrealizer.
- **Pre-release format readers** (in testing): close the last gaps. Infiltrator bodies still show white because their material recipes aren't read yet.
- **Interface fixes** for anything confusing or broken in the viewer.

## Next

- **Movie mode** (in testing): tested on more than the few sample scenes it has today.
- **Speed:** batch workers share search packages instead of each reading the whole file, and outputs keep the same key order every run. Details: [docs/performance.md](docs/performance.md).
- **Proving features:** move rows in [Feature status](README.md#feature-status) out of "in testing" as they pass.

## Later

Ideas only, not promised.

- **Game extensions:** add support for a game you own as a per-game folder with a settings file, guided by an `AGENTS.md` for contributors. From [Discussion #123](https://github.com/urpackage-org/Unrealizer/discussions/123).
- **Save as FBX** in the viewer for characters, maps and static meshes, without the command line (glTF export is already in the viewer).
- **General PSK/PSA export.** The UT2004 port tools already write both formats. `transfer-weights` also writes PSK meshes.
- **Play in game:** open a converted character or map in the game straight from Unrealizer.
- **Skin picker** for characters with more than one skin.
- **Bot paths** placed automatically in built maps.
- **Guided first project** for new users.
