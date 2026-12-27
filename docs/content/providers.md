---
title: "Providers"
description: "Model catalogs, env vars, providers.toml, model jobs."
---

Caudra uses providers' HTTP APIs to run each job on a configured or discovered model.

## Model jobs

`/model` assigns models to 14 jobs across all sessions.

A job can use an exact `provider/model-id` or follow `Chat`, `Plan`, `Fast`, or `Best`. Unavailable or disallowed assignments cause an error. Where a [space](/docs/spaces/limits/#limit-models-and-effort) blocks the assigned model, the job uses its default instead.

| In `Jobs` or the model list | Action |
| --- | --- |
| Select a model | Change `Chat`. Select the `Chat` row to jump to its current model. |
| Select another job | Open its assignment page. `Tab` does not cycle jobs. `/goal model` opens `Goal` directly. |
| `R`, `Esc` | Clear the open assignment with uppercase `R` or return to `Jobs` with `Esc`. |
| `Ctrl+F` | Add or remove a global favorite. |
| `/model next` or `Ctrl+X c` | Switch `Chat` to the next favorite, or the first if the current model is not a favorite. |

- `Favorites` lists newest first. `Recent` follows with the last 10 models you switched to. Provider sections keep both, marked `★` and `↺` respectively.
- `/model` opens at the current favorite or the first favorite. Without favorites it opens at `Chat`. `allowed_models` and `excluded_models` hide disallowed favorites.
- The main agent sees your favorites. A task name such as `sonnet` selects the matching favorite.

Three rows follow the jobs:

- `Decisions` shows the active [decision endpoint](#decision-endpoints) or `off`. `/decisions model` opens it directly. Invalid endpoints show errors. `/decisions next` or `Ctrl+X d` selects the next valid name alphabetically. Endpoints stay out of `Favorites` and `Recent`.
- `Images` or `/model images` selects the [image model](#image-endpoints) for `image_generate` and shows your choice or `default`. The page also lists [models your backends offer](#listed-image-models).
- `Embeddings` shows the active [embedding endpoint](#embedding-endpoints) or `off`. Both endpoint rows let you switch or disable endpoints, choose [another model of an endpoint](#listed-endpoint-models), or add endpoints through `/login`.

Unassigned jobs use these defaults:

| Job | Default when unbound |
|-----|----------------------|
| Chat | The anchor model |
| Plan | The anchor model |
| Subagent | The model currently running its parent |
| Compact | The model currently running the caller |
| Title | Fast |
| Goal | Fast |
| Extract | Fast |
| Memory | The model currently running the caller |
| Learn | The anchor model |
| Dream | Learn |
| Autopilot | Best |
| Browser | Fast |
| Fast | Provider `fast` config, curated preferred small model, cheapest priced model, fewest-parameter model, then the anchor |
| Best | Provider `best` config, curated flagship, then the anchor |

The anchor is the `Chat` model selected when a main turn starts. `Plan` can select a different model for main turns in Plan mode.

[Subagent model selection](/docs/commands/#models-and-reasoning) uses the first match:

1. `model` on the `task` call
2. [`subagent_model` in the prompt profile](/docs/system-prompts/#configure-subagents)
3. Global `Subagent` assignment
4. Parent model

| Job | Work |
| --- | --- |
| `Title` | [Session titles](/docs/sessions/#titles) |
| `Goal` | [Completion goals](/docs/commands/#completion-goals) |
| `Extract` | [Requirements](/docs/commands/#requirements) |
| `Memory` | [Note summaries](/docs/memory/#summaries-and-spend) |
| `Learn`, `Dream` | [Continual learning](/docs/learning/) |
| `Autopilot` | [Autopilot decisions](/docs/autopilot/#the-model-and-its-cost) |
| `Browser` | [Form text](/docs/serve/browser/) when `browser.run` or [`computer.run`](/docs/computers/#runs) omits it |

## Supply metadata

The model tables and `caudra models` mark small models and each provider's preferred models by size.

| Marker | Meaning |
|--------|---------|
| Small | A small alternative |
| Fast | The preferred small model |
| Best | The provider's flagship |

- Larger alternatives and models without metadata have no marker. Markers describe provider choices, independent of capability, price, or catalog order. `Fast` can fall back to price or parameter count without adding a marker.
- OpenRouter and similar aggregators use the upstream vendor's metadata for vendor-prefixed IDs.
- In `providers.toml`, `purposes.fast` lists small models and `purposes.best` lists larger ones. The first gets `Fast` or `Best`. Later entries get `Small` or no marker respectively.

Prefixes cover families of fine-tunes:

```toml
[my-server.purposes]
fast = "qwen3.8-27b"   # covers qwen3.8-27b, qwen3.8-27b-canary, qwen3.8-27b-math7, ...
```

Automatic selection uses the first entry as an exact ID, so that entry must name a model the endpoint serves.

## Model list

A signed model list supplies prices, limits, defaults, and availability.

These tables show the bundled offline list. At startup a newer signed copy in `models/v1/` under the cache directory replaces it. The bundled copy wins ties and cached files never expire.

Reviewed [models.dev](https://models.dev) entries cover additional models and providers such as NVIDIA and Groq without contacting that site. Groq always uses `https://api.groq.com/openai/v1` and `GROQ_API_KEY`.

- Running sessions check `https://models.caudra.ai/v1/models.json` in the background once a day without delaying startup. `--print` uses the cache and never refreshes.
- Updates apply next turn. If the current model disappears, Caudra keeps its settings and logs a warning.
- `caudra models refresh` checks even with automatic refresh off. It reports both publication times and whether the file changed. A concurrent refresh causes an error. `/model refresh` runs in the background and reports in the status bar.
- Failed checks and interrupted writes preserve the previous list. A verified update applies to the running session even if saving fails.

```toml
[models]
refresh = true
url = "https://models.caudra.ai/v1/models.json"
```

Restart after changing refresh settings. Disabling refresh still loads the cache.

- `refresh = false` stops automatic requests. Projects can only disable refresh. Project URLs and attempts to enable refresh have no effect.
- `CAUDRA_MODELS_REFRESH` overrides global settings from the process or global `.env`, never a project `.env`. Use `0`, `false`, `no`, `off` or `1`, `true`, `yes`, `on` in any case. Invalid values warn and preserve config.
- A global `url` mirror requires HTTPS except on `localhost`, `127.0.0.1`, or `[::1]`. It must serve `<url>.sig` signed with a trusted key. Changing mirrors preserves trust settings.
- Failed signature, size, or format checks reject the whole download or cache. Protected providers keep their endpoints, key names, and protocols. Caudra skips conflicting entries with a warning and hides incompatible models. Unsupported built-ins retain their previous settings.

Report incorrect prices, limits, or missing models by issue or pull request at [caudra/models](https://github.com/caudra/models).

## Auth Reloading

Caudra rereads saved sign-ins and environment keys on `/new`, retry, and session load.

- The next session picks up `caudra auth login` in another terminal or changes to its environment without restarting.
- A provider can combine subscriptions and API keys. `ANTHROPIC_API_KEY=sk-1,sk-2` creates one account per key.
- Running conversations pick up another process's sign-in, sign-out, or [provider account](/docs/accounts/) selection at the next [cold point](/docs/accounts/#how-auto-switches).

## Base URL Overrides

Most built-in and custom providers accept a proxy or compatible endpoint origin in `<SLUG>_BASE_URL`.

Capitalize the slug and replace `-` with `_`, as in `OPENROUTER_BASE_URL`. Caudra appends the API paths:

```sh
ANTHROPIC_BASE_URL=https://my-proxy.internal caudra
```

The environment overrides `base_url` in `~/.config/caudra/providers.toml`, which overrides the built-in address. `ANTHROPIC_BASE_URL` and `OPENAI_BASE_URL` match the official SDKs.

- Claude subscription requests ignore `ANTHROPIC_BASE_URL`. Anthropic's terms limit Pro and Max to official clients.
- `OPENAI_BASE_URL` redirects only the platform API, excluding the ChatGPT Coding Plan.
- `XAI_BASE_URL` redirects only the public API key endpoint, excluding the OAuth CLI proxy.

For example, this file overrides OpenAI's address:

```toml
[openai]
base_url = "http://xxxx:1234/v1"
```

Built-ins warn and ignore `protocol` and `discover_models`. Only [`context_window` and `max_output_tokens`](#model-limits-on-a-built-in-provider) apply under `model_defaults` and `models`. Other changes require a custom slug.

| Provider | Endpoint rule |
| --- | --- |
| Ollama and llama.cpp | `base_url` overrides `OLLAMA_HOST` or `LLAMA_CPP_HOST`. Both ignore `<SLUG>_BASE_URL`. Omit `/v1` because Caudra adds it. |
| Aperture | `APERTURE_HOST` overrides the file. |
| Copilot and Copilot Enterprise | Both ignore overrides. GitHub supplies the account endpoint for Copilot. Enterprise uses the sign-in host. |

## Built-in Providers

Built-in providers work without a custom `providers.toml` entry.

### Anthropic

- **Env var**: `ANTHROPIC_API_KEY` (also supports subscription OAuth via `caudra auth login anthropic`)
- **API**: `https://api.anthropic.com/v1/messages`
- **Features**: Prompt caching, thinking mode (adaptive/budgeted), advanced tool use

| Marker | Models | Pricing (in/out per 1M tokens) | Context |
|---------|--------|-------------------------------|---------|
| Fast | **claude-haiku-5-5** (default) | $0.10 / $0.50 | 372K ctx / 128K out |
| Small | claude-haiku-4-5 | $1.00 / $5.00 | 200K ctx / 64K out |
|  | claude-sonnet-4-6 | $3.00 / $15.00 | 372K ctx / 128K out |
|  | claude-sonnet-5-6 | $2.00 / $10.00 | 372K ctx / 128K out |
|  | claude-sonnet-5-5 | $2.00 / $10.00 | 372K ctx / 128K out |
|  | claude-sonnet-5 | $2.00 / $10.00 | 372K ctx / 128K out |
|  | claude-opus-4-5 (retires 2027-01-22) | $5.00 / $25.00 | 200K ctx / 64K out |
|  | claude-opus-4-6 | $5.00 / $25.00 | 372K ctx / 128K out |
|  | claude-opus-4-7 | $5.00 / $25.00 | 372K ctx / 128K out |
|  | claude-opus-4-8 | $5.00 / $25.00 | 372K ctx / 128K out |
| Best | **claude-opus-5-6** (default) | $4.00 / $20.00 | 372K ctx / 128K out |
|  | claude-opus-5-5 | $4.00 / $20.00 | 372K ctx / 128K out |
|  | claude-opus-5 | $5.00 / $25.00 | 372K ctx / 128K out |
|  | claude-fable-5-2 | $8.00 / $40.00 | 372K ctx / 128K out |
|  | claude-fable-5-1 | $10.00 / $50.00 | 372K ctx / 128K out |
|  | claude-fable-5 | $10.00 / $50.00 | 372K ctx / 128K out |

Routing defaults: claude-haiku-5-5 (Fast), claude-opus-5-6 (Best)

Anthropic's terms limit Claude Pro and Max subscriptions to official clients.

`caudra auth login anthropic` uses browser OAuth with Claude Code's public client registration. OAuth or request changes can break sign-in. Caudra stores tokens in the state directory, refreshes them automatically, and shows limits in `/usage`. Subscription requests go only to `api.anthropic.com`, regardless of `ANTHROPIC_BASE_URL`.

Recent Claude models support 1M tokens, but Caudra defaults to 372k input tokens to limit cost and latency.

- The separate output allowance leaves more room before compaction. Append `-1m`, as in `claude-sonnet-4-6-1m`, for the full window. For other sizes, set [`context_window`](#model-limits-on-a-built-in-provider) in `providers.toml`.
- Above 100k prompt tokens including cached input, `claude-haiku-5-5` charges five times the listed rates for the entire request. Caudra reports the same cost.

#### Amazon Bedrock

`CLAUDE_CODE_USE_BEDROCK=1` routes all Anthropic requests through AWS Bedrock with the same models and features.

Set `AWS_REGION` and choose one sign-in method:

| Method | Env vars |
|--------|----------|
| IAM credentials | `AWS_ACCESS_KEY_ID` + `AWS_SECRET_ACCESS_KEY` (and optionally `AWS_SESSION_TOKEN`) |
| Credentials file | `AWS_PROFILE` (defaults to `default`), reads `~/.aws/credentials` |
| Bearer token | `AWS_BEARER_TOKEN_BEDROCK` |
| Gateway proxy | `CLAUDE_CODE_SKIP_BEDROCK_AUTH=1` + `ANTHROPIC_BEDROCK_BASE_URL` (skips signing, useful behind a proxy that handles auth) |

`ANTHROPIC_MODEL` overrides the model and `ANTHROPIC_BEDROCK_BASE_URL` overrides the endpoint. Existing Claude Code variables work unchanged.

### OpenAI

- **Env var**: `OPENAI_API_KEY` (also supports OAuth device flow)
- **API**: `https://api.openai.com/v1`

| Marker | Models | Pricing (in/out per 1M tokens) | Context |
|---------|--------|-------------------------------|---------|
| Fast | **gpt-6-luna** (gpt-6 default) | $0.10 / $0.50 | 372K ctx / 128K out |
| Fast | **gpt-5.6-luna** (gpt-5.6 default) | $0.20 / $1.20 | 372K ctx / 128K out |
| Small | gpt-5.4-nano (retires 2027-04-01) | $0.20 / $1.25 | 400K ctx / 128K out |
| Small | gpt-5.4-mini | $0.75 / $4.50 | 400K ctx / 128K out |
| Best | **gpt-6.3-astra** (gpt-6 default) | $8.00 / $40.00 | 372K ctx / 128K out |
|  | gpt-6.2-astra | $8.00 / $40.00 | 372K ctx / 128K out |
|  | gpt-6-astra | $10.00 / $50.00 | 372K ctx / 128K out |
|  | gpt-6.2-sol | $2.00 / $10.00 | 372K ctx / 128K out |
|  | gpt-6.1-sol | $2.00 / $10.00 | 372K ctx / 128K out |
|  | gpt-6.1-terra | $1.00 / $5.00 | 372K ctx / 128K out |
|  | gpt-6-sol | $2.00 / $10.00 | 372K ctx / 128K out |
|  | gpt-5.6-terra | $2.00 / $12.00 | 372K ctx / 128K out |
| Best | **gpt-5.6-sol, gpt-5.6** (gpt-5.6 default) | $5.00 / $30.00 | 372K ctx / 128K out |
|  | gpt-4.1-mini (retires 2027-01-14) | $0.40 / $1.60 | 1047K ctx / 32K out |
|  | gpt-4.1 (retires 2027-01-14) | $2.00 / $8.00 | 1047K ctx / 32K out |
|  | gpt-5.5-pro | $30.00 / $180.00 | 1050K ctx / 128K out |
|  | gpt-5.5 | $5.00 / $30.00 | 1050K ctx / 128K out |
|  | gpt-5.4-pro | $30.00 / $180.00 | 1050K ctx / 128K out |
|  | gpt-5.4 | $2.50 / $15.00 | 1050K ctx / 128K out |
|  | gpt-5.3-codex (retires 2027-04-01) | $1.75 / $14.00 | 400K ctx / 128K out |
|  | gpt-5.2-pro | $21.00 / $168.00 | 400K ctx / 128K out |
|  | gpt-5.2 | $1.75 / $14.00 | 400K ctx / 128K out |

Routing defaults: gpt-6-luna (Fast), gpt-6.3-astra (Best)

`Fast` and `Best` stay within the release line you are on. On gpt-6 that is gpt-6-luna (Fast) and gpt-6.3-astra (Best). On gpt-5.6 that is gpt-5.6-luna (Fast) and gpt-5.6-sol (Best).

### Google

- **Env var**: `GEMINI_API_KEY`
- **API**: `https://generativelanguage.googleapis.com/v1beta`
- **Features**: Native Gemini API with thinking support

| Marker | Models | Pricing (in/out per 1M tokens) | Context |
|---------|--------|-------------------------------|---------|
| Fast | **gemini-3.5-flash-lite** (default) | $0.30 / $2.50 | 1048K ctx / 65K out |
| Small | gemini-3.1-flash-lite (retires 2027-05-07) | $0.25 / $1.50 | 1048K ctx / 65K out |
| Best | **gemini-4-carbon** (default) | $4.00 / $20.00, then $4.00 / $20.00 from 2027-01-12 | 1048K ctx / 65K out |
|  | gemini-4-neon | $3.00 / $15.00, then $3.00 / $15.00 from 2027-01-12 | 1048K ctx / 65K out |
|  | gemini-helium | $1.50 / $7.50 | 1048K ctx / 65K out |
|  | gemini-4-hydrogen | $1.50 / $7.50, then $1.50 / $7.50 from 2027-01-12 | 1048K ctx / 65K out |
|  | gemini-3.8-flash | $0.75 / $3.75 until 2027-01-01, then $1.50 / $7.50 | 1048K ctx / 65K out |
|  | gemini-3.6-flash | $0.75 / $3.75 until 2027-01-01, then $1.50 / $7.50 | 1048K ctx / 65K out |

Routing defaults: gemini-3.5-flash-lite (Fast), gemini-4-carbon (Best)

Google API requests require a `GEMINI_API_KEY` from [Google AI Studio](https://aistudio.google.com/apikey).

- `gemini-4-argon` requires a project with billing. The free tier offers `google/gemini-3.8-flash`. Copilot Pro+, Max, Business, and Enterprise cover `copilot/gemini-4-argon`.
- Google AI Pro and Ultra cover browser use of AI Studio. Google bills API requests separately. Google prohibits third-party use of Gemini CLI or Antigravity sign-in and can suspend accounts for it, so Caudra offers no Google sign-in.
- Dated prices switch from the first to the second rate at 00:00 UTC on the listed date without an update.
- Gemini 3 and 4 always think. `off` selects the lowest supported level.

### Copilot

- **Env var**: `GH_COPILOT_TOKEN` or `COPILOT_GITHUB_TOKEN` (or run `caudra auth login copilot` to sign in with GitHub)
- **API**: `https://api.githubcopilot.com (or GraphQL-discovered Copilot API endpoint)`
- **Features**: Native Copilot Chat HTTP API with model endpoint discovery

| Marker | Models | Pricing (in/out per 1M tokens) | Context |
|---------|--------|-------------------------------|---------|
| Small | gpt-5.4-nano | $0.20 / $1.25 | 200K ctx / 100K out |
| Small | claude-haiku-4.5 | $1.00 / $5.00 | 200K ctx / 64K out |
| Small | claude-haiku-5.5 | $0.10 / $0.50 | 200K ctx / 100K out |
| Small | mai-code-2-flash | $0.05 / $0.25 | 200K ctx / 100K out |
| Small | gpt-6-luna | $0.10 / $0.50 | 200K ctx / 100K out |
| Fast | **gpt-5.6-luna** (default) | $0.20 / $1.20 | 200K ctx / 100K out |
|  | mai-code-2 | $0.50 / $2.50 | 200K ctx / 100K out |
|  | claude-sonnet-4.6 | $3.00 / $15.00 | 200K ctx / 64K out |
|  | claude-sonnet-5.6 | $2.00 / $10.00 | 200K ctx / 100K out |
|  | claude-sonnet-5.5 | $2.00 / $10.00 | 200K ctx / 100K out |
|  | claude-sonnet-5 | $2.00 / $10.00 | 200K ctx / 100K out |
|  | gemini-4-carbon | $4.00 / $20.00 | 200K ctx / 65K out |
|  | gemini-4-neon | $3.00 / $15.00 | 200K ctx / 65K out |
|  | gemini-helium | $1.50 / $7.50 | 200K ctx / 65K out |
|  | gemini-4-hydrogen | $1.50 / $7.50 | 200K ctx / 65K out |
|  | gpt-6.2-sol | $2.00 / $10.00 | 200K ctx / 100K out |
|  | gpt-6.1-sol | $2.00 / $10.00 | 200K ctx / 100K out |
|  | gpt-6.1-terra | $1.00 / $5.00 | 200K ctx / 100K out |
|  | gpt-6-sol | $2.00 / $10.00 | 200K ctx / 100K out |
|  | gpt-5.6-sol | $4.00 / $20.00 | 200K ctx / 100K out |
|  | gpt-5.3-codex | $1.75 / $14.00 | 200K ctx / 100K out |
|  | claude-opus-5.6 | $4.00 / $20.00 | 200K ctx / 128K out |
| Best | **claude-opus-5.5** (default) | $4.00 / $20.00 | 200K ctx / 128K out |
|  | claude-opus-4.8 | $5.00 / $25.00 | 200K ctx / 64K out |
|  | claude-fable-5.2 | $8.00 / $40.00 | 200K ctx / 100K out |
|  | claude-fable-5.1 | $10.00 / $50.00 | 200K ctx / 100K out |
|  | gpt-6.3-astra | $8.00 / $40.00 | 200K ctx / 100K out |
|  | gpt-6.2-astra | $8.00 / $40.00 | 200K ctx / 100K out |
|  | gpt-6-astra | $10.00 / $50.00 | 200K ctx / 100K out |
|  | grok-4.7 | $2.00 / $6.00 | 200K ctx / 100K out |
|  | kimi-k3.1-pro | $2.00 / $10.00 | 200K ctx / 100K out |

Routing defaults: gpt-5.6-luna (Fast), claude-opus-5.5 (Best)

`caudra auth login copilot` prints a URL and one-time code and opens a browser when available.

Approve the code on GitHub. Login uses OpenCode's public OAuth app with only `read:user`. The token never expires. Sign in again if GitHub revokes it.

- `--method import` reuses a token from `gh`, the Copilot editor plugin, or the system keyring. Caudra saves it in the state directory and shows `token` in `caudra auth status`.
- `GH_COPILOT_TOKEN` or `COPILOT_GITHUB_TOKEN` overrides the saved token.
- Copilot rejects prompts over its separate input limit even when the total window has room. Caudra compacts at that limit with output space separate.

### Copilot Enterprise

- **Env var**: `GH_COPILOT_ENTERPRISE_TOKEN` with `GH_COPILOT_ENTERPRISE_HOST` (or run `caudra auth login copilot-enterprise` to sign in with GitHub)
- **API**: `https://copilot-api.<enterprise-host>`
- **Features**: Native Copilot Chat HTTP API for one GitHub Enterprise host

Copilot Enterprise lets you stay signed in to GitHub Enterprise and personal GitHub together.

- `caudra auth login copilot-enterprise --hostname company.ghe.com` signs in and saves the host with the token. Omit `--hostname` for a prompt. `company` expands to `company.ghe.com`.
- `--method import` reads `gh` and Copilot plugin tokens only for that host.
- CI requires both `GH_COPILOT_ENTERPRISE_TOKEN` and `GH_COPILOT_ENTERPRISE_HOST`. A token alone causes an error.
- Requests go only to `https://copilot-api.<host>`, the same address OpenCode uses for GitHub Enterprise Cloud with data residency. Other deployments need to serve Copilot there.
- Organization policy limits which Copilot models you can use under `copilot-enterprise/`, such as `copilot-enterprise/gpt-6.1-terra`.

### Ollama

- **Env var**: `OLLAMA_HOST` for local/remote (e.g. `http://localhost:11434`), `OLLAMA_API_KEY` for auth
- **API**: `http://localhost:11434/v1`
- **Features**: Local or remote inference via OLLAMA_HOST, cloud fallback via OLLAMA_API_KEY

`OLLAMA_HOST` accepts any OpenAI-compatible `/v1` server, including LocalAI and llama.cpp. For example, use `http://localhost:8080` for llama.cpp.

### LlamaCpp

- **Env var**: `LLAMA_CPP_API_KEY`
- **API**: `http://localhost:8080/v1`
- **Features**: Local or remote inference via LLAMA_CPP_HOST, set optional key via LLAMA_CPP_API_KEY

`LLAMA_CPP_HOST` accepts any OpenAI-compatible `/v1` server. `caudra auth login llama-cpp` suggests `http://localhost:8080` and saves your choice in `providers.toml`. Without either setting, Caudra reports a missing `LLAMA_CPP_HOST`.

### Mistral

- **Env var**: `MISTRAL_API_KEY`
- **API**: `https://api.mistral.ai/v1`

| Marker | Models | Pricing (in/out per 1M tokens) | Context |
|---------|--------|-------------------------------|---------|
| Small | zai-glm-5-3-flash | $0.15 / $0.50 | 1000K ctx |
| Small | mistral-5-nano, mistral-5-0-nano | $0.10 / $0.30 | 1000K ctx / 256K out |
| Fast | **ministral-14b-latest, ministral-14b-2512, ministral-3-14b-25-12** (default) | $0.20 / $0.20 | 262K ctx |
| Best | **mistral-medium-3.5, mistral-medium-3-5, mistral-medium-2604, mistral-medium-3** (default, retires 2027-04-30) | $1.50 / $7.50 | 262K ctx |
| Best | **mistral-large-4** (default) | $0.70 / $2.10, then $1.36 / $4.18 from 2026-10-20 until 2026-10-29, then $0.70 / $2.10 | 1000K ctx |
|  | mistral-medium-latest (retires 2027-04-30) | $1.50 / $7.50 | 262K ctx |
|  | mistral-large-2512 (retires 2027-04-30) | $0.50 / $1.50 | 262K ctx |
|  | mistral-large-latest | $0.70 / $2.10 | 1000K ctx |
|  | zai-glm-5-4 | $1.40 / $4.40 | 1000K ctx |
|  | glm-5-3, zai-glm-5-3, zai-glm-5, zai-glm-latest | $1.40 / $4.40 | 1000K ctx |
|  | deepseek-v4-1-flash-1017 | $0.30 / $1.20 | 1000K ctx |
|  | mistral-5-flash, mistral-5-0-flash | $0.21 / $0.60 | 1000K ctx / 256K out |
|  | mistral-small-latest, mistral-small-2603 | $0.15 / $0.60 | 262K ctx |

Routing defaults: ministral-14b-latest (Fast), mistral-medium-3.5 (Best) until 2027-04-30, then mistral-large-4 (Best)

### Z.AI

- **Env var**: `ZHIPU_API_KEY` (shared across both endpoints)
- **API endpoints**:
  - `https://api.z.ai/api/paas/v4`
  - `https://api.z.ai/api/coding/paas/v4`

| Marker | Models | Pricing (in/out per 1M tokens) | Context |
|---------|--------|-------------------------------|---------|
| Small | glm-5.3-flashx-legal | $0.37 / $1.25 | 1000K ctx / 131K out |
| Small | glm-5.3-flashx | $0.37 / $1.25 | 1000K ctx / 131K out |
| Small | glm-5.3-flash | $0.15 / $0.50 | 1000K ctx / 131K out |
| Small | glm-4.7-flashx | $0.07 / $0.40 | 200K ctx / 131K out |
| Fast | **glm-4.7-flash** (default) | $0.00 / $0.00 | 200K ctx / 131K out |
| Small | glm-4.6v-flashx | $0.04 / $0.40 | 128K ctx |
| Small | glm-4.6v-flash | $0.00 / $0.00 | 128K ctx |
| Small | glm-4.5-flash | $0.00 / $0.00 | 131K ctx / 98K out |
| Small | glm-4.5-air | $0.20 / $1.10 | 131K ctx / 98K out |
| Small | glm-4.5-airx | $1.10 / $4.50 | 131K ctx / 98K out |
| Best | **glm-5.4** (default) | $1.40 / $4.40 | 1000K ctx / 131K out |
|  | glm-5.3 | $1.40 / $4.40 | 1000K ctx / 131K out |
|  | glm-5.2 | $1.40 / $4.40 | 1000K ctx / 131K out |
|  | glm-5.1 | $1.40 / $4.40 | 200K ctx / 131K out |
|  | glm-5 | $1.00 / $3.20 | 200K ctx / 131K out |
|  | glm-4.7, glm-4.6 | $0.60 / $2.20 | 200K ctx / 131K out |
|  | glm-4.6v | $0.30 / $0.90 | 128K ctx |
|  | glm-4.5-x | $2.20 / $8.90 | 131K ctx / 98K out |
|  | glm-4.5 | $0.60 / $2.20 | 131K ctx / 98K out |

Routing defaults: glm-4.7-flash (Fast), glm-5.4 (Best)

### DeepSeek

- **Env var**: `DEEPSEEK_API_KEY`
- **API**: `https://api.deepseek.com`
- **Features**: Thinking mode toggle (on/off), open-weight models
- Prices below are off-peak. Each turn uses the rate in effect at the time: 2x during 01:00-04:00, 06:00-10:00 UTC

| Marker | Models | Pricing (in/out per 1M tokens) | Context |
|---------|--------|-------------------------------|---------|
|  | deepseek-flash, deepseek-v4-flash | $0.15 / $0.60 | 1000K ctx / 393K out |
| Best | **deepseek-v4-pro** (default) | $0.66 / $1.98 | 1000K ctx / 393K out |

Routing defaults: deepseek-v4-pro (Best)

### OpenRouter

- **Env var**: `OPENROUTER_API_KEY`
- **API**: `https://openrouter.ai/api/v1`
- **Features**: 300+ models from all providers, prompt caching, provider routing

One OpenRouter key covers [models from multiple providers](https://openrouter.ai/models). Use the full ID, such as `openrouter/anthropic/claude-sonnet-4`.

### Synthetic

- **Env var**: `SYNTHETIC_API_KEY`
- **API**: `https://api.synthetic.new/openai/v1`
- **Features**: Reasoning effort support (low/medium/high), open-weight models

| Marker | Models | Pricing (in/out per 1M tokens) | Context |
|---------|--------|-------------------------------|---------|
| Fast | **hf:zai-org/GLM-4.7-Flash** (default) | $0.10 / $0.50 | 196K ctx / 65K out |
| Small | hf:zai-org/GLM-5.3-Flash | $0.15 / $0.50 | 524K ctx / 65K out |
| Small | hf:Qwen/Qwen3.8-27B | $0.45 / $2.20 | 262K ctx / 65K out |
| Small | hf:thinkingmachines/Inkling-2-Mini | $0.08 / $0.40 | 1024K ctx / 65K out |
| Best | **hf:moonshotai/Kimi-K3.1-Pro** (default) | $2.00 / $10.00 | 524K ctx / 65K out |
|  | hf:zai-org/GLM-5.3 | $1.40 / $4.40 | 524K ctx / 65K out |
|  | hf:Amazon-FMR/Ergo | $1.00 / $3.00 | 524K ctx / 65K out |
|  | hf:deepseek-ai/DeepSeek-V4.1-Flash-1214 | $0.60 / $1.20 | 524K ctx / 65K out |
|  | hf:openai/gpt-oss-120b | $0.10 / $0.10 | 131K ctx / 65K out |

Routing defaults: hf:zai-org/GLM-4.7-Flash (Fast), hf:moonshotai/Kimi-K3.1-Pro (Best)

### TensorX

- **Env var**: `TENSORX_API_KEY`
- **API**: `https://api.tensorx.ai/v1`
- **Features**: Open-weight models, zero data retention, prompt caching

Caudra accepts any model ID this provider supports.

### Opencode Zen

- **Env var**: `OPENCODE_API_KEY`
- **API**: `https://opencode.ai/zen/v1`
- **Features**: Models from the bundled catalog, including Opencode Zen

Caudra accepts any model ID this provider supports.

Opencode hides free models by default (`enable_free_models = false`).

Free models use a public fallback without an API key. To list them, add this to `~/.config/caudra/providers.toml`:

```toml
[opencode]
enable_free_models = true
```


### xAI

- **Env var**: `XAI_API_KEY` (also supports OAuth via `caudra auth login xai`)
- **API endpoints**:
  - `https://api.x.ai/v1`
  - `https://cli-chat-proxy.grok.com/v1`
- **Features**: OAuth login, account-specific model catalog, Grok reasoning (low/medium/high/xhigh)

| Marker | Models | Pricing (in/out per 1M tokens) | Context |
|---------|--------|-------------------------------|---------|
| Best | **grok-4.7** (default) | $2.00 / $6.00 | 500K ctx / 131K out |
|  | grok-4.6 | $2.00 / $6.00 | 500K ctx / 131K out |
|  | grok-4.5, grok-build-latest | $2.00 / $6.00 | 500K ctx / 131K out |
|  | grok-4.3 | $1.25 / $2.50 | 1000K ctx / 131K out |

Routing defaults: grok-4.7 (Best)

`caudra auth login xai` uses the official Grok CLI OAuth client and refreshes tokens automatically.

- Desktop login defaults to a browser. Use a device code over SSH or in containers. Login offers to reuse `~/.grok/auth.json` without modifying it.
- `XAI_BASE_URL` affects only API key requests, never the OAuth proxy.
- HTTP `426` means the proxy requires a newer Grok CLI version. Set `CAUDRA_XAI_CLIENT_VERSION` to the version in the error until you update Caudra.

### Aperture

- **Env var**: `APERTURE_HOST` (e.g. `https://your-host.tailnet.ts.net`)
- **API**: `Aperture gateway (set APERTURE_HOST)`
- **Features**: Tailscale Aperture LLM gateway; set APERTURE_HOST or configure in providers.toml

`APERTURE_HOST` sets the Tailscale Aperture gateway for model discovery, such as `https://your-host.tailnet.ts.net`. Tailscale handles sign-in without an API key.

### Opencode Go

Opencode Go requires `OPENCODE_API_KEY` and accepts any supported model ID.

- API: `https://opencode.ai/zen/go/v1`
- Models: bundled catalog, including Opencode Go


## Model Identifiers

The full model ID has the form `provider/model_id`.

```
anthropic/claude-sonnet-4-6
openai/gpt-4.1
xai/grok-4.6
zai/glm-4.7
```

If the model name is unique across providers, the prefix can be omitted.

## providers.toml

`providers.toml` overrides built-ins and adds custom HTTP providers.

Use `~/.config/caudra/providers.toml` on Linux and macOS or `%APPDATA%\caudra\providers.toml` on Windows.

- Built-ins accept plan and base URL changes. Opencode also accepts `enable_free_models`.
- Custom providers support OpenAI, Anthropic, or Google formats.

```toml
# Point a built-in at a proxy. Env vars still win over this file.
[anthropic]
base_url = "https://my-proxy.internal"

# Full custom provider. Slug becomes the `provider/` prefix in model specs.
[my-proxy]
display_name = "My Proxy"
protocol = "openai"            # openai | openai-responses | anthropic | google
base_url = "https://llm.example.com/v1"
api_key = "{file:~/.config/llm/key}"   # without it, Caudra reads MY_PROXY_API_KEY
default_model = "my-proxy/fast-v1"
discover_models = true         # also list models via the provider's /models endpoint

[my-proxy.purposes]
fast = "fast-v1"               # a prefix: also covers fast-v1-turbo, fast-v1-lora, ...
best = ["smart-v1", "smart-v0"]   # a list when one prefix cannot span them

[[my-proxy.models]]
id = "fast-v1"
context_window = 128000
max_output_tokens = 16384
pricing_input = 0.5
pricing_output = 1.5

[[my-proxy.models]]
id = "smart-v1"
context_window = 200000
max_output_tokens = 32000
supports_thinking = true
supports_vision = false
```

Start with `version = 6`. Caudra treats missing versions as version 1 and adds the key on save or upgrade. Newer formats stop startup. `version` is reserved.

The [version 6 upgrade](/docs/configuration/#config-file-versions) replaces `api_key_env = "NAME"` with `api_key = "{env:NAME}"`.

- Built-ins ignored `api_key_env`. Caudra comments out those lines, redundant variable names, and invalid names.
- If a custom provider set both keys, the variable becomes `api_key`. The written key moves to `[[SLUG.accounts]]` as `config`, its existing Auto name. An existing `config` account stops startup with instructions.
- Keyless custom providers get `api_key = ""` to prevent sending `<SLUG>_API_KEY`, even with account keys. Keyless presets and endpoints whose `base_url` reference prevents preset matching get the same protection.

`caudra config example providers` prints every `providers.toml` key with its default, all commented out. [Reference configs](/docs/reference-configs/#providers-toml) shows the same text.

### Provider fields

Each provider table sets connection and model options for one slug.

| Field | Type | Default | Env | Description |
|-------|------|---------|-----|-------------|
| `display_name` | string | the built-in name, or the slug | - | The provider's name in model pickers, usage, quotas, accounts and sign-in |
| `protocol` | string | required | - | The wire format: `openai`, `openai-responses`, `anthropic`, or `google` |
| `base_url` | string | the plan URL, or the built-in URL | `<SLUG>_BASE_URL` | The API origin. Caudra appends the protocol paths |
| `plan` | string | unset | - | A built-in plan key, which sets the base URL and the default model |
| `api_key` | string | unset | - | The API key, as plain text or as text holding `{env:NAME}` or `{file:PATH}` references. Caudra reads the references each time it needs the key. An unset variable or a missing file anywhere in it gives no key, and so does one that holds only whitespace. Caudra uses a key saved by `caudra auth login` first, then this one. Without this key, Caudra reads the variable the table falls back to, if any, such as `OPENAI_API_KEY`. A built-in provider reads its own variable beside this key too. `""` turns off this key and that variable |
| `default_model` | string | unset | - | The model to use after login when none is saved yet, such as `my-provider/my-model` |
| `discover_models` | bool | `false` | - | Also list the models the provider's model endpoint reports |
| `enable_free_models` | bool | unset | - | Opencode only. Show the free models of its catalog. Unset counts as `false` |
| `overrides` | table | unset | - | Aperture only. Overrides for the upstream providers it routes, keyed by upstream id |
| `model_defaults` | table | unset | - | Model keys for every model of the provider |
| `purposes` | table | unset | - | Model id prefixes for the `fast` and `best` purposes |
| `models` | table[] | unset | - | The models the provider serves |
| `switching` | table | unset | - | When Auto moves a session to another of the provider's accounts |
| `accounts` | table[] | unset | - | The accounts to sign in with, highest priority first |

- Without `api_key`, custom providers use `<SLUG>_API_KEY`. An explicit key reads only variables it names. `api_key = ""` sends no key.
- [Variables](/docs/configuration/#environment-variables) come from the process or global `.env`, never project `.env`. Invalid references such as names containing spaces prevent loading. See [Provider accounts](/docs/accounts/#keys-from-the-environment).
- Built-ins retain their protocol, sign-in, and [model list](#model-list), ignoring `protocol`, `discover_models` and `enable_free_models`. Opencode accepts `enable_free_models`. Only `context_window` and `max_output_tokens` apply in `model_defaults` and `models`. See [Built-in limits](#model-limits-on-a-built-in-provider).
- `discover_models` reads each model's `supported_endpoints` when the server reports it. Caudra leaves out a model whose list lacks the endpoint of the provider's `protocol`: `/v1/chat/completions` for `openai`, `/v1/responses` for `openai-responses`, or `/v1/messages` for `anthropic`. Models without that field stay listed, and so does every `models` entry.

`[SLUG.purposes]` accepts these keys:

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `fast` | string \| string[] | unset | Model id prefixes for small, fast models, best first. A prefix covers every id that starts with it, and the first one also names the model that fills the slot, so it has to be a real id |
| `best` | string \| string[] | unset | Model id prefixes for flagship models, best first. A prefix cannot also be in `fast`. A model a job is bound to in the picker wins over both lists |

### Model fields

Each `[[SLUG.models]]` entry declares one model:

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `id` | string | required | The model id, which makes the spec `SLUG/ID` |
| `context_window` | integer | discovered, or the protocol default | Tokens of context |
| `max_output_tokens` | integer | discovered, or the protocol default | The most tokens one response may hold |
| `supports_tool_examples` | bool | false | Send tool examples as a structured field. It is off unless declared, because the protocol says nothing about the model behind it |
| `supports_thinking` | bool | discovered, or the protocol default | The model accepts extended thinking. On `openai` and `openai-responses`, the default is on only when `reasoning_options` declares levels |
| `requires_thinking` | bool | false | For an API that rejects requests with thinking off. It implies `supports_thinking` and raises thinking to minimal effort when it is off, compaction included |
| `supports_vision` | bool | false | The model accepts images. When false, image input and `view_image` are off |
| `supports_pdf` | bool | false | `anthropic` and `openai-responses` only. The model reads a PDF that `webfetch` attaches inside its tool result. When it is off, `webfetch` returns the text of the PDF instead |
| `supports_cache_breakpoints` | bool | false | `openai-responses` only. The endpoint honours an explicit `prompt_cache_breakpoint`, so the system prompt closes with one |
| `reasoning_options` | table[] | unset | The reasoning controls the model takes, such as `[{ type = "effort", values = ["low", "high"] }]`. A `type` is `toggle`, `effort` with `values`, or `budget_tokens` with an optional `min` and `max`. `[]` declares that it takes none, so Caudra sends no reasoning level |
| `pricing_input` | float | 0 | USD per million input tokens |
| `pricing_output` | float | 0 | USD per million output tokens |
| `pricing_cache_write` | float | 0 | USD per million tokens written to the prompt cache |
| `pricing_cache_read` | float | 0 | USD per million tokens read from the prompt cache |
| `pricing_fast_input` | float | unset | USD per million input tokens in fast mode |
| `pricing_fast_output` | float | unset | USD per million output tokens in fast mode |

### Model defaults

`model_defaults` supplies every model, including models found by `discover_models`, with shared `models` fields except `id`.

```toml
[my-proxy.model_defaults]
context_window = 229376
max_output_tokens = 32768
reasoning_options = []

[[my-proxy.models]]
id = "smart-v1"
max_output_tokens = 64000
```

An exact `models` match overrides individual defaults. Here `smart-v1` keeps the 229376-token window and raises only the output limit. Missing values come from discovery, then protocol defaults. Caudra ignores unmatched IDs and logs each once.

- `openai` and `openai-responses` accept only declared `reasoning_options`. Without levels, Caudra omits `reasoning_effort` and shows no level in the footer or task results.
- For `anthropic` and `google`, `reasoning_options = []` disables reasoning controls. Omitting it can pass another model's level to an endpoint that rejects it.

`caudra auth login` can create a custom entry. Choose a slug distinct from built-ins. Invalid TOML exits with code `2` at startup. [Hot reload](/docs/configuration/#hot-reload) reports errors and keeps the last valid file.

### Model limits on a built-in provider

Built-in providers accept only `context_window` and `max_output_tokens` as model overrides.

Use `[[SLUG.models]]` for one model or `[SLUG.model_defaults]` for all:

```toml
[[anthropic.models]]
id = "claude-sonnet-4-6"
context_window = 200000
```

Limits apply in descending priority:

1. Exact `models` entry
2. `model_defaults`
3. Provider limits
4. Curated [model list](#model-list) entry
5. Imported catalog

- A declared window includes the reply, so compaction reserves space for it. The OpenAI Coding Plan still caps it. Declared windows override [Aperture settings](#aperture-overrides).
- Entries require an exact `id` and add no models. Other keys, including `supports_vision` and prices, produce warnings and have no effect.
- [Edits](/docs/configuration/#hot-reload) apply on the next model selection or new session.

### Aperture overrides

Aperture exposes upstream models as `aperture/<upstream>/<model>`.

`[aperture.overrides]` groups settings by upstream provider ID:

```toml
[aperture.overrides.llmserver]
base = "llama-cpp"
context_window = 131072
max_output_tokens = 16384

[aperture.overrides.llmserver.models."qwen-3.6"]
context_window = 262144
supports_vision = true
```

Upstream settings apply to all its models. Entries under `models` accept the same keys except `models` and override individual fields. Quote dotted IDs such as `"qwen3.6"` to avoid nested TOML tables.

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `context_window` | integer | unset | Tokens of context |
| `max_output_tokens` | integer | unset | The most tokens one response may hold |
| `supports_thinking` | bool | unset | The models accept extended thinking |
| `supports_vision` | bool | unset | The models accept images |
| `base` | string | unset | The native provider an opaque upstream works like, such as `llama-cpp`, `google`, or `anthropic`. Caudra warns about a value it does not know and ignores it |
| `path_prefix` | string | `/v1`, `/v1beta` for Gemini routes, none for Anthropic and Z.AI | The path Caudra sends ahead of each request, which Aperture appends to the upstream base URL. Set it to `""` when that URL already has its own path |
| `models` | table | `{}` | Overrides for single models, keyed by model id, which win key by key. Quote an id that holds a dot, such as `models."qwen-3.6"` |

Aperture appends `/v1` to the upstream base URL, except for Gemini (`/v1beta`), Anthropic (no prefix), and Z.AI (no prefix). Set `path_prefix = ""` if the URL already includes the path. For Z.AI, use the full API root, such as `https://api.z.ai/api/paas/v4`.

### Accounts

`[[SLUG.accounts]]` orders a provider's [accounts](/docs/accounts/) by priority and `[SLUG.switching]` controls Auto switching.

These tables leave other built-in settings unchanged:

```toml
[anthropic.switching]
strategy = "paced"
prefer_below = 25

[[anthropic.accounts]]
name = "personal"

[[anthropic.accounts]]
name = "api"
fallback = true
```

A `[SLUG.switching]` table takes these keys:

| Field | Type | Default | Min | Max | Description |
|-------|------|---------|-----|-----|-------------|
| `strategy` | string | `drain` | - | - | How Auto picks an account. `drain` takes the account whose quota resets soonest, so quota that would expire gets used first. `ordered` takes the first usable account in `accounts` order and returns to it after its quota resets. `paced` takes the account furthest ahead of its quota schedule |
| `switch_below` | integer | `5` | 0 | 99 | The quota left in a watched window, in percent, below which a session moves to another account at its next request, even when that loses a warm prompt cache. It has to be lower than `prefer_below` |
| `prefer_below` | integer | `20` | 1 | 100 | The quota left in a watched window, in percent, below which a session moves to another account once its prompt cache is cold anyway, such as in a new session or after compaction |
| `windows` | string[] | every window the provider reports for the model | - | - | The quota windows the thresholds watch: `5h`, `weekly`, and `monthly` |

Each `[[SLUG.accounts]]` entry takes these keys:

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `name` | string | required | The account name, which `caudra auth login --name` saves an account under and `caudra auth use` selects. It takes lowercase letters, digits, `-`, and `_`, and `auto` is reserved |
| `api_key` | string | unset | This account's API key, as plain text or as text holding `{env:NAME}` or `{file:PATH}` references that Caudra reads each time it needs the key. It takes the place of the key `caudra auth login` saved under the account's name |
| `fallback` | bool | `false` | Let Auto move a subscription session onto this pay-per-token account, which it does only when every subscription is spent. A subscription account ignores it |
| `lend_only` | bool | `false` | Keep this account out of this machine's own sessions. Caudra still stores it, keeps its sign-in fresh, reads its quota, and lends it to the nodes a hub assigns it to. It cannot be pinned |

See [How Auto switches](/docs/accounts/#how-auto-switches) for what the thresholds do.

Top-level `[switching]` lets Auto switch subscriptions across providers when the current provider runs low. It requires at least two listed providers:

```toml
[switching]
providers = ["anthropic", "openai"]
```

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `providers` | string[] | required | The provider slugs Auto may move a conversation across, in the order it tries them, when every subscription of the conversation's provider is spent or running low. The conversation moves to a subscription account of the next provider with quota left, on a model of the same size, and comes back once its own provider has quota again. Leave the table out to keep every conversation on its provider |

See [Across providers](/docs/accounts/#across-providers) for which model the conversation moves to and when it comes back.

### Editing in the web UI

The [web server](/docs/serve/) edits `providers.toml` through `Providers` on its machine and each [managed node](/docs/serve/nodes/#manage-a-node).

- [`Form` and `Edit as TOML`](/docs/serve/node-settings/#node-providers) show supported fields and the original tables respectively. Saves preserve comments, layout, and table positions.
- Built-in forms omit ignored keys. Saves reject new or changed ignored keys but preserve existing ones.
- `Form` accepts plain keys and references. A blank field preserves the key. `Send no key` writes `api_key = ""`.
- In TOML, `api_key = "<hidden>"` preserves a hidden key. Only whole `{env:}` or `{file:}` references appear unchanged.
- Changing the `base_url` origin requires replacing a written key. Saved keys, account keys, and environment keys require approval before use at the new origin. Built-ins include their variable unless `api_key = ""`.
- A hub rejects changes that would end existing loans. Borrowed custom providers are read-only and stay outside the node's file.
- Edit `accounts` and `switching` separately with [`/providers`](/docs/accounts/) or the provider card in `Providers`.

### Renaming a provider

`Rename` on a machine's `Providers` tab changes a custom provider's model IDs from `old-slug/model` to `new-slug/model`.

The rename moves these settings and records:

- its tables in this file, in place with their comments, and its entry in the top-level `[switching]` order
- its saved accounts and their usage history
- the models chosen, recent, and marked as favorites, thinking levels, and pstack roles
- `[provider] default_model` and the keys of `[agent.steering.models]` in the global `caudra.toml`

Old model IDs keep working. Running sessions switch on the next turn. Caudra refuses built-ins, providers defined or supplied with accounts by a managing hub, and slugs already used by providers, saved accounts, or history. Retry an interrupted rename or restart to finish it.

- Project files and `allowed_models` or `excluded_models` patterns stay unchanged. Caudra lists patterns that match only the old slug and conflicting steering keys left for you to merge.
- Without `api_key`, a populated old variable becomes `api_key = "{env:OLD_SLUG_API_KEY}"`. Otherwise Caudra reports the switch to the new variable. For `<SLUG>_BASE_URL`, the notice names both variables so you can move the value.
- Hub loans and leases follow the new slug. Nodes move local settings without writing the borrowed definition. Offline nodes catch up on reconnect. Nodes apply renames in order and resume interrupted moves at startup.
- Reusing a removed slug clears the node's pinned hub account. A node stops the move, clears the pin, and logs why when it defines its own provider under either slug, saves an account of the same name under both, or keeps failing to finish.

### Decision endpoints

One active `[decisions.<name>]` endpoint handles [Auto mode](/docs/permissions/auto-mode/) and [`decide()` and `rerank()`](/docs/code/#decisions-and-reranking).

Without a selection, decisions are off. Shared deadlines, features, and thresholds belong in [`[decisions]`](/docs/configuration/#decisions) in `caudra.toml`.

`caudra auth login --decision` and `Decision models` in `/login` offer five presets:

- `TypeSafe Jev` (`typesafe`)
- `OpenAI Luna` (`openai`)
- `Google Gemini Decision` (`google`)
- `GitHub Copilot Luna Decisions` (`copilot`)
- `GitHub Copilot Enterprise` (`copilot-enterprise`)

Custom endpoints ask for a name, protocol, base URL, model, and key. Login writes the table, saves the key, and activates a new endpoint. Signing in again replaces the key without switching endpoints. Each preset falls back to the variable in its comment.

```toml
[decisions.typesafe]   # TYPESAFE_API_KEY
protocol = "typesafe"
base_url = "https://api.typesafe.ai"
model = "jev-latest"

[decisions.openai]   # OPENAI_API_KEY
protocol = "openai"
base_url = "https://api.openai.com/v1"
model = "gpt-6-luna"

[decisions.google]   # GEMINI_API_KEY
protocol = "google"
base_url = "https://generativelanguage.googleapis.com/v1beta"
model = "gemini-decision-1"

[decisions.copilot]
protocol = "copilot"
base_url = "https://api.githubcopilot.com"
model = "gpt-6-luna-decisions"
```

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `protocol` | string | required | Decision wire protocol: `typesafe`, `openai`, `google`, or `copilot`. Never inferred from the URL. `copilot` signs in with your Copilot account and picks the wire by model: System One for `microsoft-decision` models, OpenAI Decisions for the rest. |
| `base_url` | string | required | Decision API base URL. TypeSafe takes a root such as `https://api.typesafe.ai` and appends `/v1/systemone`. OpenAI and Google take a versioned base, such as `https://api.openai.com/v1` or `https://generativelanguage.googleapis.com/v1beta`, and append `/decisions`. A path prefix stays, and a full endpoint is rejected. Copilot takes only an HTTPS root: `https://api.githubcopilot.com`, another `githubcopilot.com` host, or `https://copilot-api.<enterprise host>`, and appends `/v1/decisions` or `/v1/systemone`. `{env:NAME}` reads the base from the environment. HTTPS is required, except for numeric loopback HTTP or with `allow_http`. No credentials, query, fragment, whitespace, or control characters. |
| `model` | string | `jev-latest` for typesafe, `gpt-6-luna` for openai, `gemini-decision-1` for google, `gpt-6-luna-decisions` for copilot | Decision model identifier, nonblank and without control characters. |
| `api_key` | string | unset | The API key, as plain text or as text holding `{env:NAME}` or `{file:PATH}` references. Caudra reads the references each time it needs the key. An unset variable or a missing file anywhere in it gives no key, and so does one that holds only whitespace. Caudra uses a key saved by `caudra auth login` first, then this one. Without this key, Caudra reads the variable the table falls back to, if any, such as `OPENAI_API_KEY`. A built-in provider reads its own variable beside this key too. `""` turns off this key and that variable |
| `allow_http` | boolean | `false` | Opt-in for plain HTTP to a non-loopback host. Use only with transport protection you control, such as a trusted encrypted tunnel. |
| `images` | boolean | `true` for openai, google, and copilot, `false` for typesafe and copilot's `microsoft-decision` models | Whether features such as `browser` may send screenshots to this endpoint. `false` keeps it to text. TypeSafe and Copilot's `microsoft-decision` models take text only and refuse `true`. |
| `usage_provider` | string | the provider of the preset at the same address, else a provider in this file whose `base_url` has the same host and port | Slug of the provider whose usage this endpoint's spend counts under. Usage views list the endpoint beneath that provider, and the provider's total includes it. A slug that names no built-in or configured provider logs a warning, and the endpoint then counts under no provider. A hub lends an endpoint without it, because the slug may name no provider on the node that borrows it, so that node infers the provider from its own. |

Set `base_url` without the appended API path. Full endpoints fail validation.

| `protocol` | Base URL | Appended path |
| --- | --- | --- |
| `typesafe` | Root or prefix such as `http://127.0.0.1:8080/typesafe` | `/v1/systemone`, preserving the prefix |
| `openai` | Versioned root such as `https://api.openai.com/v1` | `/decisions` |
| `google` | Versioned root such as `https://generativelanguage.googleapis.com/v1beta` | `/decisions` with `x-goog-api-key` |
| `copilot` | `https://api.githubcopilot.com` or `https://copilot-api.<host>` | `/v1/systemone` for text-only `microsoft-decision-*` models such as `microsoft-decision-1`. `/v1/decisions` otherwise, including the default `gpt-6-luna-decisions`. |

Copilot uses your sign-in and neither accepts nor prompts for `api_key`.

- Sign in with `caudra auth login copilot` for HTTPS roots under `githubcopilot.com`. `GH_COPILOT_TOKEN` and `COPILOT_GITHUB_TOKEN` also work.
- For `copilot-api.<host>`, first run `caudra auth login copilot-enterprise` for that host. The Enterprise preset needs that sign-in to obtain its address. No other host receives your GitHub token.
- Startup, endpoint switches, and tests read your sign-in. Restart after signing in again to replace the running engine's token.
- Copilot reports unavailable plan models when you call them. Caudra skips plan checks, lists no cost for unpriced Copilot decisions, and never lends a hub's Copilot endpoint to nodes.

Configuring an endpoint authorizes sending decision context there. HTTPS and HTTP on numeric loopback (`127.0.0.1` or `[::1]`) need no extra setting. Elsewhere, including `localhost`, private addresses, and CGNAT, HTTP requires `allow_http = true`. This sends context and keys without TLS, so use a trusted encrypted tunnel or equivalent protection.

For local or tunneled ninfer, use `openai` and the served model name. `decision-1` is distinct from Luna:

```toml
[decisions.local]
protocol = "openai"
base_url = "http://127.0.0.1:8080/v1"
model = "decision-1"

[decisions.tunnel]
protocol = "openai"
base_url = "http://100.64.0.2:8080/v1"
model = "decision-1"
allow_http = true
```

Only numeric loopback bypasses the [network proxy](/docs/cli/#network-proxies) by address. Requests never follow redirects.

Caudra checks keys in this order:

1. The login key under `auth/decisions/<name>.json` in the state directory.
2. The table's `api_key`. An empty string disables the preset variable.
3. The preset variable for a matching address. Custom endpoints read only explicitly referenced variables.

Variables come from the process or global `.env`, never a project `.env`. Without a key, local servers receive none. `TYPESAFE_BASE_URL` and `OPENAI_BASE_URL` require explicit references such as `base_url = "{env:TYPESAFE_BASE_URL}"`.

| Command | Result |
| --- | --- |
| `caudra decisions use <name\|off>` | Saves the selection globally. The terminal [model controls](#model-jobs) switch every open session in that process immediately. |
| `caudra decisions list` | Lists endpoints, key sources, and the active selection. |
| `caudra decisions test [name]` | Sends one fixed question to the named or active endpoint and reports latency. |
| `caudra auth logout --decision <name>` | Removes the table and saved key. Removing the active table disables decisions. A missing active table logs a warning naming it. |
| `caudra decisions rename <from> <to>` | Moves the table, key, and [`/usage`](/docs/token-economy/#lifetime-spend) spend. Active status and [hub loans](/docs/serve/hub/#hub-models) follow the name. An interrupted rename finishes on the next read. |

Other processes and headless runs read the selection at startup. Reselect or restart to reload an edited endpoint. The web UI's [`Models` tab](/docs/serve/node-settings/#node-models) adds, tests, switches, renames, and removes endpoints on managed machines.

#### Listed endpoint models

Caudra asks the server of a decision or embedding endpoint for its models, so you can select one instead of typing its name.

| Place | What you can do |
| --- | --- |
| `/login` | After the key, select a listed model or type any name. |
| `Decisions` and `Embeddings` in `/model` | Select another model below the endpoints. The endpoint switches to it and becomes active, and keeps its name, key, and usage history. |
| `Model` in the web UI's [`Models` tab](/docs/serve/node-settings/#add-or-change-a-model-endpoint) | Select a listed model or type any name. |

- Models come first when the server or their name says they fit. `Other models` holds those the server says nothing about, so test one before you rely on it.
- Caudra leaves out models the server marks for another use. It reads `supported_endpoints`, Google's `supportedGenerationMethods`, and the type or output fields of Together AI, GitHub Copilot, and OpenRouter.
- A new embedding model that reports its vector widths clears `dimensions` if the model does not support that width.
- A saved key goes only to the address it was saved for.
- If the server does not answer or has no list, Caudra shows the reason and you can still type a name.
- Endpoints [borrowed from a hub](/docs/serve/hub/#hub-models) keep the model the hub chose.

#### Decision prices

[`/usage`](/docs/token-economy/#lifetime-spend) counts calls that reach a decision endpoint under `decision`, grouped by `usage_provider` and endpoint.

- Prices per 1M tokens use the returned model ID, then the configured `model`. Above a threshold, long rates apply to the entire prompt.
- Cached answers cost nothing. Unlisted models such as local `decision-1` add tokens and an unpriced turn.

| Protocol | Models | Input | Cache read | Cache write | Output | Prompts past a threshold |
|----------|--------|-------|------------|-------------|--------|--------------------------|
| `google` | `gemini-decision-2` | $0.10 | free | free | free | same rates |
| `google` | `gemini-decision-1` | $0.10 | free | free | free | same rates |
| `openai` | `gpt-6-luna` | $0.10 | $0.01 | $0.125 | free | past 272K tokens: $0.20 input, $0.02 cache read, $0.25 cache write |
| `typesafe` | `jev-1.16`, `jev-preview` | $0.021 until 2027-01-01, then $0.042 | free | free | free | same rates |
| `typesafe` | `jev-1.14`, `jev-1.13`, `jev-latest` | $0.042 | free | free | free | same rates |

### Image endpoints

The agent calls `image_generate` as [`image.generate()` in `code`](/docs/code/#image-generation) with one image model at a time.

Image models have separate IDs from chat models and jobs, such as `bfl/flux-2-pro`. These backends need no configuration:

| Backend | Service | Signs in with |
|---------|---------|---------------|
| `chatgpt` | ChatGPT subscription | the `openai` subscription login |
| `openai` | OpenAI API | an API key of the `openai` provider |
| `google` | Google Gemini | an API key of the `google` provider |
| `openrouter` | OpenRouter | an API key of the `openrouter` provider |
| `xai` | xAI | an API key of the `xai` provider |
| `bfl` | Black Forest Labs | `caudra auth login --image bfl`, or `BFL_API_KEY` |
| `fal` | fal | `caudra auth login --image fal`, or `FAL_KEY` |

`caudra auth status` lists image backends and sign-in availability. `caudra auth login --image <backend>` saves a key under `auth/images/<backend>.json` in the state directory. It overrides a shared chat provider key until `caudra auth logout --image <backend>` deletes it.

Caudra selects the first available setting:

1. `Images` in `/model` or `/model images`. The list shows prices and puts signed-in backends first. `Default` clears your global selection. Changes apply to the next image call in every session.
2. [`[images] model`](/docs/configuration/#images) in the global `caudra.toml`.
3. The first backend in table order that can sign in, using its default model.

Custom `[images.<name>]` entries appear as `<name>/<model>`:

```toml
[images.together]
wire = "openai"
base_url = "https://api.together.xyz/v1"
api_key = "{env:TOGETHER_API_KEY}"
models = ["black-forest-labs/FLUX.1-schnell"]

[images.local]
wire = "openai"
base_url = "http://127.0.0.1:8080/v1"
models = ["sd-turbo"]
```

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `wire` | string | required | The API the endpoint speaks. `openai` covers any server with OpenAI's `/images/generations` and `/images/edits`, such as Together, DeepInfra, Z.AI, Alibaba Model Studio's compatible mode, LocalAI or stable-diffusion.cpp. |
| `base_url` | string | required | API base URL, such as `https://api.together.xyz/v1`. HTTPS is required, except for numeric loopback HTTP or with `allow_http`. |
| `api_key` | string | unset | The API key, as plain text or as text holding `{env:NAME}` or `{file:PATH}` references. Caudra reads the references each time it needs the key. An unset variable or a missing file anywhere in it gives no key, and so does one that holds only whitespace. Caudra uses a key saved by `caudra auth login` first, then this one. Without this key, Caudra reads the variable the table falls back to, if any, such as `OPENAI_API_KEY`. A built-in provider reads its own variable beside this key too. `""` turns off this key and that variable |
| `allow_http` | boolean | `false` | Opt-in for plain HTTP to a non-loopback host. |
| `models` | string[] | unset | Model ids the Images page of `/model` offers for this endpoint, its default first. |
| `usage_provider` | string | the provider of the preset at the same address, else a provider in this file whose `base_url` has the same host and port | Slug of the provider whose usage this endpoint's spend counts under. Usage views list the endpoint beneath that provider, and the provider's total includes it. A slug that names no built-in or configured provider logs a warning, and the endpoint then counts under no provider. A hub lends an endpoint without it, because the slug may name no provider on the node that borrows it, so that node infers the provider from its own. |

For custom endpoints, `caudra auth login --image <name>` overrides `api_key`. No variable applies by default. Local servers receive no key if neither source provides one. Requests follow [proxy settings](/docs/cli/#network-proxies).

#### Listed image models

`Images` in `/model` and the web UI's `Models` tab add the image models that your signed-in backends list. Selecting one saves it as `<backend>/<model>`.

- OpenAI, Google, OpenRouter, xAI, and custom endpoints with `wire = "openai"`, `"openrouter"`, or `"gemini"` are asked. A ChatGPT subscription, Black Forest Labs, and fal show only the models Caudra knows.
- A custom endpoint's model appears only if the server marks it for images, such as with `/v1/images/generations` in `supported_endpoints`. Add other models to `models`.
- Caudra never uses a listed model unless you select it.

#### Image prices

The image card shows the cost of each call in US dollars when a price is available.

| Display | Source |
| --- | --- |
| `$0.04` | Backend charge |
| `≈$0.04` | Estimate from the signed model list |
| `plan` | Subscription |
| Blank | Unlisted model |

Accepted calls count toward session spend, run budgets, and [`/usage`](/docs/token-economy/#lifetime-spend) under `image`. Cancelling before delivery still costs the listed price. Prices can change between releases. Megapixel pricing charges the first megapixel of each image separately and rounds each additional megapixel up.

| Model | Price | Notes |
|-------|-------|-------|
| `chatgpt/gpt-image-2.5-sunburst` | the subscription plan | The most capable GPT Image model and the better editor |
| `chatgpt/gpt-image-2.5-flare` | the subscription plan | Faster than Sunburst at the same price |
| `openai/gpt-image-2.5-sunburst` | per 1M tokens: $5 text input, $8 image input, $30 image output |  |
| `openai/gpt-image-2.5-flare` | per 1M tokens: $5 text input, $8 image input, $30 image output |  |
| `google/gemini-nano-banana-2.1` | per 1M tokens: $1.5 text input, $1.5 image input, $30 image output |  |
| `google/gemini-3-pro-image` | per 1M tokens: $2 text input, $2 image input, $120 image output |  |
| `openrouter/openai/gpt-image-2.5-sunburst` | per 1M tokens: $5 text input, $8 image input, $30 image output |  |
| `openrouter/openai/gpt-image-2.5-flare` | per 1M tokens: $5 text input, $8 image input, $30 image output |  |
| `openrouter/google/gemini-nano-banana-2.1` | per 1M tokens: $1.5 text input, $1.5 image input, $30 image output |  |
| `openrouter/google/gemini-3-pro-image` | per 1M tokens: $2 text input, $2 image input, $120 image output |  |
| `openrouter/black-forest-labs/flux.2-pro` | $0.03 for the first megapixel, $0.03 for each further one |  |
| `openrouter/black-forest-labs/flux-3-image` | $0.048 per image | Priced at 1K: 768 px costs $0.041, 2K $0.10 and 4K $0.607 |
| `openrouter/bytedance-seed/seedream-5-0-pro` | $0.045 per image, $0.003 per reference image | High resolution costs $0.09 |
| `openrouter/x-ai/grok-imagine-image-2.0` | $0.04 per image, $0.06 at `medium`, $0.01 per reference image | Priced at 1K: 2K costs $0.02 more |
| `openrouter/qwen/qwen-image-3-pro` | $0.04 per image, $0.003 per reference image | Priced at 1K: 2K costs $0.075 |
| `openrouter/recraft/recraft-v4.1-pro` | $0.21 per image |  |
| `xai/grok-imagine-image-2.0` | $0.04 per image, $0.01 per reference image |  |
| `bfl/flux-2-pro` | $0.03 for the first megapixel, $0.015 for each further one, $0.015 per reference megapixel |  |
| `fal/fal-ai/flux-2-pro` | $0.03 for the first megapixel, $0.015 for each further one, $0.015 per reference megapixel |  |

### Embedding endpoints

An embedding endpoint turns text into vectors that place similar meanings close together. The `code` tool's [`embeddings` module](/docs/code/#embeddings) and [apps](/docs/apps/#embeddings) use the active one. Nothing else sends it text except the tests you start.

`providers.toml` supports one active `[embeddings.<name>]` at a time. Version 2 reserved `embeddings`. Include `version = 2` or newer when writing these tables. Without `version`, Caudra assumes version 1.

If a version 1 provider uses that name, startup stops. Rename the provider and its model references, then sign in again because saved keys retain the old name.

`caudra auth login --embedding` and `Embedding models` in `/login` offer six presets and a custom option.

- Custom endpoints need a name, base URL, model, and key. The CLI also accepts an optional vector width.
- Login writes the table, saves the key, and activates the new endpoint if none is active.
- Each preset falls back to the variable in its comment.

```toml
[embeddings.openai]   # OPENAI_API_KEY
protocol = "openai"
base_url = "https://api.openai.com/v1"
model = "text-embedding-3-small"

[embeddings.gemini]   # GEMINI_API_KEY
protocol = "openai"
base_url = "https://generativelanguage.googleapis.com/v1beta/openai"
model = "gemini-embedding-2"

[embeddings.mistral]   # MISTRAL_API_KEY
protocol = "openai"
base_url = "https://api.mistral.ai/v1"
model = "mistral-embed"

[embeddings.voyage]   # VOYAGE_API_KEY
protocol = "openai"
base_url = "https://api.voyageai.com/v1"
model = "voyage-4"

[embeddings.jina]   # JINA_API_KEY
protocol = "openai"
base_url = "https://api.jina.ai/v1"
model = "jina-embeddings-v5-text-small"

[embeddings.ollama]
protocol = "openai"
base_url = "http://127.0.0.1:11434/v1"
model = "embeddinggemma"
```

| Field | Type | Default | Min | Max | Description |
|-------|------|---------|-----|-----|-------------|
| `protocol` | string | required | - | - | Embedding wire protocol. `openai` covers OpenAI's `/embeddings` and every server compatible with it, such as Gemini, Mistral, Voyage AI, Jina AI, Ollama, vLLM, llama.cpp or LM Studio. |
| `base_url` | string | required | - | - | Versioned API base URL, such as `https://api.openai.com/v1`. Caudra appends `/embeddings`, and a full endpoint is rejected. HTTPS is required, except for numeric loopback HTTP or with `allow_http`. No credentials, query, fragment, whitespace, or control characters. |
| `model` | string | required | - | - | Embedding model identifier, nonblank and without control characters. |
| `dimensions` | integer | unset | 1 | 65536 | Vector width to ask for, checked against each answer. Unset takes the model's own width. Set it only for a model trained for shorter vectors (Matryoshka), such as `text-embedding-3-small`. When a server ignores the width, Caudra shortens the vectors of models it knows to be trained for it, and refuses the answer of any other. |
| `api_key` | string | unset | - | - | The API key, as plain text or as text holding `{env:NAME}` or `{file:PATH}` references. Caudra reads the references each time it needs the key. An unset variable or a missing file anywhere in it gives no key, and so does one that holds only whitespace. Caudra uses a key saved by `caudra auth login` first, then this one. Without this key, Caudra reads the variable the table falls back to, if any, such as `OPENAI_API_KEY`. A built-in provider reads its own variable beside this key too. `""` turns off this key and that variable |
| `allow_http` | boolean | `false` | - | - | Opt-in for plain HTTP to a non-loopback host. Use only with transport protection you control, such as a trusted encrypted tunnel. |
| `usage_provider` | string | the provider of the preset at the same address, else a provider in this file whose `base_url` has the same host and port | - | - | Slug of the provider whose usage this endpoint's spend counts under. Usage views list the endpoint beneath that provider, and the provider's total includes it. A slug that names no built-in or configured provider logs a warning, and the endpoint then counts under no provider. A hub lends an endpoint without it, because the slug may name no provider on the node that borrows it, so that node infers the provider from its own. |

`protocol = "openai"` appends `/embeddings` to a versioned `base_url` and sends the model, the texts, and any vector width or role. A full endpoint URL fails validation.

- Use the model ID your OpenAI-compatible server serves, including Ollama, llama.cpp, or vLLM. `/login`, `/model`, and the web UI [list them](#listed-endpoint-models).
- [Decision endpoint rules](#decision-endpoints) govern proxies and HTTP. Outside numeric loopback, HTTP requires `allow_http = true`.
- A saved key in `auth/embeddings/<name>.json` under the state directory overrides `api_key`, which overrides the preset variable. Without a key, requests send none.

#### Shorter vectors

Models trained for shorter vectors, also called Matryoshka models, keep most of a text's meaning in the first values of its vector. Set `dimensions` to use a shorter vector for every call, or pass it to a single [`embeddings` call](/docs/code/#embeddings). Shorter vectors take less space and rank slightly less precisely.

- Caudra sends the width as `dimensions`, or as `output_dimension` to Voyage AI and Mistral.
- When a server ignores the width, Caudra shortens the vectors itself for these models: `gemini-embedding`, `embeddinggemma`, `text-embedding-3`, `voyage-4`, `jina-embeddings-v3` to `v5`, `codestral-embed`, `qwen3-embedding`, `nomic-embed-text-v1.5`, and `mxbai-embed-large`.
- For any other model, an answer of another width fails with an error naming both widths. Cutting such a vector would lose its meaning.
- Every vector has length 1 again after shortening.

#### Queries and documents

Many models embed a search query and the documents it searches differently. Caudra tells these apart where it knows how:

| Endpoint or model | What Caudra sends |
| --- | --- |
| Voyage AI | `input_type` of `query` or `document` |
| Jina AI | `task` of `retrieval.query` or `retrieval.passage` |
| `gemini-embedding-2`, `embeddinggemma` on any server | The prompt the model's makers put before each text |
| Any other | The text as it is |

#### Manage embedding endpoints

The web UI's [`Models` tab](/docs/serve/node-settings/#node-models) offers the same endpoint controls.

| Command | Result |
| --- | --- |
| `caudra embeddings use <name\|off>` | Switches endpoints like `Embeddings` in `/model`. |
| `caudra embeddings list` | Shows model, width, host, key source, and active status. `caudra auth status` also lists endpoints. |
| `caudra embeddings test [name]` | Embeds one word on the named or active endpoint and reports width and latency. |
| `caudra auth logout --embedding <name>` | Removes the saved key and table. If active, leaves no endpoint selected. |
| `caudra embeddings rename <from> <to>` | Renames the endpoint like `caudra decisions rename`. |

### Plans

Provider plans can differ in base URL or default model.

`caudra auth login <provider>` prompts you to choose among multiple plans. You can also select a plan in `providers.toml`:

```toml
[mistral]
plan = "coding"

[zai]
plan = "coding"
```

Current plans:

| Provider | Plan | What it does |
|----------|------|--------------|
| Mistral | `standard` | Standard at `https://api.mistral.ai/v1`, default `mistral/mistral-medium-latest` |
| Mistral | `coding` | Vibe / Coding at `https://api.mistral.ai/v1`, default `mistral/mistral-vibe-cli-latest` |
| Z.AI | `standard` | Pay-as-you-go at `https://api.z.ai/api/paas/v4`, default `zai/glm-5.3` |
| Z.AI | `coding` | Coding plan at `https://api.z.ai/api/coding/paas/v4`, default `zai/glm-5.3` |

`<SLUG>_BASE_URL` overrides both the plan and the file's `base_url`.

## Dynamic Providers

An executable script in `providers/` adds a custom provider or proxy.

Use `~/.config/caudra/providers/` on Linux and macOS or `%APPDATA%\caudra\providers\` on Windows. The script must handle these subcommands:

| Subcommand | Timeout | What it does |
|------------|---------|--------|
| `info` | 5s | Return JSON with `display_name`, `base` provider, `has_auth` |
| `models` | 5s | Return JSON array of model entries (optional) |
| `resolve` | 30s | Return auth JSON (`base_url`, `headers`) |
| `login` | interactive | OAuth or credential flow |
| `logout` | interactive | Clear credentials |
| `refresh` | 30s | Refresh auth tokens |

Each new agent calls `resolve`. Read tokens from disk to pick up sign-in changes from other processes.

`base` selects a built-in model catalog: `anthropic`, `openai`, `google`, `copilot`, `copilot-enterprise`, `ollama`, `llama-cpp`, `mistral`, `zai`, `deepseek`, `openrouter`, `synthetic`, `tensorx`, `opencode`, `xai`, `aperture`.

For additional models, implement `models` with this response:

```json
[{"id": "my-model-v2", "context_window": 200000, "max_output_tokens": 16384}]
```

Only `id` is required. Without `models`, Caudra uses the base catalog.

| Optional field | Default or format |
| --- | --- |
| `context_window` | 128K |
| `max_output_tokens` | 16K |
| `pricing` | `{input, output, cache_write, cache_read}` per 1M tokens |
| `supports_tool_examples`, `supports_thinking` | Inherit from the base provider |
| `requires_thinking` | `false`. Enabling it implies `supports_thinking` and sets at least minimal effort for APIs that reject `off`. |
| `supports_vision` | Inherits from the base provider. `false` disables image input and `view_image`. |

For `llama-cpp`, `thinking_fields` can replace token budgets with native JSON request fields for each mode:

```json
[{
  "id": "reasoning-model",
  "supports_thinking": true,
  "thinking_fields": {
    "off": {"reasoning_effort": "none"},
    "adaptive": {"reasoning_effort": "medium"},
    "low": {"reasoning_effort": "low"},
    "medium": {"reasoning_effort": "medium"},
    "xhigh": {"reasoning_effort": "xhigh"}
  }
}]
```

All modes are optional. `off` disables thinking and `adaptive` enables it without a selected level. Other keys name effort levels: `none`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max`. Caudra chooses among declared levels, trying lower ones first.

Fragments can also set nested fields such as template switches:

```json
"thinking_fields": {
  "off": {"chat_template_kwargs": {"enable_thinking": false}},
  "adaptive": {"chat_template_kwargs": {"enable_thinking": true}}
}
```

- Named modes send only the configured fields. Undeclared modes use `thinking_budget_tokens`.
- `/thinking <budget>` selects a declared level. Without levels, Caudra sends `adaptive` plus `thinking_budget_tokens`.
- Omitting `thinking_fields` retains standard llama.cpp behavior.

Dynamic model IDs use `{slug}/{model_id}`, for example `myproxy/claude-sonnet-4-6`.

### Script Name Rules

A dynamic provider needs an executable script with a unique name.

- Start with a letter or digit.
- Use only letters, digits, underscores, and hyphens after that.
- Avoid built-in provider slugs.
