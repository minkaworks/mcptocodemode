# Contributing

This repository follows the [minkaworks repository standard](STANDARD.md), revision 2. Exceptions: the Node.js rules for CI and publishing map to a Rust crate released as GitHub binaries, as the standard's "This repository" section describes.

## License

A contribution is licensed under the MIT license in [LICENSE](LICENSE).

## Setup

Install stable Rust with [rustup](https://rustup.rs/). The crate uses edition 2024.

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

That is the whole gate, and CI runs the same three commands on Linux, macOS and Windows. The tests need no network and no credentials. Their MCP servers are built into the binary: `mcptocodemode test-fixture tiny|self|silent|exit` for stdio, `demo-upstream` for the notes demo, and an in-process mail server for `demo`. `tests/protocol_e2e.rs` starts the built binary over stdio and compares the full exchange with `tests/golden/serve_notes.txt`.

`cargo run -- serve --config mcptocodemode.config.example.json` starts the notes demo. `cargo run -- demo --json` prints the offline mail measurement.

`cargo build --release` writes `target/release/mcptocodemode`, built for size: `opt-level = "s"`, LTO, one codegen unit, stripped. To try it as `cm`, symlink it under that name.

Source layout: `src/main.rs` is the CLI. `src/mcp/` is the MCP JSON-RPC layer (stdio, Streamable HTTP, legacy SSE, in-memory) written for wire parity with the TypeScript SDK the 0.6 releases used. `src/sandbox.rs` runs QuickJS through rquickjs on one thread per session. `src/upstream.rs` connects to upstream servers, `src/oauth.rs` signs in to remote ones, and `src/registry.rs` reads the MCP registry.

## Changes

- Write committed prose and commit subjects in English. Use an imperative subject. Explain why in the body when the diff does not.
- Update [SPEC.md](SPEC.md) in the same change when `search`, `describe`, or `execute` changes.
- Add an `Unreleased` entry to [CHANGELOG.md](CHANGELOG.md) when a user of the server, the crate, or the repository can observe the change.
- Keep secrets, `.env` files, and private MCP configs out of the diff. Examples use placeholders such as `${TOKEN}`.
- The server advertises three tools. A fourth tool is a change to `SPEC.md` and the pull request says why.

## Pull requests

Use the pull request template. CI runs `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo test --locked` and the offline demo on Ubuntu, macOS and Windows, and checks that the version in `Cargo.toml` has a `CHANGELOG.md` section.

## Releases

1. In one commit on `main`, set `version` in `Cargo.toml` (and `Cargo.lock`, which `cargo build` updates) and move the `Unreleased` entries into a dated `## [X.Y.Z] - YYYY-MM-DD` section, with its compare link at the bottom of `CHANGELOG.md`.
2. The gate above passes locally.
3. `git tag -a vX.Y.Z -m vX.Y.Z && git push origin vX.Y.Z`.

[`.github/workflows/release.yml`](.github/workflows/release.yml) checks that the tag is on `main` and matches the version and the changelog, creates the GitHub release from that changelog section, builds `mcptocodemode-<target>.tar.gz` (`.zip` on Windows) for `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `x86_64-apple-darwin`, `aarch64-apple-darwin` and `x86_64-pc-windows-msvc`, smoke-tests each native build, and uploads them with `SHA256SUMS`. Rerunning it for a tag keeps the release and replaces the assets. The install script at `tools.minkaworks.com` is published separately from these assets.

A prerelease version such as `0.8.0-rc.1` makes a GitHub prerelease and skips the dated-section check.

The npm package is no longer published. Do not run `npm publish`.

## Conduct and vulnerabilities

Behavior in issues and pull requests is [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md). A vulnerability goes through [SECURITY.md](SECURITY.md), not through a pull request.
