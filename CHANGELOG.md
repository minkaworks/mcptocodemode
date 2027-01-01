# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Fixed

- `setup --remove` takes MCPtoCodeMode out of OpenCode 2, which lists servers under `mcp.servers`, as well as out of `mcp`. It used to leave the entry and report success. When there is nothing to remove from the file, it now says so and counts the agent as failed.
- `doctor` reports an agent's own MCPtoCodeMode entry when the absolute path it runs is missing or not executable, names the config file, and suggests running `setup` again. It used to skip the entry and exit 0.

## [0.7.1] - 2027-01-01

### Changed

- The documentation describes the Rust binary only. `REPORT.md` keeps the results and says which version they measured, and `SECURITY.md` lists 0.7.x as the supported version.
- `search` with a `server`, `describe`, and `execute` wait only for the servers they use, instead of every server without cached tools. A server that does not answer no longer holds up the others for 60 seconds. `search` across every server still waits for all of them. A server that is still connecting is listed with `connecting: true`.
- `serve --registry` reads the local registry index when a search first needs it, instead of loading and rewriting it in every session. The first search also fetches what changed since the last sync and waits up to 2 seconds for it. With today's registry (about 105,000 servers), a session that never searches takes about 8 MB instead of more than 1 GB, and one that searched takes about 170 MB. A sync that finds nothing new no longer rewrites the file. The file format is unchanged.

### Fixed

- `describe`, `search` signatures and `cm sdk` resolve local `$ref`s (`#/$defs/...` and `#/definitions/...`) instead of showing `unknown`. Servers written in Python with nested Pydantic models send these. A type that refers to itself shows `unknown` where it repeats.
- A tool whose schema has `properties` next to `anyOf` or `oneOf` alternatives that only list required fields shows its parameters. It used to lose all of them.
- A config with a comment after a trailing comma is accepted.
- `describe`, `search` signatures and `cm sdk` show the fields of a parameter whose schema is an `allOf`, instead of `unknown`. Pydantic v1 writes one for a nested model with a default or description. A field that any part requires is required, and so is `input` when the whole schema requires a field.
- Reading a large answer from a remote server takes time in proportion to its size. The event stream parser searched the whole buffer again for every chunk that arrived.
- A call to a remote server fails at once when the server closes the response stream without an answer. It used to wait until the run timed out, which also lost the session's `state`. The call is not sent again. With legacy SSE, losing the stream now closes the connection, as intended.

### Removed

- `STANDARD.md` and the 0.5 launch and review notes in `docs/`. They stay in the git history.

## [0.7.0] - 2026-12-15

### Changed

- MCPtoCodeMode is a single native binary written in Rust instead of a Node.js package. `serve` takes about 6 MB idle instead of about 44 MB, starts in milliseconds, and needs no Node.js or npm. Install it with `curl -fsSL https://tools.minkaworks.com/mcptocodemode/install | sh`, `cargo install --git https://github.com/minkaworks/mcptocodemode`, or a binary from the GitHub release.
- The tools, their arguments and results, config discovery, the tool cache, the registry index, and the OAuth sign-ins in `~/.config/mcptocodemode/oauth` are unchanged. Existing configs and sign-ins keep working without logging in again.
- A server whose tools are cached starts when code first calls it, instead of in the background at startup. `--prewarm` restores the old behavior. `--lazy` is still accepted and changes nothing.
- `setup` configures agents to start the installed binary by its absolute path. `--npx` still writes `npx -y mcptocodemode`, which runs the last npm release.
- Messages that suggest a command say `mcptocodemode login` and `mcptocodemode add` instead of `npx mcptocodemode ...`.
- The binary answers to `cm` when started under that name, for example through a symlink.
- The sandbox runs QuickJS-ng through rquickjs instead of quickjs-emscripten. Limits, blob handles, `state`, and error shapes are the same. The text of JavaScript engine errors, such as syntax errors, can differ.

### Removed

