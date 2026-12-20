# Contributing to Instant Gallery

Thanks for your interest in Instant Gallery. Bug reports, feature ideas, and pull requests are all welcome.

## Before you start

- Questions and ideas: use [GitHub Discussions](https://github.com/sparsh-kamat/instant-gallery/discussions).
- Bugs: open a [bug report](https://github.com/sparsh-kamat/instant-gallery/issues/new?template=bug_report.yml).
- Features: open a [feature request](https://github.com/sparsh-kamat/instant-gallery/issues/new?template=feature_request.yml). For large changes, discuss the idea in an issue before writing code.
- Security problems: do not open a public issue. See [SECURITY.md](SECURITY.md).

## Build, test and lint

Build and run the app, and see the build section of the [README](README.md#build-from-source) for requirements and the long-path tip.

```
cargo run --release -p instant-gallery
cargo test --workspace
cargo clippy --workspace --all-targets
```

Clippy must report zero warnings before a pull request is merged.

## Project layout

- `crates/core`: media model, folder scan, SQLite index, timeline layout. No Windows APIs.
- `crates/win`: Windows shell thumbnails, WIC decoding, metadata, Explorer actions, Media Foundation video player.
- `crates/app`: Slint UI and wiring. The `.slint` files are in `crates/app/ui`.

## Coding expectations

- Keep Windows-specific code in `crates/win`. Do not add Windows APIs to `crates/core`.
- Add unit tests for logic in `crates/core`.
- Do not add new clippy warnings. Do not silence a lint without a short comment saying why.
- Keep pull requests small and focused on one change. Separate refactors from behavior changes.
- Match the existing style of the code around your change.

## Pull requests

1. Fork the repository and create a branch from `main`.
2. Make your change and run the tests and clippy.
3. Open a pull request. The template asks what changed, why, and how you tested it. Add screenshots for UI changes.

## Licensing

Instant Gallery is released under the [MIT + No Claude License (MITNC-1.0)](LICENSE). By submitting a contribution, you agree that it is released under the same license.
