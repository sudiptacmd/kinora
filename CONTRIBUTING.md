# Contributing to Kinora

Thanks for helping. Bug reports, fixes, ideas and documentation improvements
are all welcome.

## Workflow

1. Open an issue first for anything larger than a small fix, so we can agree on the approach.
2. Fork, create a topic branch from `main`, and keep each pull request focused on one change.
3. Set up your machine following [docs/BUILDING.md](docs/BUILDING.md).
4. Before pushing, run what CI runs:
   ```sh
   cargo fmt --all -- --check
   cargo clippy --workspace --all-targets
   cargo test --workspace
   cargo deny check advisories bans licenses sources
   ```
5. Write clear commit messages (a short imperative summary, details in the body if needed) and describe what
   you tested in the pull request.

## Code guidelines

- `unsafe` is allowed only in `kinora-media` and `kinora-render`; every `unsafe` block needs a `// SAFETY:` comment.
- Warnings are errors in CI; keep clippy clean.
- New dependencies must pass `cargo deny` (see `deny.toml`) and should be justified in the pull request.
- Parsers for untrusted input (subtitles, playlists, images) need tests, and ideally fuzz targets.

## Licensing

Kinora is licensed under the [MPL-2.0](LICENSE). By contributing you agree that your contribution is
licensed under the same terms.

## Security issues

Do not file them publicly; see [SECURITY.md](SECURITY.md).
