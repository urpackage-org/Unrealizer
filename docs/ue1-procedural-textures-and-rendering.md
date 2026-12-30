# UE1 Procedural Textures, Zones, and Classic Rendering Notes (Primary Sources)

Curated technical reference synthesized from original Epic MegaGames / Epic Games Unreal Technology documentation, cross-checked against `Unrealizer` (`crates/`).

---

## 1. UE1 Procedural Real-Time Textures (`FractalTexture` / A.R.T.)

Source: Erik de Neve, *Unreal Animating Real-Time Textures Manual v1.01* (`AnimatingTextures.htm`, 1998-06-19), plus `UT2004_Source/Fire/Classes/IceTexture.uc` where noted.

### Class family and architectural invariants
Four concrete `FractalTexture` subclasses (`Fire.u`): `FireTexture`, `WaveTexture`, `WetTexture`, and `IceTexture` (plus abstract base `WaterTexture`).
- **No mipmaps by design:** Procedural real-time textures do not maintain mipmap chains; each rendered frame is regenerated directly in its base 8-bit palettized buffer.
- **Toroidal wrapping:** All sparks, drops, waves, and flames wrap seamlessly across opposite texture edges.
- **Visibility-gated updates:** Dynamic textures are never ticked when off-screen.
- **Frame-rate pacing (`MinFrameRate` / `MaxFrameRate`):**
  - Default `0` / `0` updates once per rendered frame (framerate-locked).
  - Non-zero values clamp update frequency between `MinFrameRate` and `MaxFrameRate` (still 1 update/frame while game FPS is within bounds).
  - `IceTexture` additionally exposes `TimeMethod` (`TIME_RealTimeScroll` vs `TIME_FrameRateSync`, `AnimatingTextures.htm`) for frame-independent scrolling. (In later UE2 `IceTexture.uc`, slide modes are exposed via `PanningType`: `SLIDE_Linear`, `SLIDE_Circular`, `SLIDE_Gestation`, `SLIDE_WavyX`, `SLIDE_WavyY`.)
- **Iterative warmup (`PrimeCount`):** `FireTexture`, `WaveTexture`, and `WetTexture` are iterative cellular/particle simulations whose frame `N` depends on frame `N-1`. `PrimeCount` runs N warmup iterations on load to avoid visible cold-start bootstrapping. `IceTexture` does not require warmup.
- **Serialization behavior (`SparksLimit`):**
  - Each active spark/bolt occupies 8 bytes; max `SparksLimit = 8000` (64 KB).
  - On package save, **all transient emitted sparks are stripped** and only source spark emitters are persisted to disk.
  - Hitting `SparksLimit` forces burst emitters into deterministic feedback cycles.
- **Palettes vs external texture dependencies:**
  - `FireTexture` and `WaveTexture`: clicking **"use current"** in UnrealEd explicitly **copies** the 256-color palette data into the procedural texture specifically to avoid an external package dependency (`AnimatingTextures.htm`).
  - `WetTexture` and `IceTexture` **retain** references to static textures: `WetTexture` warps a referenced static `SourceTexture` using an iterative water-ripple heightfield, and `IceTexture` composites/distorts `SourceTexture` through a `GlassTexture` layer. Epic recommends keeping those referenced static textures inside the same `.utx` package to avoid cross-package dependencies.

---

## 2. UE1 Textures, BSP Zones, and Classic Renderer Notes

Sources: Tim Sweeney (`Texture.htm`, `Zones.htm`) and Epic Games (`utperf.htm`, `utbugs.htm`, 1999–2000).

- **BSP Zone Portals (`Zones.htm`):**
  - Zones are non-convex interior regions sealed "water-tight" by invisible sheet brushes (`Add Special -> Zone Portal`).
  - Each zone carries independent visibility culling, **zone ambient lighting** (added onto surface lighting), audio reverberation, and physics overrides (gravity, friction, water).
  - Unsealed/partial portals produce Hall-of-Mirrors (HOM) artifacts; `RMODE 2` (or UnrealEd Zone/Portal view) visualizes zone partitioning.
