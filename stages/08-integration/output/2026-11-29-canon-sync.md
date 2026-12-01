# Unreal canon sync — 2026-11-29

Reviewed write of Unrealizer findings to Nexus `unreal_canon` (corpus
`formats`), plus two refreshed UT3 Characters for UT2004 docs through that
project's own writer.

## Review

An independent Claude (Opus) reviewer classified 37 candidate files read-only:
15 submit, 14 submit-with-note, 8 hold. No credentials, tokens, emails or
private hosts found. Correcting notes were appended to the Unrealizer files as
`Canon review note (2026-11-29)` blocks (findings.md was fixed in place).

Held: Unrealizer `CLAUDE.md`, `CONTEXT.md` (instructions/routing; their older
canon copies stay until a later refresh), `shared/documentation-maintenance.md`,
the 2026-09-06 plan and design spec (superseded), the 2026-09-17 session close;
UT3 `RELEASE_NOTES.md` (1.2 post not out); UT99 `HANDOFF.md`.

Not written this run (need their correcting note applied in their own
project first): UT3 `MASTER_ARCHITECTURE.md` (1.1 snapshot counts), UT99
`findings.md` (section 3 retracts section 1's "umodel exports are Y-mirrored";
"Canon sync pending" line stale), UT99 `ROSTER.md` (status snapshot, local
evidence paths).

## Writes

| Run | Files / chunks | result.json sha256 |
|---|---|---|
| Unrealizer `.canon_sync/2026-11-29-formats` | 24 / 113 (24 updated, 14 stale chunks removed) | `d948dd6352aa63b2bbf880f5fce5856fa0bb55785569cfc0714b751ae1769f78` |
| UT3 `work/canon_sync/2026-11-29-unrealizer-thread` | 2 / 27 (`ANIMATION_PARITY_MAP.md`, `PIPELINE.md`) | `a032736de4fbd2dd00f3fccc196ed3fc44e26f286432439cd44d1faafd326aee` |

Rollback snapshots (`before_*.json`) sit beside each `result.json` (local,
git-ignored).

## Independent probes (`ask-unreal-canon -k 3`)

| Query | Result |
|---|---|
| UE5 package summary SavedHash TotalHeaderSize LegacyFileVersion -9 layout | #1 layout doc, #2 findings.md (before the write: no Unrealizer layout hit in top 3) |
| UC2 textures have no Format property | #2 PROGRESS.md (UC2 STATUS.md is #1) |
| how do I parse an unversioned cooked uasset | UEViewer source ranks #1-3; findings.md not in top 3 |

## D3a follow-up write (2026-11-29)

Independent review of the D3a docs: 3 submit, 1 submit-with-note (layout
doc; note applied in place). `.canon_sync/2026-11-29-d3a`: 4 files / 48
chunks, result.json sha256
`f93c37818a4ea0e98538812fc31114e69114aeb61bc4072ee80216633b312b4a`. Probe
"how are UE5 skeleton bones serialized in a uasset": #1 layout doc USkeleton
section, #2 PROGRESS.md.

## PR #55–#57 follow-up write (2026-11-30)

Independent Claude (Opus) review of the 24 changed/added corpus files since
2026-11-29: 1 submit (`docs/map-builder.md`), 7 submit-with-note (6 edited in
place with `Canon review note (2026-11-30)` blocks; `docs/games.md` held until
`crates/unrealizer-core/src/games/catalog.rs` is updated so
`docs_games_md_is_up_to_date` stays green), 16 hold (`CLAUDE.md`,
`PROGRESS.md`, `README.md`, `docs/3d-printing.md`, `docs/batch.md`,
`docs/games.md`, `docs/quick-start.md`, `docs/recipes/README.md`,
`docs/releasing.md`, `docs/unrealscript.md`, `docs/viewer/README.md`,
`docs/viewer/photo-mode.md`, `docs/wiki/README.md`, `docs/wiki/faq.md`,
`docs/wiki/troubleshooting.md`, `shared/test-packages.md`,
`stages/06-audio/CONTEXT.md` — 17 held total with `docs/games.md`).
Classification JSON saved in `.canon_sync/2026-11-30-pr55-57-review.json`.

- Write `.canon_sync/2026-11-30-pr55-57-sync`: 7 files / 92 chunks (7 updated,
  0 unchanged, 4 stale chunks removed), `result.json` sha256
  `9bc24319b3803a6db14bf1e6277506f0a763a7ecb469b9a1717bda07530d53c2`.
- Independent probes (`scripts/ask_canon.sh -k 3`):
  - `UC2 static mesh section IsStrip flag triangle strips NumFaces counts indices`: UC2 port/pc docs rank #1–#3; Unrealizer `findings.md` not in top 3.
  - `UT2004 mixed character ucc make PSK MODELIMPORT DEFAULTANIM upl BodySkin FaceSkin xPawn Skins`: UC2 port `PORT_SPEC.md`/`STATUS.md`/`ATTACHMENT_AUDIT.md` rank #1–#3; `character-mixer.md` not in top 3.
  - `read cooked UE4 game from pak IoStore unversioned --ue 4.15 usmap`: #1 `docs/ue4-ue5.md`, #2 `_config/glossary.md`, #3 `UE4Version.h`.
  - `UT2004 t3d import Build All StaticMeshActor semisolid brush xWeaponBase DefaultTexture`: `UT2004_Source` `.uc` files rank #1–#3; `map-builder.md` not in top 3.
