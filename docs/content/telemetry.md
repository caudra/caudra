---
title: "Telemetry"
description: "Opt-in OpenTelemetry metrics and events, to a collector you run."
---

Caudra exports OpenTelemetry data only to endpoints you configure. Telemetry is off by default. The format and environment variable names follow Claude Code's telemetry, so you can reuse most dashboard settings.

## What gets exported

Caudra exports two signals independently.

| Signal | Contents | Setting |
| --- | --- | --- |
| [Metrics](#metrics) | Sessions, tokens, cost, lines changed, permission decisions, commits, pull requests, and active time | `metrics_exporter` |
| [Events](#events) | One OTLP log record per user prompt, API call, API error, tool result, and permission decision | `logs_exporter` |

## What does not

Caudra excludes model output, provider error bodies, and environment variables from telemetry. It neither generates a user ID nor supplies a user or organisation identity. Add team labels through `resource_attributes`.

These opt-ins add text to the exported events and the [local log](/docs/logging/#privacy) when telemetry is enabled. Use them only while debugging.

| Setting (off by default) | Adds |
| --- | --- |
| `log_user_prompts` | Prompt text |
| `log_tool_details` | Tool input, including full `shell` commands, `file_write` content, `file_edit` strings, and file paths |

## Quick start

To export both signals over gRPC, start your collector on port `4317` and add this to `caudra.toml`:

```toml
[telemetry]
enabled = true
metrics_exporter = "otlp"
logs_exporter = "otlp"
protocol = "grpc"
endpoint = "http://localhost:4317"
```

For HTTP, set `protocol = "http/protobuf"` and `endpoint = "http://localhost:4318"`. Caudra appends `/v1/metrics` and `/v1/logs` to a shared HTTP endpoint and uses per-signal HTTP endpoints as written.

Without a collector, set both exporters to `"console"` to write OTLP/JSON to the Caudra log file.

## How it works

A slow collector does not stall a turn. Caudra logs each failed export and reports counts of dropped measurements and events when it cannot keep up. See [Troubleshooting](#troubleshooting).

## Configuration

Environment variables override `[telemetry]` in `caudra.toml`, even when the file has a more specific setting. A project can turn telemetry off with `enabled = false` under `[telemetry]` in its `.caudra/caudra.toml`, and it can change nothing else. That counts for a terminal or a [headless run](/docs/headless/) that starts in the project. `caudra serve`, `caudra acp` and `caudra node` follow only your global `caudra.toml`.

```mermaid
flowchart TD
  A{Per-signal environment variable?} -->|yes| B[Use that variable]
  A -->|no| C{Generic environment variable?}
  C -->|yes| D[Use generic variable]
  C -->|no| E{Per-signal setting in file?}
  E -->|yes| F[Use per-signal setting]
  E -->|no| G[Check generic setting in file]
```

For example, `OTEL_EXPORTER_OTLP_ENDPOINT` overrides `metrics_endpoint` in the file. See [Configuration](/docs/configuration/#telemetry) for the keys, variables, types, and defaults.

| Setting | Rule |
| --- | --- |
| `OTEL_SDK_DISABLED=true` | Environment only. Turns telemetry off regardless of all other settings |
| Exporters | `otlp`, `console`, `none`, or a comma-separated mix. Caudra ignores duplicates |
| Protocol | `grpc`, `http/protobuf`, or `http/json` |
| Durations | Milliseconds, minimum 100 even for zero |
| Headers | A per-signal header replaces only the matching generic key. Unlike the OTLP specification, Caudra keeps the other generic headers |

To add headers and labels to the [quick start](#quick-start) configuration:

```toml
[telemetry.headers]
"x-api-key" = "secret"

[telemetry.resource_attributes]
team = "core"
env = "dev"
```

## Resource

Each export includes `service.name`, `service.version`, `telemetry.sdk.{name,language,version}`, `os.type`, and `host.arch`.

- `resource_attributes` adds keys and overrides matching defaults.
- `service_name` overrides `service.name` in `resource_attributes`. The default is `caudra`.

## Standard attributes

Every metric and event carries `terminal.type`.

| Attribute | Events | Metrics |
| --- | --- | --- |
| `session.id` | Always | `metrics_include_session_id`, on by default |
| `app.version` | Always | `metrics_include_version`, off by default |
| `event.name`, `event.sequence` | Name and counter to order events in the same nanosecond | Absent |

Each event record gives its time in `timeUnixNano`. Including session IDs or versions in metrics increases the number of time series.

## Metrics

All metrics are monotonic sums with delta temporality by default.

| Metric | Unit | Attributes |
| --- | --- | --- |
| `caudra.session.count` | | `start_type` = `fresh`, `resume`, `continue` |
| `caudra.token.usage` | tokens | `type` = `input`, `output`, `cacheRead`, `cacheCreation`, plus `model` and `provider` |
| `caudra.cost.usage` | USD | `model`, `provider` |
| `caudra.lines_of_code.count` | | `type` = `added`, `removed` |
| `caudra.tool.decision` | | `tool_name`, `decision` = `accept`/`reject`, `source` |
| `caudra.commit.count` | | |
| `caudra.pull_request.count` | | |
| `caudra.active_time.total` | s | `type` = `cli` |

Rules for reading the totals:

- `caudra.cost.usage` estimates money owed from model prices. Unpriced models and subscription turns contribute nothing. For subscription list prices, see `subscription_cost_usd` on `caudra.api_request` and [Token economy](/docs/token-economy/).
- `caudra.tool.decision` covers every tool. Claude Code counts only edit tools. The `source` is `rule`, `yolo`, `user_once`, `user_session`, `user_always`, or `user_abort` for an unanswered prompt.
- `caudra.active_time.total` runs from prompt acceptance until success or failure. Subagents share the parent's time and add no extra seconds. Caudra does not track keyboard idleness or report `type=user`.

## Events

Caudra exports events as `INFO` OTLP log records with attributes and an empty body.

| Event | Attributes |
| --- | --- |
| `caudra.user_prompt` | `prompt_length`, and `prompt` only with `log_user_prompts` |
| `caudra.api_request` | `model`, `provider`, `input_tokens`, `output_tokens`, `cache_read_tokens`, `cache_creation_tokens`, `cost_usd`, `subscription_cost_usd`, `duration_ms`, `stop_reason` |
| `caudra.api_error` | `model`, `provider`, `error`, `status_code`, `attempt`, `duration_ms` |
| `caudra.tool_result` | `tool_name`, `tool_source`, `success`, `duration_ms`, `error_type`, and `tool_input` only with `log_tool_details` |
| `caudra.tool_decision` | `tool_name`, `decision`, `source` |

Event details:

- `caudra.user_prompt` excludes subagent prompts because users did not write them.
- On `caudra.tool_result`, `duration_ms` includes the wait for permission. `error_type` groups failures by cause, independent of output text. Values are `timeout`, `not_found`, `permission_denied`, `invalid_input`, `cancelled`, and `error` for other failures. A stopped `shell` command reports `cancelled`. One that prints `not found` and exits nonzero reports `error`.
- On `caudra.api_error`, an HTTP failure reports the status code and a message such as `API error (429)`, without the provider's error body, which often repeats the request. Caudra errors such as stream timeouts appear verbatim.
- Events omit `request_id`.

## Verifying

A single prompt lets you check an [enabled exporter](#quick-start).

| Destination | Check |
| --- | --- |
| Local log | With `metrics_exporter = "console"`, run a prompt, quit, and look for `otel console export` |
| Collector | Look for `caudra.session.count` within one metrics interval (60 seconds by default). For a shorter test, set `metrics_interval_ms = 5000` |

## Troubleshooting

Caudra reports telemetry problems only in the [log file](/docs/logging/). Run `caudra logs -l warn` or open `/logs` in the TUI.

| Symptom | What to check |
| --- | --- |
| Nothing arrives | Check `enabled`, choose an exporter other than `none`, and look for `telemetry enabled` at startup |
| `telemetry disabled` | Fix the invalid setting. The log names the key, supplied value, and expected value |
| gRPC fails immediately | Port `4317` must accept cleartext h2c with prior knowledge. Otherwise switch to `protocol = "http/protobuf"` and port `4318` |
| `otel queue full, telemetry dropped` | Check `otel.dropped_measurements` and `otel.dropped_events`. If events outpace the collector, raise `logs_max_queue_size` or shorten `logs_interval_ms` |
| Prompt or tool input cut short | `content_max_length` defaults to 10 KB |
