# Unrealizer Fuzzing Harness (`cargo-fuzz`)

Standalone fuzzing workspace (excluded from the stable `Cargo.toml` workspace).
Run deep coverage-guided fuzzing on nightly Rust:

```bash
cargo install cargo-fuzz
cargo +nightly fuzz run package -- -max_total_time=60
cargo +nightly fuzz run containers -- -max_total_time=60
cargo +nightly fuzz run fuzz_ue45_mesh -- -max_total_time=60
cargo +nightly fuzz run fuzz_texture -- -max_total_time=60
cargo +nightly fuzz run fuzz_print -- -max_total_time=60
```

For quick deterministic fuzzing on stable Rust, run:

```bash
cargo test -p unrealizer-core --test fuzz_smoke --test proptest_parsers
cargo test -p unrealizer-print --test proptest_geometry
```
