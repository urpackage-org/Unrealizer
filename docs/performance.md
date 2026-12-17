# Performance: what's done and what's next

What the v0.3.20 speed work changed, how it was measured, and the remaining ideas in rough order of value. Every change kept output identical: PNGs byte for byte, glTF/JSON equal after parsing.

## Done in v0.3.20

| PR | Change | Result (before → after) |
|----|--------|-------------------------|
| #94 | Photo post-processing on all cores, key-shadow readback only when used, AO cached per scene and pose, viewport skips unchanged frames | Showcase 1080p render 270 → 126 ms (RX 9070 XT) |
| #95 | Photo preview draws at half size while the shot changes, full size after 150 ms idle | Smoother dragging |
| #96 | Photo Render on a worker thread, floor shadow counted on the GPU, GPU meshes reused per model, mips built on loader threads, thin LTO release build | Renders 12–21% faster, 60 MB less memory |
| #97 | Buffered JSON writes, map texture search shares packages and decoded textures | UT2004 map export 1.06 → 0.60 s, UT99 0.48 → 0.11 s |
| #98 | UE3 compressed chunks decoded in parallel, PNG writes in parallel | UT3 map 1.17 → 0.61 s |
| #99 | Each process opens a search package once (skins were read once per mesh) | UT2004 Animations batch 5.9 → 3.8 s (16 jobs) |

## How to measure

- **Renders:** `unrealizer render` on a showcase recipe at 1080p and 4K, 3 runs each, median. Check byte identity against a `git worktree` of `main`.
- **Exports:** `/usr/bin/time -v unrealizer convert-map ...` for wall time and peak RSS. Compare outputs with a tree diff that parses JSON (key order is not stable, see below).
- **Batch:** `unrealizer batch` on UT2004 `Animations/` at `-j 16` and `-j 1`.
- **Profiles:** `perf record -g` needs `kernel.perf_event_paranoid` at 1 or lower. `strace -c -f` shows read volume; that is how the repeated skin reads were found.
- **Viewer:** offscreen with Xvfb and lavapipe (`mesa-vulkan-drivers`, `libxkbcommon-x11-0`), driven with `xdotool`. Lavapipe numbers are only good for before/after on the same machine.

## Next, ranked

### 1. Stop each batch worker reading the whole skin file

After #99 each `batch-package` child still reads `PlayerSkins.utx` (109 MB) once: about 9.5 GB across the UT2004 Animations batch. Without skins the batch floor is about 2.7 s against 3.8 s now.

Options:

- **mmap search packages.** `open_shared` maps the file instead of reading it. Pages are shared between workers through the page cache, and only touched exports are read. Cost: the package reader takes `&[u8]`, so this is mostly a type change at `SharedPackage`. Risk: a file changed during a run (rare; copy-on-read fallback if mapping fails).
- **Several packages per child.** Batch hands each child a list instead of one package, so a child reuses its open skins across packages. Keeps crash isolation per child but a crash now loses the whole list; the batch would need to retry the rest one by one.

mmap is the smaller change and helps single conversions too. Try it first.

### 2. mimalloc (tried, not merged)

Measured in #98, then removed:

- Single jobs 10–40% faster, `-j 1` batch 20.5 → 14.9 s.
- Peak memory +50% on maps, 2.5× on the UT99 map.
- `-j 16` batch slightly slower.

Possible middle ground: enable it only for the CLI single-job commands, or tune `MIMALLOC_PURGE_DELAY`/arena reset and re-measure. Needs a decision on whether memory or speed matters more for users on 8 GB machines.

### 3. Reproducible JSON key order

`.gltf` and `.json` outputs change key order between runs (hash map iteration). Output is correct but makes diffs and caching harder. Use `BTreeMap` or `IndexMap` in the serialised structs. No speed gain; makes every future comparison cheaper.

### 4. UT3 texture decode on one thread

UT3 maps now spend most of their time decoding DXT mips one texture at a time. Decoding textures in parallel (same pattern as `write_texture_pngs`) should cut UT3 map export further.

### 5. Lazy UE3 package decompression

UE3 packages decompress every chunk on open even when only a few exports are needed. Decompressing chunks on first access would help single-mesh exports from big map packages. Larger change: export reads would need to go through a chunk-aware reader.

### 6. Photo preview off the UI thread

#96 moved the final Render off the UI thread. The live preview still renders on it, at half size while dragging. On slow GPUs (or lavapipe, about 60 ms per frame) moving it to the worker would keep the panel responsive.

### 7. Output hashing in tests

The golden-render and sweep checks read back about 1.27 GB of output to hash it. Hashing while writing, or hashing only changed files, would shorten `scripts/test-all`.
