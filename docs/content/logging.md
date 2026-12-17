---
title: "Logging"
description: "Read and filter the local log, set its level, and check what it records."
---

Caudra logs each run by default to a rotating file on your machine.

| Reader | Use |
| --- | --- |
| `/logs` in the TUI | Follow live records, expand them, and filter with fuzzy matches |
| `caudra logs` in a shell | Pipe records to `jq` or copy them into a bug report after [checking for private data](#privacy) |
| Any file reader | Read one JSON record per line |

In `/logs`, the hint row shows the available [keys](/docs/commands/#logs).

| Control | Action |
| --- | --- |
| Mouse wheel | Scroll the page |
| Click the level in the footer | Cycle through levels |
| `/` | Filter by space-separated terms. Each term must match in order within the message, target, level, or an individual field. Letters need not be adjacent. For example, `provider retry` finds provider retries |
| `Tab` | Show only records that share the selected record's most specific ID, such as a tool call or turn ID |
| `w` | Wrap wide records to show all fields |
| Arrow keys | Scroll horizontally as in the [workbench editor](/docs/workbench/). The hint appears only when content extends beyond the view |

## Where the file lives

Caudra processes share a log file, so use `session_id` to distinguish records from concurrent sessions.

| Platform | Default path |
| --- | --- |
| Linux | `~/.local/state/caudra/logs/caudra.log` |
| macOS | `~/Library/Application Support/caudra/logs/caudra.log` |
| Windows | `%APPDATA%\caudra\logs\caudra.log` |

Rotated files sit alongside `caudra.log` as `caudra.1.log`, `caudra.2.log`, and so on. The highest number is the oldest. In [Configuration](/docs/configuration/#storage), `storage.max_log_bytes_mb` sets the rotation threshold and `storage.max_log_files` sets the file count to keep.

## What a record looks like

A log record identifies the source of an event and the work it belongs to.

```json
{
  "timestamp": "2026-09-09T14:22:07.418123Z",
  "level": "WARN",
  "target": "caudra::provider",
  "fields": {
    "message": "request failed, retrying",
    "event": "retry",
    "attempt": 3,
    "delay_ms": 4000,
    "status": 529
  },
  "spans": [{ "name": "turn", "session_id": "01J8...", "turn_id": 4 }]
}
```

| Field | What to look for |
| --- | --- |
| `target` | Filter Caudra events by `caudra::agent`, `caudra::provider`, `caudra::tool`, `caudra::mcp`, `caudra::permission`, or `caudra::session`. Other records, including dependency logs, carry the module path that wrote them, such as `reqwest::connect` |
| `fields.event` | What happened |
| `fields.outcome` | `ok`, `error`, `cancelled`, or `timeout` |
| `spans` | During a turn, `session_id` and `turn_id`. Tool calls add `tool` and `tool_use_id`. Filter by `tool_use_id` to follow one call through to its result |

Invalid JSON lines, such as a dependency's panic backtrace, appear unchanged as errors at every level.

## Level

`storage.log_level` in `caudra.toml` sets the file log level to `trace`, `debug`, `info` (default), `warn`, or `error`.

```toml
[storage]
log_level = "debug"
```

`RUST_LOG` overrides the setting for one run. It accepts the full [`tracing` filter syntax](https://docs.rs/tracing-subscriber/latest/tracing_subscriber/filter/struct.EnvFilter.html) to select individual targets:

```bash
RUST_LOG=caudra::provider=debug caudra
```

Limits:

- Even with `RUST_LOG`, Caudra excludes `debug` and `trace` for `hyper`, `hyper_util`, `reqwest`, `h2`, `h3`, `h3_quinn`, `quinn`, `quinn_proto`, and `rustls`. These lines can expose addresses the hub hides, including MCP servers.
- [Telemetry](/docs/telemetry/) ignores `RUST_LOG`.

## Privacy

By default, Caudra logs prompt length (`prompt_length`) and tool name, source, and duration. It omits prompt text, model output, and tool input.

Check the log before sharing it. The file includes full provider errors to explain failures, and a provider can echo your request in the error body. The collector gets only the status code.

With `telemetry.enabled` on, [telemetry opt-ins](/docs/telemetry/#what-does-not) add prompt text (`log_user_prompts`) or tool input (`log_tool_details`) to both the file and the collector. Use these only while debugging.

## Writing

A slow disk does not stall the agent.

- If the disk falls behind, Caudra drops the newest records. The `log records dropped` warning gives the count in `dropped`.
- Caudra writes pending records on clean exit and on panic.
- With `experimental.lua_plugins` on, experimental [Lua plugins](/docs/plugins/#development-loop) write to the same file with `caudra.log.info`, `caudra.log.warn`, and `caudra.log.error`.