- The npm package and its TypeScript library API. `mcptocodemode@0.6.1` stays on npm. The Rust crate exposes the same pieces (`CodeMode`, `UpstreamPool`, `CodeModeServer`) without a stability promise yet.
- The Node.js measurement scripts in `scripts/`. `REPORT.md` describes the 0.6 measurements; they are in the history at `v0.6.1`.

## [0.6.1] - 2026-11-26

### Changed

- The README says again that `setup` leaves the existing servers in place, so their tools stay visible until they are taken out. It also shows turns in the benchmark table and drops the claim that plain MCP needs one turn per file: the models read files in parallel.

## [0.6.0] - 2026-11-25

### Changed

- A tool whose name is a JavaScript keyword keeps it as its method name: `files.delete(...)`, not `files.delete_(...)`. Methods are properties, so only `constructor` and `prototype` still get a suffix. Code or `--allow` entries that use the old `_` name need the plain name.

### Fixed

- A failed tool call rejects with an `Error` inside the sandbox, so `catch (error) { error.message }` reads the message instead of `undefined`.
- `doctor` skips `node` or `bun` launching `dist/cli.js` or `src/cli.ts` of any checkout or install of this package, not only the copy running `doctor`. It still checks the package name, so an unrelated `cli.js` is not skipped.

## [0.5.1] - 2026-11-25

### Added

- Bun is a supported runtime. CI runs the tests with `bun test`, builds, and runs the offline demo on Bun.

### Changed

- The repository uses Bun instead of pnpm to install and run scripts. `bun.lock` replaces `pnpm-lock.yaml` and `package-lock.json`. The tests still run on Node 20, 22, 24, and 26.
- The build uses TypeScript 7.
- The README is shorter: setup, why, benchmarks, how it works, and commands. Per-agent configs and hiding upstream tools moved to `docs/agents.md`; discovery, options, read-only mode, the registry, OAuth, troubleshooting, and limits moved to `docs/configuration.md`.

### Fixed

- `doctor` also skips this package's source-style `bun .../cli.ts serve` and `bunx mcptocodemode serve` entries instead of reporting them as usable upstreams.

## [0.5.0] - 2026-10-26

### Added

- `cm demo` (or `pnpm demo` from source) runs a synthetic mailbox task through plain MCP and Code Mode without API keys or external services. It verifies both answers and prints returned bytes and upstream call counts. `--json` exposes the full measurement. The demo ships in the npm package.
- `cm doctor [--config file ...] [--json]` checks config parsing, unresolved environment variables, executable availability, working directories, and remote URL syntax without starting servers, contacting endpoints, or changing files. Reports omit command arguments, URLs, headers, environment values, and parser excerpts. Errors exit 1.
- `--version` prints the package version. `--help`, `-h`, and `<command> --help` show usage and exit successfully without running commands.
- Package smoke tests install the real tarball into a temporary directory and verify demo, doctor, help/version, failure exit codes, and all three tools through a stdio MCP client. CI runs package checks on Node 20, 22, 24, and 26.

### Fixed

- `doctor` identifies malformed discovered config files without printing parser excerpts, and mirrors POSIX command lookup when PATH is absent.
- `doctor` skips this package's source-style `node .../cli.js serve` entry, including common Node options such as `--enable-source-maps`, instead of reporting it as a usable upstream.
- `list` exits 1 if any upstream fails or there are no usable upstreams, while still displaying the working servers.
- Executable detection no longer treats a directory on PATH as an installed command.
- Setup and README explain that adding Code Mode does not hide upstream tools, and show how to preserve their definitions in a separate config before removing direct entries from an agent.

## [0.4.2] - 2026-10-23

### Changed

- The README opens with `setup`, lists every command in one table, keeps per-agent configs under By hand, explains the `[vendor]` and `[owns repo]` tags in `find`, and says that GitHub's remote server cannot use `login`.

## [0.4.1] - 2026-10-22

### Changed

- `find`, `add`, `index`, `login`, `logout`, and `remove` use the same framed output as `setup`. `find` shows each server as a block with a `[vendor]` or `[owns repo]` tag, how it runs, and what it needs, cut to the terminal width. `add` shows what gets saved and asks with the same Yes/No prompt. `index` shows its progress in place.

