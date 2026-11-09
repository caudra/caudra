---
title: "Telemetry"
description: "Opt-in OpenTelemetry metrics and events, to a collector you run."
---

Caudra can export OpenTelemetry metrics and events to a collector you run. It is
off by default. Once enabled, it sends data only to the endpoint you
configure.

The format and environment variable names match Claude Code's telemetry,
so an existing dashboard mostly works.

## What gets exported

Caudra exports two signals:

- Metrics count sessions, tokens, cost, lines changed, permission
  decisions, commits, pull requests, and time spent working.
- Events contain one OTLP log record per prompt, API call, API error, tool result
  and permission decision.

## What does not

- No prompt text or tool input, unless you enable `log_user_prompts` or
  `log_tool_details`. Tool input includes the full
  `shell` commands, `file_write` content, `file_edit` strings, and file paths. Only
  turn these on while debugging.
- No model output or provider error bodies. An API failure reports its
  status code because the body often repeats the request.
- No environment variables.
- No user or organisation identity. Caudra does not know your identity or
  generate an id for you. If you want team labels, add them through
  `resource_attributes`.

## Quick start

Run a collector on the usual ports, then add this to `caudra.toml`:

```toml
[telemetry]
enabled = true
metrics_exporter = "otlp"
logs_exporter = "otlp"
protocol = "grpc"
endpoint = "http://localhost:4317"
```

For HTTP instead of gRPC, set `protocol = "http/protobuf"` and
`endpoint = "http://localhost:4318"`.

Caudra appends `/v1/metrics` and `/v1/logs` to that endpoint, as the OTLP spec
requires. It uses a per-signal endpoint exactly as written.

Without a collector, set `metrics_exporter = "console"` to write everything
to the Caudra log file as OTLP/JSON instead.

## How it works

```
call sites --try_send --> bounded queues --> background task --> collector
   emit()                   events             aggregate
   (one atomic load         measurements       batch
    when disabled)                             retry
```

A call site does one relaxed atomic load. When telemetry is off, that is
the only operation. When it is on, the value goes into a bounded channel with
`try_send`. If the channel is full, Caudra drops the value and counts it, then
logs the count once per export interval. Exports run on a background task, so
a slow collector cannot stall a turn. Caudra records each failed export as a line
in the log file.

## Configuration

