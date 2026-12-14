# Movie mode

> **New and in testing.** This is a recent feature and it isn't perfect yet. Check the results before you rely on them, and please [report problems](https://github.com/urpackage-org/Unrealizer/issues).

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

# A shoot-out: two fighters, weapons, effects, music and five camera angles
unrealizer movie duel DM-Rankin.ut2 --a Animations/Jugg.ukx --a-asset JuggMaleA --a-weapon minigun \
  --b Animations/HumanFemaleA.ukx --b-asset MercFemaleA --b-weapon shock -o duel.movie.json --render duel.mp4

# Check one moment before filming the whole thing
unrealizer movie frame inferno.movie.json -t 12.5 -o check.png
```

`render` writes `.mp4` (H.264), `.mov` (ProRes), `.webm` (VP9), `.gif`, or a
folder of PNG frames when the output has no extension. It needs `ffmpeg` on
`PATH` for video. Useful options: `--draft` (no supersampling), `--size`
(`720p`, `1080p`, `1440p`, `4k`, `vertical`/`9:16`, `portrait`/`4:5`, `square`/`1:1`,
`card`, `banner`), `--width`, `--height`, `--fps`, `--supersample`,
`--start`/`--end` (seconds), `--style`, and `--logo` (plus `--logo-anchor`,
`--logo-size`, `--logo-opacity`). `--size` and `--logo*` also work on `frame`,
`preset`, and `duel`. Passing `--logo` replaces any logo already in the shot
file, and resolves relative paths against the current working directory.

## Viewer

Open a map or character, then the **Movie** tab:

- **Matinee scenes**: double-click a scene to play it in the viewport;
  right-click for save as shot file or copy the render command.
- **Presets**: character orbit, dolly-in reveal, map flythrough.
- **Timeline**: play/pause (Space), back to start (Home), scrub, loop.
- **Keys**: frame the view with the mouse and press **K** (or *Key*) to add a
  camera key at the playhead; *Key here* deletes it.
- **Export video**: Draft 720p, YouTube 1080p 30/60, Vertical 9:16, Portrait 4:5,
  Square 1:1, and Master 4K. Export runs in the background with progress and Cancel.
- **Action scene** (a UT2004 map is open): pick two fighters (stock UT2004
  characters are filled in), their weapons and the music (the map's own track),
  then *Make a duel*.
- **Cast**: every character in the movie. Click one to pick it, then at the
  playhead **M** sends it running to the viewport's centre and **G** makes it fire
  at the nearest fighter. Right-click for walk, go down, cheer, taunt, face
  someone, give a weapon, remove. *Add Fighter 1 at the view's centre* drops in a
  new character.
- **Music**: pick any `.ogg`/`.mp3`/`.wav`, *Use this music* or *No music*.
- **Preview** (**P**, or double-click a cast member): renders the playhead's frame
  as the export will look. The viewport itself only shows the camera moves;
  characters, weapons and effects show in the preview and the export.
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
- `photo` takes any Photo mode recipe setting for full control of the look;
  `overlays` takes persistent Photo mode `text` or `logo` overlays drawn on every frame.
- Relative paths are relative to the shot file.

### Acting

```json
{ "id": "jugg", "source": "Animations/Jugg.ukx", "asset": "JuggMaleA", "position": [-580, -596, 0],
  "face": "merc",
  "weapon": { "source": "Animations/Weapons.ukx", "asset": "Minigun_3rd" },
  "moves": [ { "start": 3, "to": [408, 207, 0], "gait": "run" },
             { "start": 8, "to_actor": "merc", "stop_short": 150, "gait": "walk" } ],
  "fire":  [ { "start": 4.4, "duration": 2, "rate": 14, "kind": "tracer", "target": "merc",
               "sound": { "file": "Sounds/WeaponSounds.uax", "object": "BMiniGunFire" } } ],
  "anims": [ { "start": 7.6, "name": "gesture_cheer" },
             { "start": 6.45, "name": "DeathB", "hold": true } ] }
```

- `moves`: `to` is an offset from where the actor starts; `to_actor` runs at
  another actor and stops `stop_short` units away. `gait` is `run` (440 u/s,
  UT2004's GroundSpeed), `walk` or `crouch` (40% of that); `speed` overrides it.
  The actor turns towards where it goes at 540°/s, plays RunF/WalkF/CrouchF while
  moving and its idle when still, and stands on the map floor.
- `face`: whom to turn to when not moving.
- `weapon`: a mesh held on the `righthand` socket (UT2004 `Bone_weapon`), with
  `offset`/`rot`/`scale` tweaks; `hold` (`rifle`/`biggun`) picks the aim and fire
  animations (default from the name).
- `fire`: bursts of `rate` shots a second. `kind` is `tracer`, `beam` or `bolt`;
  `color` overrides the weapon colour; aim at `target` (an actor) or `at` (a
  point), scattered by `spread` units. Each shot draws a muzzle flash, the shot
  and impact sparks, and plays the upper-body fire animation.
- `anims`: `upper: true` plays on the upper body only; `hold: true` keeps the last
  frame (deaths); `end` stops early. `footsteps: false` silences the actor.
- In a map, characters are drawn at the size the game draws them (UE2 `MeshScale`,
  about 90 units tall); `*_3rd` weapons follow the character's scale.

### Sound

```json
"music":  { "file": "Music/KR-Rankin.ogg", "volume": 0.55, "start": 0, "offset": 0,
            "fade_in": 0.5, "fade_out": 1.5 },
"sounds": [ { "t": 4.4, "file": "Sounds/WeaponSounds.uax", "object": "BMiniGunFire", "actor": "jugg" } ],
"footstep": { "file": "Sounds/PlayerSounds.uax", "object": "BFootstepRock1" }
```

- A sound is any file ffmpeg reads, or a sound inside a package (`object`).
- Sounds tied to an `actor` (cues, shots, footsteps) pan with the camera and fade
  with distance. Footsteps default to UT2004's `PlayerSounds.uax` when found next
  to the map or the characters.
- The mix is 48 kHz stereo: AAC in `.mp4`, Opus in `.webm`, PCM in `.mov`, and
  `audio.wav` beside a PNG frame folder. `.gif` has none.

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
- Deaths are animations, not ragdolls; the viewport does not show the acting
  (use Preview).
- The duel only knows UT2004's own weapons and sound package names.

## MCP

`unrealizer_movie_import_matinee`, `unrealizer_movie_frame` and
`unrealizer_movie_render` wrap the commands above (see [mcp.md](mcp.md)).
