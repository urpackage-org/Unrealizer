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
cargo run -p unrealizer-cli -- export <pkg> -o out.gltf  # Character (UE1-3) -> glTF
cargo run -p unrealizer-cli -- export-mesh <pkg> -o out.fbx  # UE2 StaticMesh -> FBX
cargo run -p unrealizer-cli -- export-texture <pkg> [obj] -o out.png  # Texture -> PNG/TGA/EXR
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

---

## Karpathy Coding Principles

> Derived from Andrej Karpathy's observations on LLM coding pitfalls ([multica-ai/andrej-karpathy-skills](https://github.com/multica-ai/andrej-karpathy-skills)). These four principles supplement the project-specific rules above.

### 1. Think Before Coding
**Don't assume. Don't hide confusion. Surface tradeoffs.**
- State your assumptions explicitly. If uncertain, ask.
- If multiple interpretations exist, present them — don't pick silently.
- If a simpler approach exists, say so. Push back when warranted.
- If something is unclear, stop. Name what's confusing. Ask.

### 2. Simplicity First
**Minimum code that solves the problem. Nothing speculative.**
- No features beyond what was asked.
- No abstractions for single-use code.
- No "flexibility" or "configurability" that wasn't requested.
- No error handling for impossible scenarios.
- If you write 200 lines and it could be 50, rewrite it.

Ask yourself: "Would a senior engineer say this is overcomplicated?" If yes, simplify.

### 3. Surgical Changes
**Touch only what you must. Clean up only your own mess.**
- Don't "improve" adjacent code, comments, or formatting.
- Don't refactor things that aren't broken.
- Match existing style, even if you'd do it differently.
- If you notice unrelated dead code, mention it — don't delete it.
- Remove imports/variables/functions that YOUR changes made unused.
- Don't remove pre-existing dead code unless asked.

The test: Every changed line should trace directly to the user's request.

### 4. Goal-Driven Execution
**Define success criteria. Loop until verified.**
- "Add validation" → "Write tests for invalid inputs, then make them pass"
- "Fix the bug" → "Write a test that reproduces it, then make it pass"
- "Refactor X" → "Ensure tests pass before and after"

For multi-step tasks, state a brief plan:
```
1. [Step] → verify: [check]
2. [Step] → verify: [check]
3. [Step] → verify: [check]
```

Strong success criteria let you loop independently. Weak criteria ("make it work") require constant clarification.

---

## Agent Skills

> Installed globally at `~/.claude/skills/`. Invoke by name in any session.
> Source repos: [mattpocock/skills](https://github.com/mattpocock/skills), [obra/superpowers](https://github.com/obra/superpowers), [garrytan/gstack](https://github.com/garrytan/gstack)

### Before Any Task
Check for relevant skills before starting work. See `using-superpowers` for the full rule.

### Planning & Design
- `/grill-with-docs` — Requirements grilling + domain model building (mattpocock)
- `/brainstorming` — Socratic design refinement (superpowers)
- `/gstack-office-hours` — Product interrogation with forcing questions (gstack)
- `/gstack-autoplan` — Auto-generate implementation plan (gstack)
- `/writing-plans` — Break work into 2-5 min tasks (superpowers)

### Implementation
- `/tdd` — Red-green-refactor TDD loop (mattpocock)
- `/test-driven-development` — RED-GREEN-REFACTOR enforcement (superpowers)
- `/implement` — Build from spec with TDD (mattpocock)
- `/gstack-ship` — Tests → PR → merge workflow (gstack)

### Debugging
- `/diagnosing-bugs` — Systematic bug diagnosis (mattpocock)
- `/systematic-debugging` — 4-phase root cause process (superpowers)
- `/gstack-investigate` — Root cause debugging (gstack)

### Code Quality
- `/code-review` — Two-axis code review (mattpocock)
- `/requesting-code-review` — Pre-review checklist (superpowers)
- `/gstack-review` — Pre-landing PR review (gstack)
- `/gstack-cso` — OWASP + STRIDE security audit (gstack)

### Architecture
- `/improve-codebase-architecture` — Scan for deepening opportunities (mattpocock)
- `/codebase-design` — Module design discipline (mattpocock)
- `/domain-modeling` — Build shared project vocabulary (mattpocock)

### Workflow
- `/to-spec` — Turn conversation into a spec (mattpocock)
- `/to-tickets` — Break plan into tickets (mattpocock)
- `/triage` — Move issues through state machine (mattpocock)
- `/using-git-worktrees` — Parallel development branches (superpowers)
- `/finishing-a-development-branch` — Merge/PR decision (superpowers)

### Security & Safety
- `/gstack-freeze` — Code freeze protection (gstack)
- `/gstack-guard` — Guard against unwanted changes (gstack)
- `/verification-before-completion` — Ensure it is actually fixed (superpowers)

