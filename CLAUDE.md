# Unrealizer

Universal Unreal Engine asset conversion tool (UE1 through UE5).

## Project structure

This project uses ICM (Interpretable Context Methodology) for AI-assisted development.

- Start at `CONTEXT.md` to find the right development stage
- Read `IDENTITY.md` for a full workspace map
- Stage contracts live in `stages/01-foundation/` through `stages/08-integration/`
- Shared config in `_config/` (conventions, glossary, format versions, prior art)
- Rust source code in `crates/` (unrealizer-core, unrealizer-cli)

## Key commands

```
cargo build                    # Build all crates
cargo test                     # Run all tests
cargo run -p unrealizer-cli -- info <package>   # Dump package metadata
cargo run -p unrealizer-cli -- list <package>   # List package exports
cargo run -p unrealizer-cli -- convert <src> --target ue4 -o <out>  # Convert
```

## Reference projects

When implementing format parsing, consult:
- UEViewer (gildor2/UEViewer) for UE1-3 formats
- CUE4Parse (used by FModel) for UE4/5 formats

Cross-reference table in `_config/prior-art.md`.

## Development workflow

Follow ICM stages sequentially. Each stage's `CONTEXT.md` defines:
- **Inputs**: what to read before starting
- **Process**: numbered steps to follow
- **Outputs**: what to produce
- **Audit**: pass/fail criteria
