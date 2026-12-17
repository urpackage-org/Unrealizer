# Releasing

The GitHub Actions workflows live in `.github/workflows/`:

| Workflow | Runs on | Does |
|---|---|---|
| `ci.yml` | push to `main`, every PR, by hand | `cargo fmt --check`, `cargo-deny`, and build, test and clippy on Ubuntu and Windows, including the scripted viewer click-throughs (`tests/journeys.rs`), so the release bump can't merge while one fails |
| `pr-guard.yml` | every PR | fails if the branch is behind `main`, deletes protected files, or deletes over 20 files (`scripts/pr_guard.py`; label `allow-deletions` to override). `release.py` runs the same check before it merges |
| `security.yml` | every PR, push to `main` touching Cargo files, weekly | `cargo audit` (RustSec advisories) |
| `release.yml` | tags `v*`, PRs touching `packaging/` or the workflow, by hand | release builds for Linux and Windows, packaged, checked for the license files (`scripts/check_release_bundle.py`) and attached to a draft release |
| `release-fanout.yml` | a published release, by hand | posts to Discord #releases and syncs the Mod Hub and profile README |
| `fuzz.yml` | weekly, by hand | cargo-fuzz runs of the package, texture, UE4/UE5 mesh and print readers |

Clippy is report-only in CI for now because `main` still has lint warnings. Once they are
cleared, change the step to `cargo clippy --workspace --all-targets --locked -- -D warnings`.

## Cutting a release

One command does it, through the GitHub API, so it doesn't touch your local clone:

```sh
scripts/release.sh run X.Y.Z --dry-run   # show the plan
scripts/release.sh run X.Y.Z             # do it, asking before each push, merge or publish
```

On Windows use `scripts\release.bat` (or `release.ps1`) with the same arguments. It needs
Python 3.9+ and a signed-in [`gh`](https://cli.github.com/).

`run` checks GitHub for what is already done and skips it. When it stops, fix what it
says and run the same command again. The steps:

1. **Bump.** Opens a `release/v<ver>` PR that sets the version in `Cargo.toml`,
   `Cargo.lock`, the Blender add-on (`__init__.py`, `blender_manifest.toml`), the README
   badge and link, and the banner SVG. Waits for CI, then squash-merges.
2. **Tag.** Pushes `v<ver>` at `main`, which starts `release.yml`.
3. **Publish.** The first run writes draft notes to `.release/v<ver>/notes.md` (PR list,
   plus the previous release's Downloads and Links sections) and stops. Edit the summary,
   delete the `EDIT` line, and rerun. It waits for the draft release with all 4 files,
   sets the notes and publishes. `--notes FILE` uses your own file instead.
4. **Changelog.** Opens and merges a PR that adds the published notes to `CHANGELOG.md`,
   without the Downloads and Links sections.
5. **Sites.** Opens and merges PRs that move the [Mod Hub](https://urpackage.net/)
   (`index.html`, `app.js`, and check `commissions.html` and `support.html`) and the urpackage profile README
   to the new version. They run as the `urpackage` gh account (`--site-user` to change;
   `--skip-sites` to leave them).

Options: `--yes` skips the questions, `--timeout MIN` sets how long to wait for CI or the
release build (default 45), `--gh-user` picks the gh account for this repo.

After the walkthrough video is up, point the README, the release notes, the Mod Hub and
the profile at it:

```sh
scripts/release.sh video X.Y.Z https://youtu.be/<id> 3:17
```

Other commands: `check` (local version files agree), `bump X.Y.Z` (edit them locally),
`status X.Y.Z` (same as `run --dry-run`), `changelog` (rebuild `CHANGELOG.md` from every
published release), and `tidy-branches` (lists branches whose PR is
merged or closed; `--yes` deletes them).

What `release.yml` attaches to the draft:

- `unrealizer-<ver>-windows-x86_64-setup.exe` (Inno Setup installer, `packaging/windows/unrealizer.iss`)
- `unrealizer-<ver>-windows-x86_64.zip`
- `unrealizer-<ver>-linux-x86_64.tar.gz` (binaries + `packaging/linux/install.sh` + desktop entry)
- `SHA256SUMS.txt`

Running `release.yml` by hand (Actions tab, "Run workflow"), or opening a PR that changes
`packaging/`, builds the same files as workflow artifacts without making a release. Download
them from the run's summary page to test the installer.

## Packaging notes

- Linux builds on `ubuntu-22.04` so the binaries run on distros with glibc 2.35 or newer.
- The Windows installer installs per user by default (no admin prompt) and offers an
  all-users install. Uninstalling removes the PATH entry it added.
- Every download carries `LICENSE`, `LEGAL.md`, `CREDITS.md`, `THIRD-PARTY-LICENSES.txt` (written by `scripts/third_party_licenses.py` during the release build), and `packaging/BRING-YOUR-OWN-GAME-FILES.txt`: no game assets ship with the tool.
