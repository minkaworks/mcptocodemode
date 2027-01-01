# MCPtoCodeMode

An MCP server that sits in front of your other MCP servers. The model gets three tools, `search`, `describe` and `execute`, and calls your servers from a short JavaScript program. Only the program's result goes back into the conversation.

It is one native binary of about 5 MB, written in Rust.

```bash
curl -fsSL https://tools.minkaworks.com/mcptocodemode/install | sh
mcptocodemode demo    # offline comparison, no keys or config
mcptocodemode setup   # add it to your coding agents
```

You can also download a [release](https://github.com/minkaworks/mcptocodemode/releases) for Linux, macOS or Windows, or build it with `cargo install --git https://github.com/minkaworks/mcptocodemode`.

`setup` supports Claude Code, Codex, Cursor, Grok, OpenCode, Pi and Claude Desktop. It reuses the MCP servers they already have and writes nothing until you confirm. Restart the agents afterwards. Your existing servers stay visible to the agent until you [take them out](docs/agents.md#expose-only-three-tools).

## Example

Total the paid orders in a folder of JSON files:

```js
const listing = await filesystem.list_directory({ path: "/data/orders" });
const names = listing.content.split("\n").map((line) => line.replace("[FILE] ", ""));
const orders = await Promise.all(
  names.map(async (name) => JSON.parse((await filesystem.read_text_file({ path: `/data/orders/${name}` })).content)),
);
const paid = orders.filter((order) => order.status === "paid");
return { paid: paid.length, total: paid.reduce((sum, order) => sum + order.total, 0) };
```

Called directly, every file would enter the conversation. Here only `{ paid, total }` does. For one call with a short answer, calling the tool directly is simpler.

## Benchmarks

Claude Sonnet 5.5, three tasks, three runs each, seven servers with 55 tools. Measured in October 2026, before the Rust rewrite:

| | Plain MCP | MCPtoCodeMode |
| --- | ---: | ---: |
| Correct answers | 9 / 9 | 9 / 9 |
| Input tokens | 531,480 | 94,002 |
| Cost | $1.108 | $0.222 |
| Turns | 21 | 29 |
| Tool definitions in every prompt | 31,179 bytes | 2,996 bytes |

[REPORT.md](REPORT.md) has the method, the other results and the limits.

`serve` stays running for the whole agent session. With three servers configured it takes 6.0 MB idle and 9.5 MB after an `execute` (macOS arm64, 0.7.0). The Node.js releases took about 44 MB idle. Your stdio servers are separate processes and are not counted.

## How it works

- **`search`** finds methods by keyword and returns TypeScript signatures for the top results.
- **`describe`** returns the signatures of one server (`"notes"`) or one method (`"notes.get"`).
- **`execute`** runs JavaScript in which each server is a global: `await notes.get({ id: "1" })`. It returns the result, the `console.log` output and the methods called. Values on `state` survive to the next run.

The program runs in a QuickJS sandbox with no network, filesystem or credentials, so it reaches the world only through your MCP servers. The tools themselves are not restricted: one that sends email still sends it. [`--read-only`](docs/configuration.md#read-only-mode) refuses any method its server does not mark as read-only.

## Commands

| Command | What it does |
| --- | --- |
| `setup` | Add MCPtoCodeMode to the agents you pick. `--remove` takes it out. |
| `demo [--json]` | Run the offline mail comparison. |
| `doctor` | Check configuration without starting servers. |
| `list` | Connect to every server and print its methods. |
| `find <words>` · `index` | Search the official MCP registry, or download it for faster search. |
| `add <name>` · `remove <server>` | Add a registry server to your config, or remove one. |
| `login <server>` · `logout <server>` | Sign in to a remote server with OAuth, or sign out. |
| `serve` | Run the MCP server. Agents start this. |
| `sdk --out api.d.ts` | Write the TypeScript declarations for the sandbox. |

For a shorter name, symlink the binary as `cm`:

```bash
ln -s "$(command -v mcptocodemode)" ~/.local/bin/cm
```

## Documentation

- [Agents](docs/agents.md): manual setup for each agent
- [Configuration](docs/configuration.md): discovery, options, registry, OAuth, troubleshooting, limits
- [Specification](SPEC.md): the contract of the three tools and the sandbox
- [Contributing](CONTRIBUTING.md), [changelog](CHANGELOG.md), [support](SUPPORT.md), [security](SECURITY.md)

The crate also builds as a Rust library, without a stable API yet. The npm package is no longer updated; its last version is 0.6.1.

MIT licensed. The idea comes from [Cloudflare's Code Mode](https://blog.cloudflare.com/code-mode/). This project uses plain MCP, so it works with any MCP client.
