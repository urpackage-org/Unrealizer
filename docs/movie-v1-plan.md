# Movie mode v1 plan

Status: proposal for Jared, 2026-12-11. Builds on local `main`, stays local until Jared says push.
The longer wish list is `docs/movie-studio-roadmap.md`; this file is the part worth building first.

## What v1 does

1. **Shot file (`.movie.json`).** One small JSON file per movie: the set (a map, or the studio backdrop
   with a character), camera keys (position, look-at target, lens/FOV, focus), cuts between cameras,
   fades, hold/slow-motion, title cards, and one animation clip per character. The viewer, the CLI and
   the MCP tools all read and write the same file.
2. **Matinee import.** `unrealizer movie import-matinee <map>` turns the cutscenes stored in a map into
   shot files, one per scene.
3. **Render to video.** A render loop that keeps the GPU, meshes and shadow maps alive between frames,
   then pipes raw frames to `ffmpeg` (MP4 H.264 for YouTube, plus a PNG-sequence option). Same Photo
   mode look as `unrealizer render`: AgX/ACES, shadows, AO, DoF, glow.
4. **Viewer Movie panel.** Timeline with play/scrub, double-click a scene to play it, `K` drops a camera
   key from the current view, right-click lists every action, hover hints, Esc backs out, Export button
   with progress and cancel.
5. **Three quick presets** so a video needs no keyframing: character turntable/hero orbit, map
   flythrough (camera follows a path through the map), and dolly-in reveal.

## How Matinee data maps in

| Game | What the map stores | Becomes |
|---|---|---|
| UT2004, UC2, Unreal II (UE2) | `SceneManager` with `MatAction` list (`ActionMoveCamera`, `ActionPause`), each pointing at an `InterpolationPoint`; `SubActionFOV`, `SubActionFade`, `SubActionGameSpeed`, `SubActionOrientation` (look targets), `SubActionCameraShake` | Camera path through the points with per-leg duration, FOV keys, fades, slow-mo, look-at, shake |
| UT99, Unreal (UE1) | `InterpolationPoint` chain by `Tag`/`Position` with rate, FOV and game-speed modifiers | Camera path + FOV + slow-mo |
| UT3, UDK (UE3) | `SeqAct_Interp` -> `InterpData` -> groups and tracks (`InterpTrackMove`, `InterpTrackDirector`, FOV float track, fade, slomo, anim control) | Camera keys, director cuts, FOV, fades, slow-mo; actor anim tracks later |

Checked on the real games: 25+ stock UT2004 maps carry Matinee scenes (all Assault intros,
`MOV-UT2004-Intro`, CTF-Face3, DM-Inferno), and ten UT3 maps carry `InterpData` (CTF-Searchlight,
DM-Deck, `UTFrontEnd`). The UT2004 and UC2 script sources for these classes are local, so the field
layout comes from the source, not guesswork.

**Order:** UE2 first (UT2004 intros are the best test footage and the source is on hand), then UE1
(small), then UE3 camera/cut/FOV tracks. UE4/5 Sequencer is out of v1.

## Output

- `unrealizer movie render shot.movie.json -o out.mp4 [--width 1920 --height 1080 --fps 60] [--draft]`
- `unrealizer movie frame shot.movie.json --t 3.5 -o still.png` for quick checks
- `unrealizer movie preset <asset|map> --template orbit|flythrough|dolly -o out.mp4`
- Viewer Export writes to the folder you pick (default `~/Videos/Unrealizer`).
- MCP: `unrealizer_movie_frame`, `unrealizer_movie_render`, `unrealizer_movie_import_matinee`.

Speed target: 1080p60 draft fast enough to scrub live; a 10 s 1080p60 master in about two minutes on the
desktop GPU. All test renders run offscreen.

## Not in v1

Actors moving along Matinee paths, UE3 animation/sound tracks, audio mixing, motion blur, animated
lights, Blender export. These are the next step once v1 videos look right.

## Build steps

1. Shot file schema + camera evaluator (centripetal Catmull-Rom, slerp, cuts, fades, slow-mo) with unit tests.
2. Persistent offscreen render loop + ffmpeg pipe; `movie frame` and `movie render`.
3. Presets (orbit, flythrough, dolly).
4. UE2 Matinee importer, tested on AS-Convoy and MOV-UT2004-Intro; then UE1; then UE3.
5. Viewer Movie panel.
6. MCP tools, docs page, canon notes, one sample video per preset.
