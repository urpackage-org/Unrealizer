# For contributors

How to build Unrealizer, run its tests, and cut a release. Unrealizer is written in Rust and licensed under the GPL-3.0-or-later. What we accept and the ground rules are in [CONTRIBUTING.md](../../CONTRIBUTING.md).

## Build from source

1. Install Rust with [rustup](https://rustup.rs).
2. Linux only: install the build dependencies for the viewer's window and graphics (on Debian/Ubuntu: `sudo apt install build-essential pkg-config libxkbcommon-dev libwayland-dev libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev`).
3. Clone and build:

   ```
   git clone https://github.com/urpackage-org/Unrealizer
   cd Unrealizer
   cargo build --release
   ```

The programs are in `target/release/`: `unrealizer` and `unrealizer-viewer` (`.exe` on Windows). Run them from there, or with `cargo run --release -p unrealizer-cli -- <args>` and `cargo run --release -p unrealizer-viewer -- <path>`.

## How the code is laid out

| Crate | What it holds |
|---|---|
| `crates/unrealizer-core` | Every reader and writer: packages for UE1-UE5, archives, meshes, textures, sounds, maps, the mixers, recipes, game detection, the game catalog (`src/games/`), UnrealScript tools (`src/script/`) |
| `crates/unrealizer-cli` | The `unrealizer` command; one file per command in `src/commands/` |
| `crates/unrealizer-viewer` | The egui + wgpu viewer. Menu commands, shortcuts and Ctrl+K all read one list in `src/actions.rs`; add a command there |
| `crates/unrealizer-print` | The 3D print pipeline shared by the CLI and viewer |
| `blender/unrealizer_import` | The Blender add-on |
| `fuzz/` | cargo-fuzz targets |

Docs worth reading before changing a format: [findings](../findings.md) (format facts and how each was verified) and [games](../games.md), which is generated from `crates/unrealizer-core/src/games/catalog.rs` by `unrealizer support --markdown`. Edit the catalog, not the page.

If your change follows another project's format code, name it in a source comment and add it to [CREDITS.md](../../CREDITS.md). Adapted code also needs its license notice in `third-party/` ([LEGAL.md](../../LEGAL.md) explains).

## Run the tests

```
scripts/test-all              # what CI runs: fmt, clippy, every crate's tests, scripts, viewer click-throughs, viewer smoke
scripts/test-all local        # also uses the games installed on this machine
scripts/test-all --list       # list a tier's steps
scripts/test-all local --only sweep,recipes --force
```

On Windows use `scripts\test-all.ps1` or `scripts\test-all.bat`. It needs Python 3.10+. Steps whose tools or games are missing are skipped, and the report says why.

Each step fingerprints its inputs and reuses its last result when nothing changed; `--force` reruns it. The report (`target/test-all/runs/<time>/report.md`) lists new failures, fixed ones, and for sweeps every asset whose status changed. The exit code is 1 on a new failure.

The tiers:

| Tier | Adds |
|---|---|
| `quick` | `cargo fmt --check`, clippy (fails only if warnings go up), every crate's tests, Python and shell scripts parse, `blender/tests`, `journeys` (scripted click-throughs of the viewer with no window or GPU), `viewer-smoke` (opens the viewer offscreen on Wayland and X11, Vulkan and GL, and survives a lost GPU) |
| `local` | `sweep` over a sample of each installed game, `recipes` (every example recipe builds), `gltf-validate`, `blender` round trip, `ucc-compile` (UT2004 `ucc make` builds a mix, under wine), `fuzz` |

Add game folders the runner doesn't find with `UNREALIZER_GAMES=ut99=/games/UT99:ut3=/games/UT3`. Game files never leave your machine. Full details: [testing guide](../testing.md).

### Tests that need game files

The repository ships no game files. Tests that read real packages skip themselves unless you point `UNREALIZER_TEST_ASSETS` at a folder of your own samples:

```
UNREALIZER_TEST_ASSETS=~/unreal-samples cargo test --workspace
```

### Golden renders

`tests/golden_renders.rs` compares Photo Mode output with stored images when `UNREALIZER_GOLDEN=1` is set and Mesa lavapipe is installed. Without a GPU the test skips; CI doesn't compare pixels yet. After a change that is meant to alter renders, regenerate with `UNREALIZER_GOLDEN_UPDATE=1` and check the new images by eye.

### Viewer smoke test without a screen

`UNREALIZER_SMOKE_FRAMES=30 unrealizer-viewer` renders 30 frames and exits. `scripts/viewer-smoke.sh` runs that under weston (Wayland) and Xvfb (X11) on Vulkan and GL, and forces a lost GPU to check the OpenGL restart.

### Fuzzing

`crates/unrealizer-core/tests/fuzz_smoke.rs` mutates seed packages for 3 seconds in every test run (`UNREALIZER_FUZZ_SECS`, `UNREALIZER_FUZZ_SEED`). Longer runs: `cargo +nightly fuzz run --fuzz-dir fuzz package`.

### Sweeps over whole games

`scripts/sweep.py` converts, extracts scripts and renders every asset in official game installs and archives, and writes a pass/warn/fail report with contact sheets for review by eye:

```
python3 scripts/sweep.py run "<UT2004>" --out sweep-out
python3 scripts/sweep.py all --out sweep-out          # every supported game found
python3 scripts/sweep.py report sweep-out
```

See [sweep](../sweep.md).

## Continuous integration

| Workflow | Runs on | Does |
|---|---|---|
| `ci.yml` | pushes to `main`, every PR | fmt, build, tests and clippy on Ubuntu and Windows, including the viewer click-throughs; `cargo deny` |
| `security.yml` | PRs, Cargo changes on `main`, weekly | `cargo audit` |
| `release.yml` | `v*` tags, PRs touching `packaging/` | Release builds for Linux and Windows, attached to a draft release |

## Cut a release

`scripts/release.sh` (Windows: `scripts\release.bat` or `release.ps1`) does it through the GitHub API. It needs Python 3.9+ and a signed-in [`gh`](https://cli.github.com/).

```sh
scripts/release.sh run 0.3.10 --dry-run   # show the plan
scripts/release.sh run 0.3.10             # do it, asking before each push, merge or publish
```

`run` checks what's already done and skips it, so after a stop, fix the problem and rerun the same command. Its steps:

1. **Bump**: opens a `release/v<ver>` PR that sets the version in `Cargo.toml`, `Cargo.lock`, the Blender add-on, the README badge and link, and the banner. Waits for CI and squash-merges.
2. **Tag**: pushes `v<ver>` at `main`, which starts `release.yml`.
3. **Publish**: the first run writes draft notes to `.release/v<ver>/notes.md` and stops. Edit them, delete the `EDIT` line, rerun. It waits for the draft release's four files (Windows installer, Windows zip, Linux tarball, `SHA256SUMS.txt`), sets the notes and publishes.
4. **Changelog**: opens and merges a PR that adds the published notes to `CHANGELOG.md`.
5. **Sites**: opens and merges PRs that move the [Mod Hub](https://urpackage.net/) and the profile README to the new version (`--skip-sites` to leave them).

Options: `--yes` skips the questions, `--timeout MIN` (default 45) sets how long to wait for CI or the build, `--gh-user` and `--site-user` pick gh accounts, `--notes FILE` uses your own notes.

Other commands: `check` (local version files agree), `bump <ver>` (edit them locally), `status <ver>` (same as `run --dry-run`), `video <ver> <url> <length>` (point the README, notes and sites at a new walkthrough video), `changelog` (rebuild `CHANGELOG.md` from every published release), and `tidy-branches` (list branches whose PR is merged or closed; `--yes` deletes them). More: [releasing](../releasing.md).

## Docs

Guide pages live in `docs/guide/`, reference pages in `docs/` and `docs/viewer/`, and the wiki in `docs/wiki/`. A docs fix is a normal pull request. Screenshots in `docs/guide/img/` are taken from a real build at 1920×1080 with the default theme; take them offscreen (for example Xvfb) and keep each under about 400 KB.
