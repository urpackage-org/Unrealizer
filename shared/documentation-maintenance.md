# Documentation maintenance

Standing user instruction (2026-09-17): **close every milestone with docs,
then commit, push, and merge.** Do not leave a finished stage on a branch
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
6. **Push** the branch (`git push -u origin HEAD`).
7. **Merge** to `main` (PR merge is fine). Report the merge commit and the revert point (`main` before the merge). Then push `main` if the merge was local.
8. **Sync** (owner 2026-10-20: "push merge commit and sync at each milestone"). Write a hub
   checkpoint under `~/Documents/Obsidian/Work Hub Clean/Projects/unrealizer/Checkpoints/` and
   update `Current.md` there, then run `python ~/.local/bin/work-sync-check --wait 45` and
   `python ~/.local/bin/work-sync-check --project /home/jaredf/Projects/Unrealizer --wait 45`.
   Report both results; the second exits 2 while Unrealizer has no Syncthing share (Git covers source).
9. **Next work** starts from the new `main`, on a new branch.

Merging is not implied by a thumbs-up on the work. This file is the standing merge instruction for Unrealizer milestones.