Every setting lives in the `[telemetry]` table of `caudra.toml` and also has a
matching environment variable. The environment variable takes precedence. The full
list of keys, their variables, types and defaults is in the generated
[Configuration](/docs/configuration/#telemetry) reference.

```toml
[telemetry]
enabled = true
metrics_exporter = "otlp"
logs_exporter = "otlp"
protocol = "grpc"
endpoint = "http://localhost:4317"

[telemetry.headers]
"x-api-key" = "secret"

[telemetry.resource_attributes]
team = "core"
env = "dev"
```

All durations are in milliseconds with a minimum of 100ms, so zero cannot make
the export loop run without a pause. Exporter values are `otlp`, `console`, `none`, or
a comma-separated mix. Repeated values are ignored. Protocols are `grpc`,
`http/protobuf` and `http/json`.

The environment-only setting `OTEL_SDK_DISABLED=true` turns
telemetry off regardless of other settings, so you can disable it across
a whole team without editing anyone's `caudra.toml`.

Per-signal settings like `metrics_endpoint` override the generic one, but only
within the same source: the environment always beats the config file, so a
generic endpoint set in the environment overrides a `metrics_endpoint` written
in `caudra.toml`.
Headers merge. A per-signal header replaces the generic one with the same key,
and the rest stay. This differs from the spec, where per-signal headers
replace the generic list outright.

`service_name` wins over a `service.name` key in `resource_attributes`. If
neither is set, the service is `caudra`.

## Resource

Every export carries `service.name`, `service.version`,
`telemetry.sdk.{name,language,version}`, `os.type` and `host.arch`, plus
anything you add through `resource_attributes`. Your attributes win if a
key collides.

## Standard attributes

Every metric and event carries `terminal.type`. Events also carry `session.id`,
`app.version`, `event.name` and `event.sequence`, a counter that orders events
emitted in the same nanosecond. The time of an event is on the record itself,
as `timeUnixNano`.

Metrics get `session.id` and `app.version` only when you ask for them, because
both multiply metric cardinality. `session.id` is on by default, `app.version`
is not.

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

`caudra.cost.usage` is an estimate from the model's price table. A model with no
published price contributes nothing. Turns covered by a subscription are left
out, because the metric tracks money owed. Their list price is on the
`caudra.api_request` event as `subscription_cost_usd`.

Claude Code counts decisions only for edit tools. Caudra's permission model
covers every tool, so `caudra.tool.decision` carries a `tool_name` and a
`source` saying where the decision came from: `rule`, `yolo`, `user_once`,
`user_session`, `user_always`, or `user_abort` when the prompt never got an
answer.

`caudra.active_time.total` measures how long the agent was working, from the
moment a prompt is accepted until the run ends, whether it succeeded or not.
There is no keyboard-idle tracking yet, so no `type=user`.

Subagents are excluded from this metric and from `caudra.user_prompt`. They run
inside their parent's time window, so counting them would make busy time exceed
elapsed time. Their prompts are not user-written and do not count as user prompts.

## Events

All events are OTLP log records at severity INFO. The payload is in
attributes, and the body is empty.

| Event | Attributes |
| --- | --- |
| `caudra.user_prompt` | `prompt_length`, and `prompt` only with `log_user_prompts` |
| `caudra.api_request` | `model`, `provider`, `input_tokens`, `output_tokens`, `cache_read_tokens`, `cache_creation_tokens`, `cost_usd`, `subscription_cost_usd`, `duration_ms`, `stop_reason` |
| `caudra.api_error` | `model`, `provider`, `error`, `status_code`, `attempt`, `duration_ms` |
| `caudra.tool_result` | `tool_name`, `tool_source`, `success`, `duration_ms`, `error_type`, and `tool_input` only with `log_tool_details` |
| `caudra.tool_decision` | `tool_name`, `decision`, `source` |

`duration_ms` on `caudra.tool_result` is elapsed time, including any wait
for your answer to a permission prompt.

`error_type` is a category (`timeout`, `not_found`, `permission_denied`,
`invalid_input`, `cancelled`, `error`) rather than the raw message, so you can
group errors by type. The failing tool chooses the category from the cause
of the failure, without using its output text. A `shell` command that
prints "not found" and exits non-zero is `error`, and a stopped one is
`cancelled`. A failure the tool cannot place is `error`.

`error` also avoids exposing the provider's error body, which often repeats your
request. An HTTP failure reports `API error (429)` plus the status
code. Errors raised by Caudra itself, like a stream timeout, are reported
verbatim.

There is no `request_id` because Caudra's providers do not expose response headers yet.

## Verifying

To check the console exporter, run Caudra with
`metrics_exporter = "console"`, run a prompt, quit, and look for
`otel console export` in the log file.

Against a real collector, `caudra.session.count` should appear within one metrics
interval (60 seconds by default). Shorten it while testing with
`metrics_interval_ms = 5000`.

## Troubleshooting

Telemetry problems never show up in the UI. They all go to the log file, so
start there. Run `caudra logs -l warn` or open `/logs` in the TUI, and see
[Logging](/docs/logging/) for the file itself.

**Nothing arrives.** Check that `enabled` is set and that an exporter is not
`none`. Caudra logs `telemetry enabled` at startup when it is actually on.

**`telemetry disabled` in the log.** A setting failed to parse. The message
names the key, the value it got, and what it expected.

**gRPC fails immediately.** Caudra speaks cleartext h2c with prior knowledge,
which is what collectors expect on port 4317. If yours does not, switch to
`protocol = "http/protobuf"` and port 4318.

**`otel queue full` warnings.** Events are produced faster than the collector
accepts them. Raise `logs_max_queue_size`, or shorten `logs_interval_ms` so
batches go out more often.

**Exports look truncated.** `content_max_length` caps prompt and tool input
text at 10 KB by default.

Related pages: [Configuration](/docs/configuration/#telemetry),
[Token Economy](/docs/token-economy/).
