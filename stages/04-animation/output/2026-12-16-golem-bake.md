# Golem bake verification, 2026-12-16

Staged `port-ut2004 --from unreal2 --golem-bake --golem-rules-uc` using the installed Unreal II and stock UT2004 data. Aida used `--golem-donor-agent MercFem` in tests and the full `MercFemAnimsAgent.gem` path in the CLI run.

| Character | Measured slots | Frames | Max position (UU) | Max rotation (degrees) |
|---|---:|---:|---:|---:|
| MarineMedium | 107 | 3,388 | 0.0000463 | 0.0000488 |
| SkaarjLight | 96 | 2,802 | 0.0000644 | 0.0000544 |
| Aida + MercFem | 95 | 3,289 | 0.0003594 | 0.0000462 |

All measured slots passed. The [schema and scope](../../../docs/ut2004-porting.md#reading-the-bake-report) describe exclusions. Tests also changed a serialized sequence's speed, phase and position separately and confirmed each failed the gate.

With the flag off, recursive binary comparison against a CLI built from `02afb48` matched every MarineMedium file, including the port report. SHA-256 of the PSA was `29a00e59eff98cba419030ee607f072d27594787e4150255dedca1c1fe13d310`. SHA-256 of the PSK was `5c823065d700532ded87370dc53c44178a92e94554fcc56e57ccded6a027787e`.

The ordinary UT2004 stock comparison still flags hand placement on all three bakes and vehicle seating on SkaarjLight and Aida. No game install was modified. The runtime package, gameplay, native compression and visual attachment check remain outside this test.
