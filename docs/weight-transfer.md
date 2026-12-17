# Weight transfer (`transfer-weights`)

> **New, in testing.** Check the weights in the viewer or UnrealEd before you share a mesh.

`transfer-weights` copies skin weights from a rigged `.psk` onto another mesh and gives that mesh the same skeleton. Use it when two meshes don't share a UV layout: a new outfit on a stock body, a prototype character with broken weights, or a mixer part from another game.

```sh
unrealizer transfer-weights Body.psk Outfit.psk -o Outfit_rigged.psk
```

Both meshes must already be lined up in the same space and pose. The command prints how many points matched the source directly, how many were filled in, and how many kept the nearest bone because they sit on a loose piece with no close match.

| Option | Default | What it does |
| --- | --- | --- |
| `--max-distance` | `0.05` | Furthest a match may be, as a fraction of the target's size. |
| `--max-angle` | `45` | Largest angle between the two surfaces for a match. |
| `--allow-flipped` | off | Also match surfaces that face the other way. Only for meshes with flipped faces: it lets an inner thigh take the other leg's weights. |
| `--max-influences` | `4` | Most bones per vertex. UE1-UE3 use 4. |

## How it works

Each target point takes the weights of the closest point on the source only when that point is close and both surfaces face the same way. Every other point (armpits, between the legs, a coat that doesn't touch the body) gets weights that blend smoothly from its matched neighbours. The blend solves a small sparse system on the target mesh, on the CPU, in well under a second for game characters.

The method is from Rinat Abdrashitov, Kim Raichstat, Jared Monsen and David Hill, [Robust Skin Weights Transfer via Weight Inpainting](https://www.dgp.toronto.edu/~rinat/projects/RobustSkinWeightsTransfer/index.html) (SIGGRAPH Asia 2023). Unrealizer's version is written from the paper in Rust. Two changes suit old game meshes: the angle limit is 45 degrees instead of 30, and edge weights in the blend are kept positive so thin or obtuse triangles can't make weights ripple.

## Tested so far

Epic's PS2 UT99 characters share one rig, so each one's own artist weights are a ground truth. Copying one character's weights onto another and comparing with Epic's weights (`bench_ps2_weight_transfer` in `crates/unrealizer-core/src/convert/weight_transfer/mod.rs`):

| | Nearest point | `transfer-weights` |
| --- | --- | --- |
| Mean weight error (L1, 9 pairs) | 0.459 | 0.396 |
| Points whose main bone is wrong | 22.7% | 18.8% |
| Pairs improved | | 9 of 9 |

## In vertex-to-skeletal bakes

`convert --bake-skeletal ... --ref-rig <psk> --inpaint-weights` uses the same fill-in step for points with no trustworthy match on the reference rig. It is off by default: on the UT99 PC meshes with their PS2 reference rigs it made no clear difference, because those pairs share a UV layout and almost every point already matches. Set `UNREALIZER_BENCH_INPAINT=1` when running `bench_ut99_ps2_reference_pairs` to compare both.
