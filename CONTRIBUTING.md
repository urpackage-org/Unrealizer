# Contributing

Anyone can send a pull request. Thanks for helping.

## What we take right now

A feature freeze is on. We merge:

- Bug fixes: a file that won't open, a wrong conversion, a crash.
- Interface polish: anything confusing, hidden or broken in the viewer or CLI.
- Docs: typos, unclear steps, missing screenshots.
- Test reports: a game, platform or file that fails. Open a [bug report](https://github.com/urpackage-org/Unrealizer/issues/new/choose).

New features and new games wait until the freeze ends. Propose them in [Discussions > Ideas](https://github.com/urpackage-org/Unrealizer/discussions/categories/ideas?discussions_q=category%3AIdeas+sort%3Atop); upvotes decide what gets looked at first. [ROADMAP.md](ROADMAP.md) shows what's planned. Support for new games will come through a planned game extension system, so hold game PRs until it lands.

Not sure if something fits? Ask in [Discussions](https://github.com/urpackage-org/Unrealizer/discussions) before you start. Issues labelled [good first issue](https://github.com/urpackage-org/Unrealizer/labels/good%20first%20issue) are small and well scoped.

## Ground rules

1. Never commit game files: no packages (`.u`, `.utx`, `.ukx`, `.usx`, `.uax`, `.unr`, `.upk`, `.pak`, `.utoc`) and no assets converted from them.
2. No leaked builds or leaked source. Don't cite, copy or test against them. No AES keys or other game keys in code, tests, issues or PRs.
3. Test only with official game packages. Community mods are off limits because their creators haven't agreed to it.
4. Unrealizer is [GPL-3.0-or-later](LICENSE). By sending a PR you license your contribution under the same terms. Only send code you wrote or may relicense that way, and list any borrowed code in [CREDITS.md](CREDITS.md).
5. If a feature isn't fully confirmed, its docs say "in testing". Keep the [Feature status](README.md#feature-status) table accurate.
6. The viewer follows these interface rules (details in [docs/viewer/README.md](docs/viewer/README.md)):
   - double-click opens or plays;
   - right-click lists every action;
   - hovering says what double-click does;
   - Esc steps back.

## Build and test

You need Rust stable and Python 3.10+. Linux also needs a few viewer libraries; [docs/guide/contributing.md](docs/guide/contributing.md) lists them and explains the code layout.

Before you open a PR:

```
cargo fmt --all
cargo test --workspace
cargo clippy --workspace --all-targets   # don't add new warnings
```

`scripts/test-all` runs all of this plus script checks and headless viewer click-throughs, and reports what changed since your last run ([docs/testing.md](docs/testing.md)).

You don't need any games. Tests that read game files skip when the files aren't there, and CI runs without them. If you own the games, set `UNREALIZER_TEST_ASSETS=/path/to/samples` for the real-sample tests, or run `scripts/test-all local` to sweep your installed games. Game files stay on your machine: paste `--json` output and package names in issues instead.

## Pull requests

- One fix or topic per PR. Small PRs get merged faster.
- Branch from the latest `main` and keep it up to date. Before you open the PR, read the full diff (`git diff --stat origin/main...HEAD`): it should delete or revert nothing your change didn't ask for. The `PR guard` check fails PRs that are behind `main` or delete protected files.
- Say what was broken, what you changed, and how you tested it. Screenshots help for interface changes.
- Fix a bug with a test that would have caught it, when that's possible without game files.
- Update the docs your change touches.
- CI (format, build and tests on Linux and Windows, `cargo deny`, RustSec) must pass. First-time contributors wait for a maintainer to start CI.
- A maintainer reviews and merges. We may ask for changes or close PRs that fall outside the freeze.

## AI coding agents

AI-assisted PRs are welcome if you've read and tested what you send. Agents should follow [AGENTS.md](AGENTS.md).

## Conduct and security

Everyone here follows the [Code of Conduct](CODE_OF_CONDUCT.md). Report security problems privately as [SECURITY.md](SECURITY.md) explains, not in a public issue.