## [0.4.0] - 2026-10-22

### Added

- `mcptocodemode find <words>` searches the official MCP registry, from a local index when there is one. `mcptocodemode index` builds it, about 48,000 servers in a few minutes with progress, and later runs fetch only what changed. Without an index, `find` asks the registry directly and says so. A vendor's own server ranks first, by its verified namespace.
- `mcptocodemode add <name>` shows the publisher, the exact command, and the variables a registry server reads, asks for confirmation, and saves it to `~/.config/mcptocodemode/servers.json`. Discovery reads that file. Saved entries hold `${NAME}`, never values.
- `serve --registry` (or `CODEMODE_REGISTRY=1`): `search` adds `available` servers from the registry, and `codemode.install(name)` installs one after the person at the client confirms through MCP elicitation. It connects at once and is bound for the rest of the program. The run's clock stops while waiting for the answer. A client that cannot ask gets the `add` command instead.
- `mcptocodemode login <server>` signs in to a remote MCP server with OAuth (discovery, dynamic client registration, PKCE) through your browser and a loopback callback on `127.0.0.1:33418`, and keeps the registration and tokens in `~/.config/mcptocodemode/oauth/` with mode 0600. `serve` connects with them and refreshes them. It never opens a browser or registers a client itself: a server that needs a sign-in fails with the `login` command in the message. `logout <server>` forgets it. Installing a remote server that needs a sign-in saves it and names the command.
- `mcptocodemode setup`: an interactive installer that finds the coding agents on this machine (Claude Code, Codex, Cursor, Grok, OpenCode, Pi, Claude Desktop), lets you choose which ones to add MCPtoCodeMode to, offers read-only mode and the registry, shows what it will change, and asks before changing it. It uses each agent's own `mcp add` command, or edits the file after a `.mcptocodemode.bak` backup, and never rewrites a config with comments. `--remove` undoes it. `--agents`, `--yes`, and `--dry-run` work without a terminal.
- `mcptocodemode remove <server>` takes a server out of the config `add` writes and forgets its sign-in.
- `npm install -g mcptocodemode` also installs the short command `cm`. With `npx`, keep the full name.
- `UpstreamPool.add` connects a server while running. `RegistryClient`, `installServer`, and `confirmInstall` for library users.

### Fixed

- `mcptocodemode/package.json` can be imported or required, for tools that read the installed version.

## [0.3.0] - 2026-10-22

### Changed

- `execute` keeps one sandbox isolate for the session instead of a fresh one per call. `let` and `const` still end with each run. The `state` global, and anything else on `globalThis`, carries over, so one run can store threads and the next can filter them. A server named `state` becomes `state_`.
- When a run and all its calls succeed, `calls` has one entry per method with `count` and the summed `ms`. A failed run keeps one entry per call.
- The `execute` description asks for one program that looks methods up with `codemode.search` and `codemode.describe`, calls them, filters, and keeps on `state` what the next run needs. `search` no longer tells the model to `describe` before every `execute`. The three tool definitions are 2,996 bytes.
- `PROTOCOL_VERSION` is `0.2`.

### Added

