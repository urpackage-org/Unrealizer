# Testing

`scripts/test-all` runs every automated check and writes one report that
compares with the last run. On Windows use `scripts\test-all.ps1` or
`scripts\test-all.bat`.

```
scripts/test-all              # quick tier, what CI runs
scripts/test-all local        # + game installs
scripts/test-all nas --mods /mnt/nas/ut2004-top50
scripts/test-all --list       # steps of a tier
scripts/test-all local --only sweep,recipes --force
```

Needs Python 3.10+. Steps whose tools or games are missing are skipped, and
the report says why.

## Tiers

| Step | Tier | What it checks |
|---|---|---|
| `fmt` | quick | `cargo fmt --check` |
| `clippy` | quick | warning count; fails only if it goes up |
| `test:<crate>` | quick | Rust tests of each crate (nextest when installed), including the fuzz smoke test and, with `test-assets/`, the real-sample tests. With lavapipe in the local tier, golden renders are compared too |
| `scripts` | quick | every Python and shell script parses; `blender/tests` pass |
| `journeys` | quick | scripted click-throughs of the viewer, headless (no window, no GPU): Map Builder add/undo/redo, Ctrl+K action search, menus, open a file, frame and clear it; the main screen and the action search must name every widget for screen readers |
| `viewer-smoke` | quick | viewer opens offscreen on Wayland and X11, Vulkan and GL, and survives a lost GPU (Linux, needs weston and Xvfb) |
| `sweep` | local | `sweep.py` on 4 packages per file type of each installed game (`--sample N`, or `--full-sweep` for everything) |
| `recipes` | local | every `docs/recipes/examples` recipe mixes and writes a glTF |
| `gltf-validate` | local | Khronos validator on the glTF files the sweep and recipes wrote |
| `blender` | local | recipe glTFs survive Blender import, export and re-import |
| `utcomp` | local | outlines all 249 classes of [UTComp](https://github.com/Deaod/UTComp) (a large UT2004 mod, pinned commit, fetched once with git) and checks every class chain ends in a stock class |
| `ucc-compile` | local | UT2004 `ucc make` builds a mixed character in a throwaway copy of the install (Linux, wine) |
| `fuzz` | local | cargo-fuzz, 120 s per target (`--fuzz-deep-secs`); needs nightly |
| `mod-sweep` | nas | `sweep.py` over every mod in `--mods` or `$UNREALIZER_MODS` |

Games are found the way `sweep.py` finds them (`unrealizer games`, then
Steam). Add others with `UNREALIZER_GAMES=ut99=/games/UT99:ut3=/games/UT3`.
Game files never leave your machine: outputs go to `target/test-all/`.

## Fast reruns

- Each step fingerprints its inputs: sources, `Cargo.lock`, test assets,
  the CLI build and the game folders. If nothing changed since the last run,
  its result is reused. `--force` runs it anyway.
- Rust tests are fingerprinted per crate, with the crates it depends on. A
  change in `unrealizer-print` reruns print, CLI and viewer tests; core
  tests are reused.
- Dependencies build optimised in the dev profile, so tests that decode
  textures and meshes run fast. Workspace crates stay unoptimised and
  rebuild quickly.
- Sweeps use the `sweep` profile: optimised, incremental, parallel codegen.
- The mod sweep resumes an unfinished run when the CLI is unchanged.

Install [cargo-nextest](https://nexte.st) for the fastest test runs.

## Report

`target/test-all/runs/<time>/report.md` (also printed at the end) and
`results.json`, with logs under `logs/`. The report lists, per step:

- new failures and failures that are gone since the last run;
- for sweeps, every asset whose status got worse or better (pass, warn, fail);
- failures that were already there.

The exit code is 1 when there are new failures. `--strict` fails on any
failure. `target/test-all/last.json` holds the state the next run compares
with. The last 20 runs are kept.

## Fuzzing

`test_support::fuzz` holds the entry points: `package` parses any bytes as a
package and runs every reader for its engine generation, and `containers`
covers UMOD, Golem, linear-load streams, PVR, ADX, AICA, WAV and `.uz2`.

- `crates/unrealizer-core/tests/fuzz_smoke.rs` mutates seed packages for 3 s
  on stable Rust in every test run (`UNREALIZER_FUZZ_SECS`,
  `UNREALIZER_FUZZ_SEED`). With `test-assets/`, real packages are seeds too.
  A crash is saved to `target/fuzz-crashes/`.
- `fuzz/` holds the cargo-fuzz targets: `cargo +nightly fuzz run --fuzz-dir fuzz package`.
  The `Fuzz` workflow runs both targets for 15 minutes every week.

## Optional tools for the local tier

| Tool | Used by |
|---|---|
| `cargo-nextest` | faster tests, slowest tests in the report |
| `npm i gltf-validator` in the repo, or `GLTF_VALIDATOR` | `gltf-validate` |
| Blender on PATH, or `BLENDER` | `blender` |
| wine | `ucc-compile` |
| `cargo-fuzz` and a nightly toolchain | `fuzz` |
| Mesa lavapipe | golden render comparison |
| weston, Xvfb | `viewer-smoke` |
