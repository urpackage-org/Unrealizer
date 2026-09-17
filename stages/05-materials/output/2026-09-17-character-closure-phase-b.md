# Character E2E Phase B — 2026-09-17

Poly flags + diffuse → PBR defaults on the MercFemaleA closure.

## Commands run

```
cargo test --workspace
cargo test -p unrealizer-core --test ue2_character_closure --test ue1_material
```

`cargo test --workspace` finished with 0 failures.

## Results

- Closure materials are `ir::material::IrMaterial` (stub type removed).
- `blend_mode_from_poly_flags` uses Unreal `EPolyFlags`: Masked 0x02,
  Translucent 0x04, Modulated 0x40, AlphaBlend 0x20000.
- MercFemaleA two slots: **Opaque**, roughness **0.8**, metallic **0.0**.
- `base_color_map` names: `MercFemaleABodyA`, `MercFemaleAHeadA`.
- `FidelityReport.defaulted` lists `roughness 0.8` and `metallic 0.0`.

## Limits

- No UE2 combiner tree / Shader evaluation — diffuse + flags only.
- No normal/roughness/metallic maps on these skins (none in source).
- Two-sided (`PF_TwoSided`) is recorded as a note; v1 still emits
  single-sided.
- Cooked Material `.uasset` payload remains a placeholder (Phase D).
