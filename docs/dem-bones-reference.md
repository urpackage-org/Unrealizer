# dem-bones reference benchmark

Unrealizer turns UE1 vertex animation into bones and skin weights with its own solver (`convert/vertex_to_skeletal`). EA's [dem-bones](https://github.com/electronicarts/dem-bones) (BSD-3-Clause) solves the same problem and is a well-known reference, so a test scores our results against it. Nothing from dem-bones ships with Unrealizer; the test fetches and builds it locally.

dem-bones gets the same bone count but no bone hierarchy and no fixed bone lengths. Its error is a lower bound for plain linear blend skinning; a game skeleton isn't expected to match it.

## Run it

You need a C++17 compiler, git and your own UT99 install.

```sh
DEM_BONES_DRIVER=$(scripts/dem-bones/run.sh) \
UNREALIZER_UT99_SYS="<UT99>/System" \
cargo test --release -p unrealizer-core bench_dem_bones_reference -- --ignored --nocapture
```

`run.sh` clones dem-bones and Eigen into `~/.cache/unrealizer-dem-bones` and builds `scripts/dem-bones/driver.cpp`. The test bakes five stock UT99 characters (Soldier, SGirl, Commando, FCommando, TSkM) with the GameReady and HighFidelity presets, then gives dem-bones each preset's bone count.

## Results (2026-12-17)

Mean / 95th percentile / max error over every vertex of every frame, in Unreal units:

| Character | GameReady (26 bones) | dem-bones (same count) | HighFidelity (47-49 bones) | dem-bones (asked for the same count) |
| --- | --- | --- | --- | --- |
| Soldier | 0.55 / 1.49 / 8.1 | 0.35 / 1.03 / 4.7 | 0.20 / 0.53 / 4.5 | 0.25 / 0.75 / 3.4 (41 bones) |
| SGirl | 0.60 / 1.63 / 19.7 | 0.25 / 0.73 / 7.6 | 0.15 / 0.39 / 3.7 | 0.21 / 0.65 / 4.8 (36 bones) |
| Commando | 0.55 / 1.59 / 16.2 | 0.34 / 0.97 / 7.4 | 0.13 / 0.33 / 3.9 | 0.25 / 0.72 / 7.0 (34 bones) |
| FCommando | 0.76 / 2.26 / 15.8 | 0.31 / 0.94 / 9.3 | 0.18 / 0.48 / 8.6 | 0.29 / 0.90 / 6.0 (28 bones) |
| TSkM | 0.82 / 2.67 / 15.0 | 0.39 / 1.17 / 6.5 | 0.22 / 0.63 / 5.3 | 0.27 / 0.81 / 6.8 (44 bones) |

What it shows:

- HighFidelity beats dem-bones on mean and 95th-percentile error for all five characters. dem-bones stopped short of the requested bone count, so it had fewer bones to work with.
- GameReady is 1.6 to 2.4 times dem-bones' mean error at the same bone count. Part of that is the price of a real game skeleton (hierarchy, fixed bone lengths). The worst frames are the bigger gap: 15 to 20 units against dem-bones' 6 to 9 on four of the five. Those frames are the next thing to look at.