- **Historic UT99 v436 renderer quirks (`utbugs.htm` — historical context only, superseded by v469f / UrGLDrv):**
  - **D3D `UseVertexFog` + `VolumetricLighting`:** On some 1999–2000 video cards under Direct3D, enabling `UseVertexFog` with volumetric lighting caused CTF flags in particular to flicker or turn invisible.
  - **16-bit depth precision:** 16-bit color mode caused 1st-person weapon viewmodels to interpenetrate walls at close range (depth-buffer precision collapse).
  - **Hardware-specific 1999 bugs:** TNT/TNT2 D3D texel alignment (`Texel Alignment = 3` for corrupted menu fonts), Detonator 2.08 mipmap corruption, Matrox G400 z-buffer clipping, S3 Metal DLL mismatch.

---

## 3. Cross-Check Against `Unrealizer` and `UrGLDrv`

Verified directly against current source trees (2026-12-29):

### `Unrealizer` (`~/Projects/Unrealizer`)
- **Current status:**
  - `diagnose.rs:102-103` classifies all six classes (`FractalTexture`, `FireTexture`, `WaterTexture`, `WaveTexture`, `WetTexture`, `IceTexture`) as `ProceduralTexture`.
  - `convert/character.rs:1203-1209` uses a separate five-class boolean check (`FireTexture`, `IceTexture`, `WaveTexture`, `WetTexture`, `FluidTexture`) so the class `Skin` can stand in for that slot.
  - `export_texture.rs:565-570` lists the six names to build an explanatory message when a package has no static bitmap `Texture` export.
- **Actionable benefit from these specs:**
  - For `WetTexture` and `IceTexture`, Unrealizer can follow the serialized `SourceTexture` (and `GlassTexture`) object references to export a real static fallback diffuse instead of an empty stub when converting UE1/UE2 maps or characters. Unrealizer already has a direct precedent for this pattern: `convert/character.rs:1792-1818` follows `SourceTexture` for `ScriptedTexture`.
  - For `FireTexture` / `WaveTexture`, knowing that only source emitters + copied `Palette` + `PrimeCount` are stored on disk clarifies why static mip extraction is impossible without running the FireEngine cellular/spark simulator (or exporting emitter/palette metadata).

### `UrGLDrv` (`~/Projects/UrGLDrv`)
- **Verified behavior in `src/abi/ut99_469_win/UrGLRenderDevice.cpp`, `src/abi/ut99_469_linux/UrGLRenderDevice.cpp`, `src/gl/gl_backend.cpp`, and `docs/findings.md`:**
  - **Procedural texture protection & live updates:** `_D` sidecar replacement already skips procedural `UTexture` subclasses (`UFireTexture`, `UWaterTexture`, etc.) by exact class identity / realtime flags, and v0.3.4 tracks `UTexture::RealtimeChangeCount` (`0x128` Linux/Win64 v469f, `0xc8` Win32 v469f) so procedural texture frames always re-upload even when `CacheID`/`bRealtimeChanged` alone lag.
  - **Vertex fog on Gouraud polygons:** `ut99_469_win/UrGLRenderDevice.cpp:2535` (and `ut99_469_linux/UrGLRenderDevice.cpp:2510`) enforces `hasFog = (polyFlags & PF_RenderFog) && !(polyFlags & PF_Translucent)` on the Gouraud polygon path (and lets modulated surfaces fade toward `0.5`), matching stock OpenGLDrv (`findings.md:75`). Note that the tile path (`ut99_469_win/UrGLRenderDevice.cpp:2671`) sets `hasFog` without excluding translucent surfaces.
  - **`PF_NoSmooth` sampling:** `gl_backend.cpp:674` implements stock UT99 `PF_NoSmooth` (`GL_NEAREST` up close while preserving mipmaps in the distance).
  - **Detail textures & zone ambient status:** UT99 detail textures fade out at 380u / 90u (second octave) matching v469f (`findings.md:68, 99`; stock v436 OpenGLDrv never draws detail textures at all, `findings.md:114`). UT99's zone ambient ring (at most 8–10% around full-bright light spots) is documented as a **known, kept difference** (`findings.md:116`), not exact parity.
- **Caveat for future UT99 work:** Because `FractalTexture` subclasses have no mipmaps by engine design (only 1 mip level uploaded via `FTextureInfo`), any future UrGLDrv UT99 mipmap auto-generation path should verify it does not unnecessarily regenerate full mip chains every frame on `bRealtime` procedural textures unless explicitly configured.
