#!/usr/bin/env python3
"""Review tools for `verify_ut2004_fx_client.py --lineup` films.

  lineup_review.py strips  <lineup.mp4> <out-dir> [frames-per-animation] [animations-per-sheet]
      One strip sheet per few animations (the band the row stands in, with
      the on-screen animation name), for reading a whole film in a few images.

  lineup_review.py compare <before.mp4> <after.mp4> <out.mp4>
      Both films stacked (before on top), each started at its first
      animation, so the same clip plays in both halves.

The film is 1280x720; the animation name is the client message at the
bottom left, the row stands in the middle band.
"""
from __future__ import annotations

import io
import subprocess
import sys
from pathlib import Path

import numpy as np
from PIL import Image

LABEL = "crop=220:30:0:578"     # where the animation name is drawn
BAND = (0, 210, 1280, 510)      # where the row stands


def segments(vid: Path) -> list[tuple[float, float]]:
    """(start, end) seconds of each stretch that shows one animation name."""
    raw = subprocess.run(["ffmpeg", "-loglevel", "error", "-i", str(vid), "-vf", f"fps=4,{LABEL},format=gray",
                          "-f", "rawvideo", "-"], capture_output=True, check=True).stdout
    d = np.frombuffer(raw, np.uint8).reshape(-1, 30, 220) > 200
    ch = [0]
    for i in range(1, len(d)):
        if (d[i] ^ d[ch[-1]]).sum() > 40 and (d[i] ^ d[i - 1]).sum() < 40:
            ch.append(i)
    segs = [(ch[i] / 4, (ch[i + 1] if i + 1 < len(ch) else len(d)) / 4) for i in range(len(ch))]
    return [(s, e) for s, e in segs if e - s >= 1.0 and d[int(s * 4) + 1].sum() > 30]


def grab(vid: Path, t: float) -> Image.Image:
    r = subprocess.run(["ffmpeg", "-loglevel", "error", "-ss", f"{t:.2f}", "-i", str(vid), "-frames:v", "1",
                        "-f", "image2pipe", "-vcodec", "png", "-"], capture_output=True, check=True).stdout
    return Image.open(io.BytesIO(r)).convert("RGB")


def strips(vid: Path, out: Path, per: int = 3, rows: int = 4) -> None:
    out.mkdir(parents=True, exist_ok=True)
    segs = segments(vid)
    w, h = BAND[2] - BAND[0], BAND[3] - BAND[1]
    for k in range(0, len(segs), rows):
        part = segs[k:k + rows]
        sheet = Image.new("RGB", (w, h * per * len(part)))
        for j, (s, e) in enumerate(part):
            for q in range(per):
                im = grab(vid, s + (e - s) * (q + 0.5) / per)
                y = (j * per + q) * h
                sheet.paste(im.crop(BAND), (0, y))
                if q == 0:
                    sheet.paste(im.crop((0, 575, 220, 610)), (0, y))
        sheet.save(out / f"strip_{k // rows:02d}.jpg", quality=88)
    print(len(segs), "animations ->", out)


def compare(before: Path, after: Path, out: Path) -> None:
    a, b = ([s for s, _ in segments(v)] for v in (before, after))
    if not a or not b:
        raise SystemExit("no animation names found")
    # The shift that lines up the most name changes (either film can have a
    # stray first stretch from before the row was staged).
    shift = max(((x - y) for x in a[:12] for y in b[:12]),
                key=lambda d: sum(any(abs(x - y - d) < 0.3 for y in b) for x in a))
    start_b = min(y for y in b if y + shift >= a[0] - 0.3 or y == b[-1])
    starts = [start_b + shift, start_b]
    half = "crop=1280:420:0:200,scale=960:-2,drawtext=text='{}':x=420:y=6:fontsize=24:fontcolor=white:box=1:boxcolor=black@0.6"
    subprocess.run(["ffmpeg", "-loglevel", "error", "-y",
                    "-ss", f"{starts[0]:.2f}", "-i", str(before), "-ss", f"{starts[1]:.2f}", "-i", str(after),
                    "-filter_complex",
                    f"[0:v]{half.format('BEFORE')}[a];[1:v]{half.format('AFTER')}[b];[a][b]vstack=shortest=1",
                    "-c:v", "libx264", "-preset", "veryfast", "-crf", "27", "-r", "24", "-pix_fmt", "yuv420p", str(out)],
                   check=True)
    print(out)


def main() -> None:
    a = sys.argv[1:]
    if len(a) >= 3 and a[0] == "strips":
        strips(Path(a[1]), Path(a[2]), *(int(x) for x in a[3:5]))
    elif len(a) == 4 and a[0] == "compare":
        compare(Path(a[1]), Path(a[2]), Path(a[3]))
    else:
        raise SystemExit(__doc__)


if __name__ == "__main__":
    main()
