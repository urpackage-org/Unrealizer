# Movie mode

Unrealizer can film videos with the same renderer as Photo mode: a map's own
cutscenes, a character turntable, or camera shots you set up yourself.

A movie is a **shot file** (`.movie.json`): the set (a map and/or characters),
one or more camera tracks, cuts between them, fades and titles. The viewer's
Movie tab, the `unrealizer movie` command and the MCP tools all read and write
the same file.

## Quick start

```
# A map's cutscenes (UT2004/UC2/Unreal II Matinee, UT99/Unreal InterpolationPoint paths)
unrealizer movie matinee DM-Inferno.ut2
unrealizer movie import DM-Inferno.ut2 -o inferno.movie.json
unrealizer movie render inferno.movie.json -o inferno.mp4

# A character turntable, a dolly-in reveal, a tour of a map's player starts
unrealizer movie preset orbit HumanFemaleA.ukx --asset HumanFemaleA --anim Idle_Rest -o orbit.movie.json --render orbit.mp4
unrealizer movie preset dolly MercFemaleA.ukx --map DM-Rankin.ut2 --spawn 2 -o dolly.movie.json
unrealizer movie preset flythrough DM-Rankin.ut2 -o fly.movie.json

# Check one moment before filming the whole thing
unrealizer movie frame inferno.movie.json -t 12.5 -o check.png
```

`render` writes `.mp4` (H.264), `.mov` (ProRes), `.webm` (VP9), `.gif`, or a
folder of PNG frames when the output has no extension. It needs `ffmpeg` on
`PATH` for video. Useful options: `--draft` (no supersampling), `--width`,
`--height`, `--fps`, `--supersample`, `--start`/`--end` (seconds), `--style`.

## Viewer

Open a map or character, then the **Movie** tab:

- **Matinee scenes**: double-click a scene to play it in the viewport;
  right-click for save as shot file or copy the render command.
- **Presets**: character orbit, dolly-in reveal, map flythrough.
- **Timeline**: play/pause (Space), back to start (Home), scrub, loop.
- **Keys**: frame the view with the mouse and press **K** (or *Key*) to add a
  camera key at the playhead; *Key here* deletes it.
- **Export video**: Draft 720p, YouTube 1080p 30/60, Master 4K. Export runs in
  the background with progress and Cancel.
- **Esc** stops playback, then returns to the Details tab.

## Shot file

```json
{
  "version": 1,
  "title": "Inferno flyby",
  "fps": 30, "width": 1920, "height": 1080, "supersample": 2,
  "style": "cinematic",
  "map": "/path/to/DM-Inferno.ut2",
  "actors": [
    { "id": "hero", "source": "/path/HumanFemaleA.ukx", "asset": "HumanFemaleA",
      "spawn": 0, "yaw": 180,
      "anims": [ { "start": 0, "name": "Idle_Rest", "loop": true } ] }
  ],
  "cameras": [
    { "id": "main", "interp": "smooth", "keys": [
      { "t": 0, "pos": [0, -400, 120], "look_at": [0, 0, 80], "focal_mm": 50 },
      { "t": 6, "pos": [300, -200, 140], "rot": [-10, 120, 0], "fov": 70, "cut": false }
    ] }
  ],
  "cuts": [ { "t": 0, "camera": "main" } ],
  "fade": [ { "t": 0, "amount": 1 }, { "t": 1, "amount": 0 } ],
  "titles": [ { "start": 0.5, "end": 4, "text": "DM-Inferno", "subtitle": "UT2004" } ]
}
```

- Positions are Unreal units (Z up). Actor `position` is where the feet go; `spawn`
  stands the actor on that player start instead.
- A camera key aims with `look_at` (a point) or `rot` (pitch, yaw, roll in degrees;
  roll is ignored for now). Lens is `fov` (Unreal's horizontal degrees at 4:3) or
  `focal_mm` (35 mm equivalent). `focus` sets the depth-of-field distance.
- `interp`: `smooth` (centripetal Catmull-Rom) or `linear`. A key with `cut: true`
  jumps there instead of blending.
- `photo` takes any Photo mode recipe setting for full control of the look.
- Relative paths are relative to the shot file.

## Matinee and camera paths

- **UE2 (UT2004, UC2, Unreal II)**: every `SceneManager` with its `ActionMoveCamera`
  / `ActionPause` actions and the FOV, fade, orientation, game/scene speed and shake
  sub actions is baked to camera keys at 30 per second (`--rate`). Actions without an
  orientation sub action follow the interpolation points' own rotation
  (`--orientation interpolate|face-path|none`). Scenes that move an actor instead of
  the camera are skipped unless `--include-actor-scenes`.
- **UE1 (UT99, Unreal)**: the `InterpolationPoint`s sharing a tag form a path, in
  `Position` order. Each leg takes `1 / RateModifier` seconds, FOV is
  `90 x FovModifier`, `bSkipNextPath` cuts over the next leg, and a path without
  `bEndOfPath` closes on its first point. `CityIntro.unr` gives UT99's intro.
- **UE3 (UT3 Matinee / InterpData)** is not read yet.

## Known gaps

- Map skyboxes are not drawn (a gradient stands in), and some map materials draw
  white.
- Movers and Matinee-driven actors stay put.
- Camera roll is ignored.
- No audio track yet: add music in a video editor.

## MCP

`unrealizer_movie_import_matinee`, `unrealizer_movie_frame` and
`unrealizer_movie_render` wrap the commands above (see [mcp.md](mcp.md)).
