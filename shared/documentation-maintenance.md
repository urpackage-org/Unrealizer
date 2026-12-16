# Documentation maintenance

Standing user instruction (2026-09-17): **close every milestone with docs,
then commit, push (public repo, as `urpackage`), and merge.** Do not leave a finished stage on a branch
waiting for a later review to merge it. The agent does the work on a
feature branch, updates the documents below, and merges to `main`.

## Keep current

| Document | Keep current |
|---|---|
| `PROGRESS.md` | Stage status, audit table, honest limits. Primary status record. |
| Stage `CONTEXT.md` | Audit lines match what actually shipped. |
| `README.md` | User-facing commands and limits. |
| `CLAUDE.md`, `IDENTITY.md`, `CONTEXT.md`, `_config/` | Commands, routing, conventions when they changed. |
| `shared/test-packages.md` | Real samples now in `test-assets/`. |
| `docs/findings.md` | New hard-won engine, format, build, or tooling facts. |
| Stage `output/<date>-<topic>.md` | What ran, hashes, limits. Dated; do not rewrite an old failure into a success. |

## Milestone close

1. **Branch.** Never commit a milestone straight onto `main`.
2. **Tests.** `cargo test --workspace` (and any CLI commands named in the stage audit). Record what you ran in the commit body.
3. **Docs.** Sweep the table above. If a command, flag, or audit line changed, the matching file changes in the same commit.
4. **Canon sync.** Update `docs/findings.md` with new format/tooling facts and sync reviewed notes into Nexus `unreal_canon` using `scripts/sync_project_canon.py` (`unreal-canon-sync` skill).
5. **Commit** on the feature branch. Body lists verification commands.
6. **Publish to the public repo only** (owner 2026-12-03, standing: Unreal work goes on `urpackage`, never
   `jf1shh`). Never push to `origin` (`jf1shh/Unrealizer`, to be deleted). From a clean checkout run
   `python3 scripts/release-prep.py public-sync <new-dir>`, commit there (git user is set to `urpackage`, no
   trailers; check `git log --format='%an %ae'`), `gh auth switch -u urpackage`, push a branch to
   `urpackage-org/Unrealizer`, open a PR, then `gh auth switch -u jf1shh`. If local `main` and public `main`
   have drifted, put only this milestone's diff on public `main`.
7. **Merge** the public PR after CI is green, then merge the feature branch into local `main` so the next
   `public-sync` keeps it. Report the merge commit and the revert point (`main` before the merge).
8. **Public sites & urPackage Discord (every release, standing owner instruction 2026-12-16).** Whenever a new
   version is tagged and published on `urpackage-org/Unrealizer`, update:
   - Mod Hub (`~/Projects/urpackage.github.io`, `urpackage.net`) via `release-prep.py hub-bump` + full grep for
     the previous version string (including `llms.txt`, `support.html`, `legal.html`, `known-issues.html`,
     `commissions.html`, `canon.html`, `canon/template.html`, `index.html` JSON-LD).
   - GitHub profile (`~/Projects/urpackage-profile`, `urpackage/urpackage`).
   - **urPackage Discord `#releases`**: stage the release kit and Discord preview with
     `~/Projects/urpackage-automation/bin/upk-release unrealizer <ver> <windows-zip> --notes <notes.md> --discord`
     and give the owner the ready-to-run `--discord-go` terminal command (agents never read or copy
     `~/.config/urpackage/discord-releases.webhook`, and `--discord-go` requires an interactive TTY).
9. **Sync** (owner 2026-10-20: "push merge commit and sync at each milestone"). Write a hub
   checkpoint under `~/Documents/Obsidian/Work Hub Clean/Projects/unrealizer/Checkpoints/` and
   update `Current.md` there, then run `python ~/.local/bin/work-sync-check --wait 45` and
   `python ~/.local/bin/work-sync-check --project <repo-root> --wait 45`.
   Report both results; the second exits 2 while Unrealizer has no Syncthing share (Git covers source).
10. **Next work** starts from the new `main`, on a new branch.

Merging is not implied by a thumbs-up on the work. This file is the standing merge instruction for Unrealizer milestones.