- `serve --read-only` refuses calls to methods their server does not mark `readOnlyHint`, before they reach the server, and announces `execute` as read-only so agents like Codex run it without asking. `--allow server.method` and `--allow server.*` make exceptions. `CODEMODE_READ_ONLY=1` does the same as the flag. The library has `readOnlyPolicy`.
- Tool annotations from upstream servers are kept in the catalog and the tool cache.
- `execute` takes `reset: true` to start from an empty session. A run that times out, runs out of memory, or is interrupted also clears the session, and its error ends with `The session was cleared.`
- A second `execute` while one is running returns `Another execute is still running.` and leaves the session alone.
- Images, audio, and resource blobs from tools without `structuredContent` stay in the host as `{ $handle, type, mimeType }`. Passing that object in another call's arguments sends the base64 to that tool. The bytes never enter the sandbox, `logs`, `calls`, or the result. Handles last for the session, up to 8 MiB each and 32 MiB in all; past that the value is `omitted: true` as before.
- `CodeMode.close()`, `CodeMode.blobs`, `SandboxSession`, and `BlobStore` for library users. `UpstreamPool.call` and `valueFromToolResult` take the blob store.
- [REPORT.md](REPORT.md) has a Mail section from `scripts/measure-mail.mjs`: paginated search, large bodies, and an image passed between tools. `scripts/bench-model.mjs` has the same task as `BENCH_TASKS=mail`. With Claude Sonnet 5.5 and Haiku 5.5, plain MCP failed it and MCPtoCodeMode answered it, one run each.
- `scripts/bench-model.mjs` stops a run past `BENCH_MAX_RUN_COST` (default $1), and `BENCH_APPEND=1` adds to the results file instead of replacing it.

### Fixed

- An array of a union type renders as `(A | B)[]` instead of `A | B[]`.
- The agent's own entry for MCPtoCodeMode no longer shows up in `list` and `search` as a server that did not connect. A nested copy answers the handshake as `mcptocodemode`, the parent drops that entry, and the cache remembers it so the next start does not launch it.
- OpenCode's `{env:VAR}` placeholders expand.

### Added

- Discovery reads OpenCode (`~/.config/opencode/opencode.json[c]`, `opencode.json[c]`), Pi (`~/.pi/agent/mcp.json`, `.pi/mcp.json`, `~/.config/mcp/mcp.json`), and project `.codex/config.toml`. OpenCode's `mcp` map, `type: "local" | "remote"`, command arrays, and `environment` are accepted.
- The README has a setup for Claude Code, Codex, Grok, Cursor, OpenCode, Pi, and any other MCP client.
- A release workflow. Pushing a tag `vX.Y.Z` checks the version, the changelog, and the package contents, publishes to npm with provenance through trusted publishing, and creates the GitHub release from `CHANGELOG.md`. A prerelease tag such as `v0.3.0-rc.1` publishes under the npm tag `next` and takes its notes from `Unreleased`. The workflow stages the package on npm, and it goes live when a maintainer approves it.
- `scripts/release.mjs`, with `notes` to print a version's changelog section and `check` to verify a package before it publishes. CI runs `check` on every pull request.
- GitHub releases for 0.1.1, 0.2.0, and 0.2.1.
- Signatures in `describe`, `search`, and `mcptocodemode sdk` show what a method resolves to, from the tool's `outputSchema`, instead of `Promise<unknown>`. Protocol methods have their own return types. With the reference servers, 28 of 55 tools declare one.
- MCP tool annotations: `search` and `describe` are read-only and idempotent, `execute` may write. Codex approves the first two without asking.
- `scripts/bench-model.mjs` runs the same tasks through a model twice, with every tool exposed directly and through MCPtoCodeMode, and records turns, tokens, cost, and a per-turn trace. It uses OpenRouter.

### Changed

- The `execute` description tells the model to compute its answer in the code, that a method resolves to the value in its signature and not to the `{ ok, result }` envelope, and to sample a `Promise<unknown>` value before returning it.
- The tool cache format is 3. Entries written by 0.2.x are ignored once and rewritten with output schemas and annotations.
- Repository standard revision 2: a Releases section, the package check in CI, and SHA pins for a workflow that publishes.

## [0.2.1] - 2026-10-22

### Fixed

- The `mcptocodemode` command is kept when the package is published with npm 11, which drops a `bin` path written as `./dist/cli.js`.

### Changed

- Vitest 4.1.12 for development, which closes two advisories in `@vitest/mocker`. The published package does not include Vitest.

## [0.2.0] - 2026-10-22

### Added

