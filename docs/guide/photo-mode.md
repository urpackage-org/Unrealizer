# Photo Mode

> **In testing.** This works on the files we've tried, but it hasn't been confirmed perfect. Check the results before you rely on them, and please [report problems](https://github.com/urpackage-org/Unrealizer/issues).

Photo Mode makes showcase pictures of anything the viewer opens: pick a pose, frame the shot, choose a background and lighting, add effects and a title, and save a PNG up to 16384 pixels wide. It renders with shadows, ambient occlusion (soft shading in creases), normal maps and shiny metal surfaces.

![Photo Mode with a character](img/18-photo-mode.png)

## Take your first picture

1. Open a character or weapon (double-click it in the Content Browser). Or right-click it and choose **📷 Open in Photo Mode**.
2. Open the **📷 Photo** tab on the right (or **Tools > 📷 Photo Mode**). The viewport becomes a live preview with the picture's exact shape.
3. Click a quick look, such as **Showcase**. It sets the background, lighting and effects in one go.
4. Drag in the viewport to turn the camera, scroll to zoom. The viewport camera is the photo camera.
5. Press **📸 Render** (the button shows the size, for example **📸 Render 1920×1080 PNG**). The picture is saved to `Documents/Unrealizer/renders/` and the Output Log shows the path.

The Render button stays visible at the bottom of the panel while you scroll the settings.

## Every setting

The panel is split into sections. Each starts from sensible defaults, so change only what you need.

**Quick looks.** Showcase, Neon, Sunset, Noir, Comic, Vapor and Retro. Each sets background, lighting and effects. Size, camera, pose, map and text stay as they are.

![The seven quick looks](../viewer/photo-styles.png)

**📐 Output.** The picture's size: 1080p, 1440p, 4K, square, 4:5 (Instagram portrait), story (9:16) or banner, or type your own. The **AA** drop-down (1× to 4×) renders larger and shrinks the result, which smooths jagged edges. **Save to** sets the folder.

**🎥 Camera.** Shot presets frame the subject for you: Front, Three-quarter, Side, Back, Hero (low angle, looking up), Overhead and Portrait. The lens slider goes from 14 mm (wide, dramatic) to 200 mm (telephoto, flat). 50 mm looks natural.

**🏃 Pose.** Use the animation bar under the viewport: pick an animation, pause, and drag the slider to the frame you want. The picture uses whatever pose is on screen.

**🖼 Background.** Spotlight, gradient, solid colour, a picture of your own, an HDRI panorama (a 360° photo in `.hdr`, `.exr` or `.jpg` that can also light the subject, using its sun as the main light), or transparent (for a PNG you can put on anything). You can also drop a picture onto the window while Photo Mode is open.

**🗺 Map backdrop.** **Load** a converted UT99 map (`.unr`) and the character stands on its floor at a player start, facing the way the start faces. **Next** steps through the map's player starts. Turn and **Nudge** fine-tune the spot. **✖ Remove map** takes it away.

**💡 Lighting.** Editor, Studio, Dramatic, Sunset, Neon, Moonlight or Flat, plus the main light's angle. Studio is a classic three-light setup: a key light, a soft fill, and a back light that outlines the edges. Untick **Shadows and ambient occlusion** for a flat, shadowless look.

**✨ Effects.** A colour look (Natural, Cinematic, Noir, Vintage, Synthwave, Toon cel shading, Retro pixels), bloom (glow around bright parts), a silhouette outline, vignette (darker corners), floor shadow, exposure, contrast, saturation and film grain.

**Text and logos.** **➕ Title** adds text anywhere on a 3×3 grid, with a drop shadow. **➕ Logo** adds a PNG logo with adjustable opacity. **✖ Remove** deletes one.

## Saving and reusing a setup

Every render also writes a `.json` recipe next to the PNG with the exact camera, pose and settings. At the bottom of the panel, type a file name and press **Save** to store the current setup without rendering; **Load** reads one back. Renders never overwrite each other: a second render is saved as `showcase-2.png`, and so on.

The same recipe works on the command line, which lets you render one setup for a whole folder of characters:

```
unrealizer render HumanFemaleA.ukx --asset MercFemaleB --recipe my-shot.json -o merc.png
```

All `render` options are in [Command line](command-line.md#render).

## Good to know

- Only skeletal characters can be posed. UT99's vertex-animated meshes render in their reference pose.
- A map backdrop uses the map's geometry and textures, not its own lights or skybox.
- Some models face sideways in their package. If a "Front" shot shows a side, turn the camera or use `--orbit` on the command line.
- Rendering needs a working graphics driver. On a server without a screen, Mesa's lavapipe (`mesa-vulkan-drivers` on Debian/Ubuntu) works for `unrealizer render`.

Technical details and the recipe format: [Photo Mode reference](../viewer/photo-mode.md).
