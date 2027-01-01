# Benchmarks

Measured on 23 October 2026 on one macOS machine with the TypeScript code of that day, between 0.2.1 and 0.3.0. They have not been repeated with the Rust binary, except the mail comparison, which `mcptocodemode demo` runs. The scripts are in the history at tag [`v0.6.1`](https://github.com/minkaworks/mcptocodemode/tree/v0.6.1/scripts).

The upstream servers are seven [reference servers](https://github.com/modelcontextprotocol/servers) with 55 tools, pinned in [`mcptocodemode.reference.example.json`](mcptocodemode.reference.example.json).

## With a model

The same model did the same tasks with every tool exposed directly (plain MCP) and through MCPtoCodeMode. Answers were checked against fixtures. Tokens and cost are what OpenRouter reported, at temperature 0. Raw data: [`experiments/model-bench.json`](experiments/model-bench.json).

- **log**: count the `ERROR` lines in a 2,000-line log and give the last job number.
- **orders**: count and total the paid orders among 25 files.
- **mixed**: the latest commit subject from git and the text of one file.

Medians of three runs:

| Model | Task | Tokens in, plain | Tokens in, Code Mode | Turns, plain | Turns, Code Mode | Cost, plain | Cost, Code Mode |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Claude Sonnet 5.5 | log | 102,282 | 8,197 | 2 | 3 | $0.207 | $0.019 |
| Claude Sonnet 5.5 | orders | 48,432 | 13,365 | 3 | 4 | $0.108 | $0.033 |
| Claude Sonnet 5.5 | mixed | 26,446 | 11,323 | 2 | 3 | $0.055 | $0.025 |
| Claude Haiku 5.5 | log | 102,282 | 8,383 | 2 | 3 | $0.011 | $0.001 |
| Claude Haiku 5.5 | orders | 48,432 | 20,133 | 3 | 4 | $0.006 | $0.003 |
| Claude Haiku 5.5 | mixed | 26,446 | 11,331 | 2 | 3 | $0.003 | $0.001 |

Both setups answered all of these correctly, in about the same time. Code Mode usually spent one extra turn on `search`.

**mail**: count unread threads across three pages, then download a 150 KB image and pass it to another tool. One run each:

| Model | Setup | Correct | Turns | Tokens in | Tokens out | Cost | Time |
| --- | --- | :---: | ---: | ---: | ---: | ---: | ---: |
| Claude Sonnet 5.5 | Plain MCP | no | 6 | 307,882 | 14,002 | $0.756 | 79 s |
| Claude Sonnet 5.5 | MCPtoCodeMode | yes | 5 | 27,536 | 600 | $0.061 | 10 s |
| Claude Haiku 5.5 | Plain MCP | no | 7 | 521,815 | 131,631 | $0.551 | 381 s |
| Claude Haiku 5.5 | MCPtoCodeMode | yes | 6 | 20,019 | 849 | $0.002 | 8 s |

Through plain MCP the model has to write the image's base64 back out as an argument, and neither model did. In Code Mode the image stays in the host and the program passes a handle.

## Without a model

A script made the same upstream calls both ways and counted UTF-8 bytes. Raw data for the reference servers: [`experiments/reference-servers.json`](experiments/reference-servers.json).

| | Plain MCP | MCPtoCodeMode |
| --- | ---: | ---: |
| Tool definitions in the prompt, 1 server (16 tools) | 7,298 | 2,996 |
| Tool definitions in the prompt, 7 servers (55 tools) | 31,179 | 2,996 |
| Results of eight small mixed calls | 5,812 | 827 |
| Results of filtering a 2,000-line log | 129,977 | 402 |
| Results of reading 25 order files | 12,699 | 217 |
| Results of the mail task | 230,668 | 362 |

Code Mode pays for signatures when it asks for them: a `search` with an empty query returned 2,030 bytes, and describing all seven servers 32,907, about as much as putting every tool in the prompt.

It does not make upstream calls faster. Eight calls took a median of 1,721 ms directly and 2,040 ms in one `execute`, within the noise of the one network fetch among them.

## Limits

Four small tasks, two models, one catalog and one machine. This says nothing about long, open-ended work, other transports, or the effect of a provider's prompt cache.