- `serve` caches each server's tool list. On the next start a cached server is searchable and describable at once and connects in the background. `--lazy` waits for the first call instead, and `--no-cache` or `CODEMODE_CACHE=0` turns the cache off. `mcptocodemode list` refreshes it.
- The top three `search` hits carry their TypeScript signature, so `execute` can often follow without a `describe`.
- `UpstreamPool.start`, `fileCache`, and `defaultCacheDir` for library users. `createCodeModeServer` takes a `ready` promise.
- [REPORT.md](REPORT.md) measures startup the way an MCP client sees it.

### Changed

- `serve` answers the MCP handshake before the servers have connected. `search`, `describe`, and `execute` wait for the servers that have no cached tool list.
- The `execute` description tells the model that independent calls run concurrently with `Promise.all`.
- The README leads with the use case, the benchmarks, and the one-line setup.

## [0.1.1] - 2026-10-22

### Fixed

- `serve` no longer launches itself without end when a client config it discovers lists mcptocodemode. A nested copy exits and that entry is skipped.
- A run that ends while a tool call is still in flight, such as `notes.list(); return 1`, no longer aborts the whole process.
- `execute` accepts an already-invoked IIFE and a bare expression such as `(await notes.list()).length`.
- `mcptocodemode sdk` writes a declaration file that TypeScript parses. Protocol methods nest under `resources` and `prompts`.
- The server and client report the package version instead of a fixed `0.1.0`.

### Changed

- Upstream servers connect in parallel. A server that does not answer within 60 seconds is recorded as failed and the others load.

### Added

- Discovery reads the servers Claude Code stores for the current project in `~/.claude.json`, which is where `claude mcp add` puts them by default.
- [REPORT.md](REPORT.md) measures prompt growth server by server, a large result filtered in the sandbox, and a 25-call fan-out.
- `npm pack` and `npm publish` rebuild `dist/` from a clean directory.
- Repository standard in `STANDARD.md`, and the community files, editor defaults, issue forms, Dependabot config, and CI workflow that revision 1 requires.

## [0.1.0] - 2026-10-22

### Added

- An MCP server that advertises `search`, `describe`, and `execute`, in front of any number of upstream MCP servers.
- stdio, streamable HTTP, and SSE transports. A server that fails to connect is skipped. The others still load.
- `resources.list`, `resources.read`, `resources.templates`, `prompts.list`, and `prompts.get` on every connected namespace.
- Config readers for the native server list, `mcpServers`, VS Code, and Grok or Codex TOML, plus discovery of local MCP configs when `--config` is omitted.
- A QuickJS sandbox. Limits and the guest-visible surface are in [SPEC.md](SPEC.md).
- A reference config for the official servers in [modelcontextprotocol/servers](https://github.com/modelcontextprotocol/servers).
- [REPORT.md](REPORT.md) and `pnpm measure`, comparing flat MCP, an inline SDK, and progressive Code Mode.

[Unreleased]: https://github.com/minkaworks/mcptocodemode/compare/v0.7.1...HEAD
[0.7.1]: https://github.com/minkaworks/mcptocodemode/compare/v0.7.0...v0.7.1
[0.7.0]: https://github.com/minkaworks/mcptocodemode/compare/v0.6.1...v0.7.0
[0.6.1]: https://github.com/minkaworks/mcptocodemode/compare/v0.6.0...v0.6.1
[0.6.0]: https://github.com/minkaworks/mcptocodemode/compare/v0.5.1...v0.6.0
[0.5.1]: https://github.com/minkaworks/mcptocodemode/compare/v0.5.0...v0.5.1
[0.5.0]: https://github.com/minkaworks/mcptocodemode/compare/v0.4.2...v0.5.0
[0.4.2]: https://github.com/minkaworks/mcptocodemode/compare/v0.4.1...v0.4.2
[0.4.1]: https://github.com/minkaworks/mcptocodemode/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/minkaworks/mcptocodemode/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/minkaworks/mcptocodemode/compare/v0.2.1...v0.3.0
[0.2.1]: https://github.com/minkaworks/mcptocodemode/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/minkaworks/mcptocodemode/compare/v0.1.1...v0.2.0
[0.1.1]: https://github.com/minkaworks/mcptocodemode/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/minkaworks/mcptocodemode/releases/tag/v0.1.0
