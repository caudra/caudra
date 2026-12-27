---
title: "Structured answers"
description: "Get answers that match a JSON Schema: --json-schema, --bare for one request without tools, and caudra batch for thousands."
---

A structured answer is a JSON object that matches a schema you supply. Use one to grade, label, or extract data from a script with the provider accounts you signed in to in Caudra.

| Command | What it sends |
| --- | --- |
| [`caudra --print --json-schema`](#answers-from-the-full-agent) | A full agent run with tools. Only the final answer has to match. |
| [`caudra --print --bare`](#bare-mode) | One request that holds your system prompt, your message, and your schema |
| [`caudra batch`](#caudra-batch) | One bare request per line of a JSONL file |

Snippets and apps make the same bare request with [`models.structured`](/docs/code/#structured-model-calls) and [`ctx.models`](/docs/apps/#models).

Every request keeps to the [limits](/docs/spaces/limits/) of its space and counts in the budget of that space. `--bare` and `caudra batch` work in the space that [a session in the same folder](/docs/spaces/#which-space-a-session-works-in) would work in.

## Schemas

`--json-schema` takes a file or the JSON Schema itself. The provider constrains the answer to the schema while the model writes it, and Caudra checks the answer again when it arrives. [Provider support](#provider-support) lists the providers that take one.

```json
{
  "type": "object",
  "properties": {
    "label": { "type": "string", "enum": ["bug", "feature", "question"] },
    "reason": { "type": "string" }
  },
  "required": ["label", "reason"],
  "additionalProperties": false
}
```

- The root must have `"type": "object"`.
- Set `additionalProperties` to `false` on every object, and list every property under `required`. OpenAI refuses a schema without them, and Anthropic refuses one without `additionalProperties`. Other servers can be less strict.
- Caudra sends the schema unchanged. When the provider does not support part of it, the command fails with the provider's message.
- Caudra never downloads what a `$ref` names.

## Bare mode

`--bare` sends one request without tools, MCP servers, instruction files, memory, skills, or Caudra's system prompt:

```bash
caudra -p --bare -m anthropic/claude-opus-5-6 --effort high \
  --system-prompt "$RUBRIC" --json-schema schema.json \
  --output-format json --prompt "$ITEM"
```

`--bare` needs `--print` and works with these flags. Any other flag is an error.

| Flag | Effect |
| --- | --- |
| `--prompt`, `--image` | The user message. Piped stdin is appended to `--prompt`. |
| `--system-prompt`, `--append-system-prompt` | The system prompt. With both, Caudra joins them with a blank line. With neither, the request has none. |
| `-m`, `--account` | The [model and provider account](/docs/cli/#shared-flags-detail) |
| `--space` | The [space](/docs/spaces/#which-space-a-session-works-in) to work in, instead of the one of the folder |
| `--json-schema` | The [schema](#schemas) of the answer |
| `--effort`, `--thinking` | How much the model [thinks](#effort-and-thinking) |
| `--output-format` | `text` (default) or `json` |
| `--include-reasoning` | Adds the provider's summary of the model's reasoning to the JSON result |
| `--dry-run` | Prints the request body as JSON and sends nothing |
| `--ephemeral` | No effect, because `--bare` never saves a session |

Caudra saves no session, history, or memory for a bare request. It adds the tokens and cost to [`/usage`](/docs/token-economy/#lifetime-spend) under the `structured` purpose, without the prompt or the answer.

Claude Code has a `--bare` flag too. Its version keeps tools and does not accept a Claude subscription. Caudra's version sends no tools and accepts subscriptions.

### JSON result

With `--output-format json`, `--bare` prints one object:

```json
{"type":"result","subtype":"success","is_error":false,"duration_ms":4210,"num_turns":1,
 "model":"anthropic/claude-opus-5-6","result":"{\"label\":\"bug\",\"reason\":\"It crashes.\"}",
 "structured_output":{"label":"bug","reason":"It crashes."},"stop_reason":"end_turn",
 "usage":{...},"total_cost_usd":0.0,"subscription_cost_usd":0.0123,"provider_account":"default"}
```

| Field | Value |
| --- | --- |
| `result` | The answer as text, or the error when the provider gave no answer |
| `structured_output` | The parsed object, or `null` when the answer does not match the schema. Absent without `--json-schema`. |
| `reasoning` | The provider's summary of the reasoning. Present only with `--include-reasoning`. |
| `model` | The model that answered, as `provider/model` |
| `provider_account` | The provider account that served the request, or `null` when Caudra has no name for it |

The other fields mean what they mean in [`--print`](/docs/headless/#output-formats).

The exit code is `1` when the request fails, the model refuses to answer, or the answer does not match the schema. The reason goes to stderr. Otherwise it is `0`.

### What a Claude subscription adds

Requests on a Claude subscription hold two things you did not write. Anthropic's terms limit Pro and Max subscriptions to official clients. See [Anthropic](/docs/providers/#anthropic).

- `system` holds a billing line and `You are Claude Code, Anthropic's official CLI for Claude.`
- Your system prompt comes at the start of the first user message.

Requests with an API key, and requests on a ChatGPT subscription, hold only what you pass. To see the exact body, add `--dry-run`.

## Effort and thinking

`--effort` and `--thinking` set how much the model thinks in this run. They override [`always_thinking`](/docs/configuration/) and work with `--print`, `--bare`, and [SDK stream mode](/docs/headless/sdk/).

| Flag | Values |
| --- | --- |
| `--effort` | `none`, `minimal`, `low`, `medium`, `high`, `xhigh`, or `max` |
| `--thinking` | An effort level, a budget in tokens such as `8000`, `adaptive` or `enabled` to let the model decide, or `disabled` |

Pass both only when `--thinking` is `adaptive` or `enabled`. The effort level then applies.

Each model has its own levels, and `/thinking` in the TUI lists them for the selected model. For example, `claude-opus-5-6` always thinks, so it has no `none`. `claude-haiku-4-5` takes a budget in tokens and no level.

| When the model lacks the level | What happens |
| --- | --- |
| `--print` and SDK stream mode | The run uses the nearest level the model has and prints a warning on stderr |
| `--bare` and `caudra batch` | The command fails, lists the levels the model has, and sends nothing |

Without either flag, `always_thinking` applies, and thinking is off when that is not set. A model that always thinks then uses its lowest level.

A space can lower the effort you ask for. See [Limit models and effort](/docs/spaces/limits/#limit-models-and-effort).

## Provider support

Caudra sends a schema, `temperature`, and `seed` to the providers below. When it cannot send one, it fails before the request and names the model and the setting.

| Provider | Schema | `temperature` | `seed` |
| --- | --- | --- | --- |
| Anthropic API key or Claude subscription | yes | only with thinking off | no |
| OpenAI API key, models on the Responses API | yes | yes | no |
| OpenAI API key, models on Chat Completions | yes | yes | yes |
| ChatGPT subscription | yes | no | no |
| Google | yes | yes, but Gemini 3.6 Flash and newer ignore it | yes |
| OpenRouter, Mistral, Synthetic, xAI API key | yes | yes | yes |
| TensorX | best effort | yes | yes |
| xAI login | yes | yes | no |
| [Custom provider](#custom-and-local-providers), Ollama, llama.cpp, Aperture, OpenCode, and catalog providers | when the server supports it | by protocol | by protocol |
| DeepSeek, Z.AI | no, their APIs have no JSON Schema mode | no | no |
| GitHub Copilot, Amazon Bedrock | no | no | no |

- `temperature` and `seed` exist in [`caudra batch`](#caudra-batch), `models.structured`, and `ctx.models`. `--bare` has no flags for them.
- Some models refuse a setting that their API accepts. `claude-sonnet-5` and `claude-haiku-5-5` refuse `temperature`, for example. The request then fails with the provider's message.
- On OpenRouter, a request with any of these settings goes only to upstream providers that support everything it asks for. When none does, it fails.
- A [dynamic provider](/docs/providers/#dynamic-providers) supports what the provider it is based on supports.
- Anthropic's terms limit Pro and Max subscriptions to official clients. See [Anthropic](/docs/providers/#anthropic).

### Custom and local providers

Schemas work with your own server, such as vLLM, once it is a [custom provider](/docs/providers/#providers-toml):

```bash
caudra -p --bare -m my-server/my-model --json-schema schema.json \
  --output-format json --prompt "$ITEM"
```

The provider's `protocol` decides which fields Caudra sends:

| `protocol` | Schema | `temperature` | `seed` |
| --- | --- | --- | --- |
| `openai` | `response_format` | yes | yes |
| `openai-responses` | `text.format` | yes | no |
| `anthropic` | `output_config.format` | only with thinking off | no |
| `google` | `generationConfig.responseJsonSchema` | yes | yes |

Caudra sends no `seed` with `openai-responses`, because OpenAI's Responses API has no such field. If your server also has Chat Completions, set `protocol = "openai"` to send one.

Not every server enforces a schema, and some ignore it without an error. Caudra checks every answer, so one that does not match is reported as a schema failure.

## Answers from the full agent

`caudra --print --json-schema` runs the agent with its tools and holds its final answer to the schema:

```bash
caudra -p --json-schema schema.json --output-format json \
  --prompt "Find the module that owns session storage." | jq .structured_output
```

- The JSON result has `structured_output` beside the [other fields](/docs/headless/#output-formats). It is `null` when the final answer does not match, and the run then ends with `is_error: true` and exit code `1`.
- Google refuses a schema together with tools on Gemini models before Gemini 3. Use [`--bare`](#bare-mode) or [`caudra batch`](#caudra-batch) with them.
- Subagents and compaction summaries do not get the schema.
- The run saves a session unless you pass `--ephemeral`.

## `caudra batch`

`caudra batch` sends one bare request per line of a JSONL file and writes each answer as a line of another:

```bash
caudra batch items.jsonl -o answers.jsonl -m openai/gpt-6.3-astra \
  --effort high --json-schema schema.json --concurrency 8
```

| Option | Effect |
| --- | --- |
| `-o`, `--output <OUTPUT>` | The output file. Required. An existing file is [continued](#continue-a-stopped-batch). |
| `-m`, `--model` | The model for rows without `model` |
| `--effort`, `--json-schema` | The effort and schema for rows without their own |
| `--concurrency <N>` | Requests running at once for each model. Default `4`, at most `64`. |
| `--include-reasoning` | Adds `reasoning` to every answer |
| `--account <PROVIDER:NAME>` | Pins a provider account, or lets Caudra choose with `PROVIDER:auto` |

To work in another space than the one of the folder, put `--space` before the subcommand: `caudra --space Acme batch items.jsonl -o answers.jsonl`.

Caudra checks every row before it sends the first request. A bad row stops the command with its line number and the reason, such as an unknown field, a repeated `id`, or an effort level the model does not have.

### Input rows

Each line of the input is one JSON object:

```json
{"id":"item-1","system":"Label the issue.","messages":[{"role":"user","content":"It crashes on save."}]}
```

| Field | Value |
| --- | --- |
| `id` | Required. A string no other row has. |
| `messages` | Required. Objects with a `role` of `user` or `assistant` and `content` as text. The last one must be from `user`. |
| `system` | The system prompt |
| `model` | The model as `provider/model` |
| `json_schema` | The [schema](#schemas), as an object |
| `effort` | An [effort level](#effort-and-thinking) |
| `temperature`, `seed` | Sent where the [provider has the setting](#provider-support), otherwise an error |

### Output rows

Caudra writes each answer as soon as it arrives, so the output can be in another order than the input. Match rows by `id`:

```json
{"id":"item-1","model":"openai/gpt-6.3-astra","outcome":"ok","result":"{\"label\":\"bug\"}",
 "structured_output":{"label":"bug"},"stop_reason":"end_turn","usage":{...},
 "total_cost_usd":0.0,"subscription_cost_usd":0.0041,"provider_account":"default"}
```

`outcome` says how the row went. The other fields are those of the [`--bare` result](#json-result).

| `outcome` | Meaning | On the next run |
| --- | --- | --- |
| `ok` | The model answered, and the answer matches the schema if there is one | Kept |
| `schema_failure` | The answer does not match the schema, for example because it reached the output limit. `error` says how. | Kept |
| `refusal` | The model refused to answer | Kept |
| `error` | The provider gave no answer. `error` holds its message, and the row has no answer fields. | Sent again |

To send a `schema_failure` or `refusal` row again, delete its line from the output file.

### Continue a stopped batch

Run the same command again to send the rows that have no answer yet.

- Caudra matches rows by `id` alone, so keep each `id` the same. A row whose text you changed under the same `id` keeps its old answer.
- The rows with outcome `error`, and a last line that was cut off when the process was killed, are removed from the output file and sent again.
- A file that holds anything other than answers from `caudra batch` is an error and stays unchanged.
- Only one `caudra batch` can write to an output file at a time.

| What stops the run | What happens |
| --- | --- |
| `Ctrl+C` | Caudra sends no new requests and waits for the ones already sent. Requests that only wait for a quota end at once. |
| A second `Ctrl+C` | Caudra quits immediately with exit code `130`. |
| A killed process | The answers to the requests under way are lost. The next run sends them again, so you can pay twice for up to `--concurrency` rows per model. |
| A refused or missing sign-in | Caudra stops sending and prints how to sign in. No row is marked as failed. |
| A paused space, a spent [budget](/docs/spaces/limits/#set-a-budget), or a model the space no longer allows | Caudra stops sending and prints the reason. No row is marked as failed. |

### Quotas

A spent quota pauses the batch and fails no row. Caudra moves to another provider account when [Auto](/docs/accounts/#how-auto-switches) has one. Otherwise it waits until the reset time the provider reported, prints that time on stderr, and goes on by itself.

Stderr also shows a progress bar in a terminal and, at the end, the number of rows for each outcome.

### Exit codes of `caudra batch`

The exit code of `caudra batch` covers every row of the input, including rows an earlier run answered.

| Code | When |
| --- | --- |
| `0` | Every row has the outcome `ok`. |
| `1` | A row has another outcome or no answer, or the command could not run. |
| `130` | You pressed `Ctrl+C` twice. |

Check your provider's terms before you send a large batch on a subscription, or train a model on the answers. Anthropic's terms limit Pro and Max subscriptions to official clients.
