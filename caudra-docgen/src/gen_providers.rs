use std::fmt::Write;

use caudra_config::example;
use caudra_config::files;
use caudra_config::images::{IMAGE_BACKENDS, ImageCredential};
use caudra_config::providers::{BUILTIN_IGNORED_FIELDS, BUILTIN_MODEL_FIELDS, PROVIDERS_FORMAT};
use caudra_providers::copilot_auth::ENTERPRISE_HOST_ENV;
use caudra_providers::decision_pricing::{self, DecisionModelEntry};
use caudra_providers::images::ImagePricing;
use caudra_providers::manifest::{ManifestRegistry, ProviderManifest};
use caudra_providers::model::{ModelEntry, ModelPricing};
use caudra_providers::model_data;
use caudra_providers::provider::ProviderKind;
use caudra_providers::{EFFORT_LEVELS, ModelMarker};
use jiff::civil::Date;
use strum::IntoEnumIterator;

use crate::gen_regions::{footer, keys_table, reference};
use crate::page_header;

const MODEL_LIST: &str = r#"## Model list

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

Report incorrect prices, limits, or missing models by issue or pull request at [caudra/models](https://github.com/caudra/models)."#;

const MODEL_JOBS_NOTE: &str = r#"## Model jobs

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

Automatic selection uses the first entry as an exact ID, so that entry must name a model the endpoint serves."#;

const AUTH_RELOADING: &str = r#"## Auth Reloading

Caudra rereads saved sign-ins and environment keys on `/new`, retry, and session load.

- The next session picks up `caudra auth login` in another terminal or changes to its environment without restarting.
- A provider can combine subscriptions and API keys. `ANTHROPIC_API_KEY=sk-1,sk-2` creates one account per key.
- Running conversations pick up another process's sign-in, sign-out, or [provider account](/docs/accounts/) selection at the next [cold point](/docs/accounts/#how-auto-switches)."#;

const BASE_URL_OVERRIDES: &str = r#"## Base URL Overrides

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
| Copilot and Copilot Enterprise | Both ignore overrides. GitHub supplies the account endpoint for Copilot. Enterprise uses the sign-in host. |"#;

const LONG_CONTEXT_NOTE: &str = r#"Recent Claude models support 1M tokens, but Caudra defaults to 372k input tokens to limit cost and latency.

- The separate output allowance leaves more room before compaction. Append `-1m`, as in `claude-sonnet-4-6-1m`, for the full window. For other sizes, set [`context_window`](#model-limits-on-a-built-in-provider) in `providers.toml`.
- Above 100k prompt tokens including cached input, `claude-haiku-5-5` charges five times the listed rates for the entire request. Caudra reports the same cost."#;

const GOOGLE_NOTE: &str = r#"Google API requests require a `GEMINI_API_KEY` from [Google AI Studio](https://aistudio.google.com/apikey).

- `gemini-4-argon` requires a project with billing. The free tier offers `google/gemini-3.8-flash`. Copilot Pro+, Max, Business, and Enterprise cover `copilot/gemini-4-argon`.
- Google AI Pro and Ultra cover browser use of AI Studio. Google bills API requests separately. Google prohibits third-party use of Gemini CLI or Antigravity sign-in and can suspend accounts for it, so Caudra offers no Google sign-in.
- Dated prices switch from the first to the second rate at 00:00 UTC on the listed date without an update.
- Gemini 3 and 4 always think. `off` selects the lowest supported level."#;

const ANTHROPIC_OAUTH_NOTE: &str = r#"Anthropic's terms limit Claude Pro and Max subscriptions to official clients.

`caudra auth login anthropic` uses browser OAuth with Claude Code's public client registration. OAuth or request changes can break sign-in. Caudra stores tokens in the state directory, refreshes them automatically, and shows limits in `/usage`. Subscription requests go only to `api.anthropic.com`, regardless of `ANTHROPIC_BASE_URL`."#;

const BEDROCK_NOTE: &str = r#"#### Amazon Bedrock

`CLAUDE_CODE_USE_BEDROCK=1` routes all Anthropic requests through AWS Bedrock with the same models and features.

Set `AWS_REGION` and choose one sign-in method:

| Method | Env vars |
|--------|----------|
| IAM credentials | `AWS_ACCESS_KEY_ID` + `AWS_SECRET_ACCESS_KEY` (and optionally `AWS_SESSION_TOKEN`) |
| Credentials file | `AWS_PROFILE` (defaults to `default`), reads `~/.aws/credentials` |
| Bearer token | `AWS_BEARER_TOKEN_BEDROCK` |
| Gateway proxy | `CLAUDE_CODE_SKIP_BEDROCK_AUTH=1` + `ANTHROPIC_BEDROCK_BASE_URL` (skips signing, useful behind a proxy that handles auth) |

`ANTHROPIC_MODEL` overrides the model and `ANTHROPIC_BEDROCK_BASE_URL` overrides the endpoint. Existing Claude Code variables work unchanged."#;

const XAI_OAUTH_NOTE: &str = r#"`caudra auth login xai` uses the official Grok CLI OAuth client and refreshes tokens automatically.

- Desktop login defaults to a browser. Use a device code over SSH or in containers. Login offers to reuse `~/.grok/auth.json` without modifying it.
- `XAI_BASE_URL` affects only API key requests, never the OAuth proxy.
- HTTP `426` means the proxy requires a newer Grok CLI version. Set `CAUDRA_XAI_CLIENT_VERSION` to the version in the error until you update Caudra."#;

const COPILOT_OAUTH_NOTE: &str = r#"`caudra auth login copilot` prints a URL and one-time code and opens a browser when available.

Approve the code on GitHub. Login uses OpenCode's public OAuth app with only `read:user`. The token never expires. Sign in again if GitHub revokes it.

- `--method import` reuses a token from `gh`, the Copilot editor plugin, or the system keyring. Caudra saves it in the state directory and shows `token` in `caudra auth status`.
- `GH_COPILOT_TOKEN` or `COPILOT_GITHUB_TOKEN` overrides the saved token.
- Copilot rejects prompts over its separate input limit even when the total window has room. Caudra compacts at that limit with output space separate."#;

const COPILOT_ENTERPRISE_NOTE: &str = r#"Copilot Enterprise lets you stay signed in to GitHub Enterprise and personal GitHub together.

- `caudra auth login copilot-enterprise --hostname company.ghe.com` signs in and saves the host with the token. Omit `--hostname` for a prompt. `company` expands to `company.ghe.com`.
- `--method import` reads `gh` and Copilot plugin tokens only for that host.
- CI requires both `GH_COPILOT_ENTERPRISE_TOKEN` and `GH_COPILOT_ENTERPRISE_HOST`. A token alone causes an error.
- Requests go only to `https://copilot-api.<host>`, the same address OpenCode uses for GitHub Enterprise Cloud with data residency. Other deployments need to serve Copilot there.
- Organization policy limits which Copilot models you can use under `copilot-enterprise/`, such as `copilot-enterprise/gpt-6.1-terra`."#;

const OPENCODE_FREE_MODELS_NOTE: &str = r#"Opencode hides free models by default (`enable_free_models = false`).

Free models use a public fallback without an API key. To list them, add this to `~/.config/caudra/providers.toml`:

```toml
[opencode]
enable_free_models = true
```
"#;

const OPENCODE_GO_SECTION: &str = r#"### Opencode Go

Opencode Go requires `OPENCODE_API_KEY` and accepts any supported model ID.

- API: `https://opencode.ai/zen/go/v1`
- Models: bundled catalog, including Opencode Go
"#;

const MODEL_IDENTIFIERS: &str = r#"## Model Identifiers

The full model ID has the form `provider/model_id`.

```
anthropic/claude-sonnet-4-6
openai/gpt-4.1
xai/grok-4.6
zai/glm-4.7
```

If the model name is unique across providers, the prefix can be omitted."#;

fn providers_toml_section() -> String {
    let mut plan_rows = String::new();
    let mut plan_examples = String::new();
    let mut builtins: Vec<_> = caudra_config::providers::all_builtins();
    builtins.sort_by_key(|b| b.slug);
    let mut wrote_example = false;
    for b in builtins {
        let Some(plans) = b.plans.filter(|p| p.len() > 1) else {
            continue;
        };
        if !wrote_example {
            let _ = writeln!(plan_examples, "```toml");
            wrote_example = true;
        } else {
            let _ = writeln!(plan_examples);
        }
        // Prefer a non-default plan key in the example when one exists.
        let example_key = plans
            .iter()
            .find(|(_, p)| {
                p.base_url != b.default_base_url || p.default_model != Some(b.default_model)
            })
            .unwrap_or(&plans[0])
            .0;
        let _ = writeln!(plan_examples, "[{}]", b.slug);
        let _ = writeln!(plan_examples, "plan = \"{example_key}\"");
        for (key, plan) in plans {
            let mut detail = plan.display_name.to_string();
            if !plan.base_url.is_empty() {
                detail = format!("{detail} at `{}`", plan.base_url);
            }
            if let Some(model) = plan.default_model {
                detail = format!("{detail}, default `{model}`");
            }
            let _ = writeln!(plan_rows, "| {} | `{key}` | {detail} |", b.display_name);
        }
    }
    if wrote_example {
        let _ = writeln!(plan_examples, "```");
    }

    let plans_body = if plan_rows.is_empty() {
        "Each built-in provider offers at most one plan.".to_string()
    } else {
        format!(
            "Provider plans can differ in base URL or default model.\n\n\
`caudra auth login <provider>` prompts you to choose among multiple plans. \
You can also select a plan in `providers.toml`:\n\n\
{plan_examples}\n\
Current plans:\n\n\
| Provider | Plan | What it does |\n\
|----------|------|--------------|\n\
{plan_rows}\n\
`<SLUG>_BASE_URL` overrides both the plan and the file's `base_url`."
        )
    };

    let document = reference(&files::PROVIDERS);
    let provider_fields = keys_table(&document, &[example::providers::PROVIDER]);
    let purpose_fields = keys_table(&document, &[example::providers::PURPOSES]);
    let model_fields = keys_table(&document, &[example::providers::MODELS]);
    let override_fields = keys_table(&document, &[example::providers::UPSTREAM]);
    let switching_fields = keys_table(&document, &[example::providers::SWITCHING]);
    let provider_account_fields = keys_table(&document, &[example::providers::ACCOUNTS]);
    let decision_fields = keys_table(&document, &[example::providers::DECISION_ENDPOINT]);
    let decision_prices = decision_prices_table();
    let image_fields = keys_table(&document, &[example::providers::IMAGE_ENDPOINT]);
    let embedding_fields = keys_table(&document, &[example::providers::EMBEDDING_ENDPOINT]);
    let image_backends = image_backends_table();
    let image_prices = image_prices_table();
    let provider_order_fields = keys_table(&document, &[example::providers::PROVIDER_ORDER]);
    let builtin_ignored = join_and(&BUILTIN_IGNORED_FIELDS.map(|name| format!("`{name}`")));
    let builtin_model = join_and(&BUILTIN_MODEL_FIELDS.map(|name| format!("`{name}`")));
    let reference = footer(&files::PROVIDERS);
    let version = PROVIDERS_FORMAT.latest;

    format!(
        r#"## providers.toml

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
api_key = "{{file:~/.config/llm/key}}"   # without it, Caudra reads MY_PROXY_API_KEY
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

Start with `version = {version}`. Caudra treats missing versions as version 1 and adds the key on save or upgrade. Newer formats stop startup. `version` is reserved.

The [version 6 upgrade](/docs/configuration/#config-file-versions) replaces `api_key_env = "NAME"` with `api_key = "{{env:NAME}}"`.

- Built-ins ignored `api_key_env`. Caudra comments out those lines, redundant variable names, and invalid names.
- If a custom provider set both keys, the variable becomes `api_key`. The written key moves to `[[SLUG.accounts]]` as `config`, its existing Auto name. An existing `config` account stops startup with instructions.
- Keyless custom providers get `api_key = ""` to prevent sending `<SLUG>_API_KEY`, even with account keys. Keyless presets and endpoints whose `base_url` reference prevents preset matching get the same protection.

{reference}

### Provider fields

Each provider table sets connection and model options for one slug.

{provider_fields}
- Without `api_key`, custom providers use `<SLUG>_API_KEY`. An explicit key reads only variables it names. `api_key = ""` sends no key.
- [Variables](/docs/configuration/#environment-variables) come from the process or global `.env`, never project `.env`. Invalid references such as names containing spaces prevent loading. See [Provider accounts](/docs/accounts/#keys-from-the-environment).
- Built-ins retain their protocol, sign-in, and [model list](#model-list), ignoring {builtin_ignored}. Opencode accepts `enable_free_models`. Only {builtin_model} apply in `model_defaults` and `models`. See [Built-in limits](#model-limits-on-a-built-in-provider).
- `discover_models` reads each model's `supported_endpoints` when the server reports it. Caudra leaves out a model whose list lacks the endpoint of the provider's `protocol`: `/v1/chat/completions` for `openai`, `/v1/responses` for `openai-responses`, or `/v1/messages` for `anthropic`. Models without that field stay listed, and so does every `models` entry.

`[SLUG.purposes]` accepts these keys:

{purpose_fields}
### Model fields

Each `[[SLUG.models]]` entry declares one model:

{model_fields}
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

{override_fields}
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

{switching_fields}
Each `[[SLUG.accounts]]` entry takes these keys:

{provider_account_fields}
See [How Auto switches](/docs/accounts/#how-auto-switches) for what the thresholds do.

Top-level `[switching]` lets Auto switch subscriptions across providers when the current provider runs low. It requires at least two listed providers:

```toml
[switching]
providers = ["anthropic", "openai"]
```

{provider_order_fields}
See [Across providers](/docs/accounts/#across-providers) for which model the conversation moves to and when it comes back.

### Editing in the web UI

The [web server](/docs/serve/) edits `providers.toml` through `Providers` on its machine and each [managed node](/docs/serve/nodes/#manage-a-node).

- [`Form` and `Edit as TOML`](/docs/serve/node-settings/#node-providers) show supported fields and the original tables respectively. Saves preserve comments, layout, and table positions.
- Built-in forms omit ignored keys. Saves reject new or changed ignored keys but preserve existing ones.
- `Form` accepts plain keys and references. A blank field preserves the key. `Send no key` writes `api_key = ""`.
- In TOML, `api_key = "<hidden>"` preserves a hidden key. Only whole `{{env:}}` or `{{file:}}` references appear unchanged.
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
- Without `api_key`, a populated old variable becomes `api_key = "{{env:OLD_SLUG_API_KEY}}"`. Otherwise Caudra reports the switch to the new variable. For `<SLUG>_BASE_URL`, the notice names both variables so you can move the value.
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

{decision_fields}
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

Variables come from the process or global `.env`, never a project `.env`. Without a key, local servers receive none. `TYPESAFE_BASE_URL` and `OPENAI_BASE_URL` require explicit references such as `base_url = "{{env:TYPESAFE_BASE_URL}}"`.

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

{decision_prices}
### Image endpoints

The agent calls `image_generate` as [`image.generate()` in `code`](/docs/code/#image-generation) with one image model at a time.

Image models have separate IDs from chat models and jobs, such as `bfl/flux-2-pro`. These backends need no configuration:

{image_backends}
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
api_key = "{{env:TOGETHER_API_KEY}}"
models = ["black-forest-labs/FLUX.1-schnell"]

[images.local]
wire = "openai"
base_url = "http://127.0.0.1:8080/v1"
models = ["sd-turbo"]
```

{image_fields}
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

{image_prices}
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

{embedding_fields}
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

{plans_body}"#
    )
}

fn dynamic_providers_section() -> String {
    let valid_values: Vec<String> = ProviderKind::iter().map(|k| format!("`{k}`")).collect();
    let efforts: Vec<String> = EFFORT_LEVELS.iter().map(|e| format!("`{e}`")).collect();

    format!(
        r#"## Dynamic Providers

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

`base` selects a built-in model catalog: {}.

For additional models, implement `models` with this response:

```json
[{{"id": "my-model-v2", "context_window": 200000, "max_output_tokens": 16384}}]
```

Only `id` is required. Without `models`, Caudra uses the base catalog.

| Optional field | Default or format |
| --- | --- |
| `context_window` | 128K |
| `max_output_tokens` | 16K |
| `pricing` | `{{input, output, cache_write, cache_read}}` per 1M tokens |
| `supports_tool_examples`, `supports_thinking` | Inherit from the base provider |
| `requires_thinking` | `false`. Enabling it implies `supports_thinking` and sets at least minimal effort for APIs that reject `off`. |
| `supports_vision` | Inherits from the base provider. `false` disables image input and `view_image`. |

For `llama-cpp`, `thinking_fields` can replace token budgets with native JSON request fields for each mode:

```json
[{{
  "id": "reasoning-model",
  "supports_thinking": true,
  "thinking_fields": {{
    "off": {{"reasoning_effort": "none"}},
    "adaptive": {{"reasoning_effort": "medium"}},
    "low": {{"reasoning_effort": "low"}},
    "medium": {{"reasoning_effort": "medium"}},
    "xhigh": {{"reasoning_effort": "xhigh"}}
  }}
}}]
```

All modes are optional. `off` disables thinking and `adaptive` enables it without a selected level. Other keys name effort levels: {}. Caudra chooses among declared levels, trying lower ones first.

Fragments can also set nested fields such as template switches:

```json
"thinking_fields": {{
  "off": {{"chat_template_kwargs": {{"enable_thinking": false}}}},
  "adaptive": {{"chat_template_kwargs": {{"enable_thinking": true}}}}
}}
```

- Named modes send only the configured fields. Undeclared modes use `thinking_budget_tokens`.
- `/thinking <budget>` selects a declared level. Without levels, Caudra sends `adaptive` plus `thinking_budget_tokens`.
- Omitting `thinking_fields` retains standard llama.cpp behavior.

Dynamic model IDs use `{{slug}}/{{model_id}}`, for example `myproxy/claude-sonnet-4-6`.

### Script Name Rules

A dynamic provider needs an executable script with a unique name.

- Start with a letter or digit.
- Use only letters, digits, underscores, and hyphens after that.
- Avoid built-in provider slugs."#,
        valid_values.join(", "),
        efforts.join(", "),
    )
}

fn decision_prices_table() -> String {
    let mut out = String::from(
        "| Protocol | Models | Input | Cache read | Cache write | Output | Prompts past a threshold |\n\
         |----------|--------|-------|------------|-------------|--------|--------------------------|\n",
    );
    for entry in decision_pricing::entries() {
        out.push_str(&decision_price_row(entry));
    }
    out
}

/// A rate a price period changes reads both rates in date order.
fn decision_price_row(entry: &DecisionModelEntry) -> String {
    let pricing = &entry.pricing;
    let period = entry.price_periods.first();
    let rate = |of: fn(&ModelPricing) -> f64| {
        let table = format_rate(of(pricing));
        match period {
            Some(period) if of(&period.pricing) != of(pricing) => scheduled(
                table,
                format_rate(of(&period.pricing)),
                period.during.from,
                period.during.until,
            ),
            _ => table,
        }
    };
    let models = entry
        .prefixes
        .iter()
        .map(|prefix| format!("`{prefix}`"))
        .collect::<Vec<_>>()
        .join(", ");
    let tiers = match period {
        Some(period) if period.pricing.tiers != pricing.tiers => scheduled(
            decision_tiers(pricing),
            decision_tiers(&period.pricing),
            period.during.from,
            period.during.until,
        ),
        _ => decision_tiers(pricing),
    };
    format!(
        "| `{}` | {models} | {} | {} | {} | {} | {tiers} |\n",
        entry.protocol.as_str(),
        rate(|pricing| pricing.input),
        rate(|pricing| pricing.cache_read),
        rate(|pricing| pricing.cache_write),
        rate(|pricing| pricing.output),
    )
}

fn decision_tiers(pricing: &ModelPricing) -> String {
    if pricing.tiers.is_empty() {
        return "same rates".into();
    }
    pricing
        .tiers
        .iter()
        .map(|tier| {
            format!(
                "past {}K tokens: {} input, {} cache read, {} cache write",
                tier.above / 1_000,
                format_rate(tier.input),
                format_rate(tier.cache_read),
                format_rate(tier.cache_write)
            )
        })
        .collect::<Vec<_>>()
        .join(", and ")
}

fn image_backends_table() -> String {
    let mut out = String::from(
        "| Backend | Service | Signs in with |\n|---------|---------|---------------|\n",
    );
    for preset in &IMAGE_BACKENDS {
        let credential = match preset.credential {
            ImageCredential::Subscription { provider } => {
                format!("the `{provider}` subscription login")
            }
            ImageCredential::ProviderKey { provider } => {
                format!("an API key of the `{provider}` provider")
            }
            ImageCredential::OwnKey { env } => {
                format!("`caudra auth login --image {}`, or `{env}`", preset.name)
            }
        };
        let _ = writeln!(
            out,
            "| `{}` | {} | {credential} |",
            preset.name, preset.display_name
        );
    }
    out
}

fn image_prices_table() -> String {
    let mut out = String::from("| Model | Price | Notes |\n|-------|-------|-------|\n");
    for entry in &model_data::current().image_models {
        let table = image_price(&entry.pricing);
        let price = match entry.price_periods.first() {
            Some(period) => scheduled(
                table,
                image_price(&period.pricing),
                period.during.from,
                period.during.until,
            ),
            None => table,
        };
        let _ = writeln!(
            out,
            "| `{}/{}` | {price} | {} |",
            entry.backend,
            entry.id,
            entry.note.as_deref().unwrap_or_default()
        );
    }
    out
}

/// Every rate of an image price, unlike the picker's one-line summary.
fn image_price(pricing: &ImagePricing) -> String {
    match pricing {
        ImagePricing::PerImage {
            image,
            by_quality,
            input_image,
        } => {
            let mut parts = vec![format!("{} per image", format_usd(*image))];
            parts.extend(
                by_quality
                    .iter()
                    .map(|(quality, usd)| format!("{} at `{quality}`", format_usd(*usd))),
            );
            if *input_image > 0.0 {
                parts.push(format!("{} per reference image", format_usd(*input_image)));
            }
            parts.join(", ")
        }
        ImagePricing::PerMegapixel {
            first,
            extra,
            input,
        } => {
            let mut parts = vec![
                format!("{} for the first megapixel", format_usd(*first)),
                format!("{} for each further one", format_usd(*extra)),
            ];
            if *input > 0.0 {
                parts.push(format!("{} per reference megapixel", format_usd(*input)));
            }
            parts.join(", ")
        }
        ImagePricing::Tokens {
            text_input,
            image_input,
            image_output,
        } => format!(
            "per 1M tokens: {} text input, {} image input, {} image output",
            format_usd(*text_input),
            format_usd(*image_input),
            format_usd(*image_output)
        ),
        ImagePricing::Subscription => "the subscription plan".into(),
        ImagePricing::Unknown => "unpriced".into(),
    }
}

fn format_usd(usd: f64) -> String {
    let rounded = format!("{usd:.3}");
    let trimmed = rounded.trim_end_matches('0').trim_end_matches('.');
    format!("${trimmed}")
}

/// A per-million rate with two decimals, or three when the third is not zero.
fn format_rate(rate: f64) -> String {
    if rate == 0.0 {
        return "free".into();
    }
    let precise = format!("{rate:.3}");
    let trimmed = precise.strip_suffix('0').unwrap_or(&precise);
    format!("${trimmed}")
}

/// The table's rates with any price period around them, in date order. Reads
/// no clock, so the page renders the same whenever it is generated.
fn format_pricing(entry: &ModelEntry, manifest: &ProviderManifest) -> String {
    let rates = |pricing: &ModelPricing| format!("${:.2} / ${:.2}", pricing.input, pricing.output);
    let table = rates(&entry.pricing);
    let Some(period) = manifest.price_period(entry) else {
        return table;
    };
    scheduled(
        table,
        rates(&period.pricing),
        period.during.from,
        period.during.until,
    )
}

/// An entry's own price and the one a period sets, in date order.
fn scheduled(table: String, dated: String, from: Option<Date>, until: Option<Date>) -> String {
    match (from, until) {
        (Some(from), None) => format!("{table}, then {dated} from {from}"),
        (None, Some(until)) => format!("{dated} until {until}, then {table}"),
        (Some(from), Some(until)) => {
            format!("{table}, then {dated} from {from} until {until}, then {table}")
        }
        (None, None) => dated,
    }
}

/// When a dated entry is offered, such as `retires 2026-11-16`.
fn format_availability(entry: &ModelEntry, manifest: &ProviderManifest) -> Option<String> {
    let during = manifest.availability(entry)?.during;
    let dates: Vec<String> = [
        during.from.map(|from| format!("available from {from}")),
        during.until.map(|until| format!("retires {until}")),
    ]
    .into_iter()
    .flatten()
    .collect();
    (!dates.is_empty()).then(|| dates.join(", "))
}

fn format_context(entry: &ModelEntry) -> String {
    let ctx_k = entry.context_window / 1_000;
    match entry.max_output_tokens {
        Some(out) => format!("{ctx_k}K ctx / {}K out", out / 1_000),
        None => format!("{ctx_k}K ctx"),
    }
}

struct ProviderSection {
    kind: ProviderKind,
    name: &'static str,
    auth_line: String,
    urls: Vec<&'static str>,
    features: Option<&'static str>,
    manifest: &'static ProviderManifest,
}

fn format_auth(kind: ProviderKind) -> String {
    let env = kind.api_key_env();
    if kind == ProviderKind::Ollama {
        format!("`OLLAMA_HOST` for local/remote (e.g. `http://localhost:11434`), `{env}` for auth")
    } else if kind == ProviderKind::Aperture {
        "`APERTURE_HOST` (e.g. `https://your-host.tailnet.ts.net`)".into()
    } else {
        format!("`{env}`")
    }
}

fn build_sections() -> Vec<ProviderSection> {
    let mut sections = Vec::new();

    for kind in ProviderKind::iter() {
        match kind {
            ProviderKind::Zai => {
                sections.push(ProviderSection {
                    kind: ProviderKind::Zai,
                    name: "Z.AI",
                    auth_line: format!(
                        "{} (shared across both endpoints)",
                        format_auth(ProviderKind::Zai)
                    ),
                    urls: vec![
                        ProviderKind::Zai.base_url(),
                        "https://api.z.ai/api/coding/paas/v4",
                    ],
                    features: ProviderKind::Zai.features(),
                    manifest: ManifestRegistry::get("zai").unwrap(),
                });
            }
            ProviderKind::OpenAi => {
                sections.push(ProviderSection {
                    kind,
                    name: kind.display_name(),
                    auth_line: format!("{} (also supports OAuth device flow)", format_auth(kind)),
                    urls: vec![kind.base_url()],
                    features: kind.features(),
                    manifest: ManifestRegistry::get(&kind.to_string()).unwrap(),
                });
            }
            ProviderKind::Anthropic => {
                sections.push(ProviderSection {
                    kind,
                    name: kind.display_name(),
                    auth_line: format!(
                        "{} (also supports subscription OAuth via `caudra auth login anthropic`)",
                        format_auth(kind)
                    ),
                    urls: vec![kind.base_url()],
                    features: kind.features(),
                    manifest: ManifestRegistry::get(&kind.to_string()).unwrap(),
                });
            }
            ProviderKind::Xai => {
                sections.push(ProviderSection {
                    kind,
                    name: kind.display_name(),
                    auth_line: format!(
                        "{} (also supports OAuth via `caudra auth login xai`)",
                        format_auth(kind)
                    ),
                    urls: vec![kind.base_url(), "https://cli-chat-proxy.grok.com/v1"],
                    features: kind.features(),
                    manifest: ManifestRegistry::get(&kind.to_string()).unwrap(),
                });
            }
            ProviderKind::Copilot => {
                sections.push(ProviderSection {
                    kind,
                    name: kind.display_name(),
                    auth_line: format!(
                        "{} or `COPILOT_GITHUB_TOKEN` (or run `caudra auth login copilot` to sign in with GitHub)",
                        format_auth(kind)
                    ),
                    urls: vec![kind.base_url()],
                    features: kind.features(),
                    manifest: ManifestRegistry::get(&kind.to_string()).unwrap(),
                });
            }
            ProviderKind::CopilotEnterprise => {
                sections.push(ProviderSection {
                    kind,
                    name: kind.display_name(),
                    auth_line: format!(
                        "{} with `{ENTERPRISE_HOST_ENV}` (or run `caudra auth login copilot-enterprise` to sign in with GitHub)",
                        format_auth(kind)
                    ),
                    urls: vec![kind.base_url()],
                    features: kind.features(),
                    manifest: ManifestRegistry::get(&kind.to_string()).unwrap(),
                });
            }
            _ => {
                sections.push(ProviderSection {
                    kind,
                    name: kind.display_name(),
                    auth_line: format_auth(kind),
                    urls: vec![kind.base_url()],
                    features: kind.features(),
                    manifest: ManifestRegistry::get(&kind.to_string()).unwrap(),
                });
            }
        }
    }

    sections
}

fn write_model_table(out: &mut String, manifest: &ProviderManifest) {
    let entries = manifest.models;
    let line_of = |entry: &ModelEntry| {
        manifest
            .generations
            .iter()
            .find(|line| line.contains(entry))
            .map(|line| line.label)
    };
    let by_lane = || {
        [true, false]
            .into_iter()
            .flat_map(move |small| entries.iter().filter(move |entry| entry.small == small))
    };
    let label = |entry: &ModelEntry| {
        let prefix = entry.prefixes.first()?;
        let marker = entry.facts().marker()?;
        Some(format!("{prefix} ({})", marker.label()))
    };

    let _ = writeln!(
        out,
        "| Marker | Models | Pricing (in/out per 1M tokens) | Context |"
    );
    let _ = writeln!(
        out,
        "|---------|--------|-------------------------------|---------|"
    );

    for entry in by_lane() {
        let names = entry.prefixes.join(", ");
        let tags: Vec<String> = [
            match (entry.default, line_of(entry)) {
                (false, _) => None,
                (true, None) => Some("default".to_owned()),
                (true, Some(line)) => Some(format!("{line} default")),
            },
            format_availability(entry, manifest),
        ]
        .into_iter()
        .flatten()
        .collect();
        let names = if entry.default {
            format!("**{names}**")
        } else {
            names
        };
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} |",
            entry
                .facts()
                .marker()
                .map(ModelMarker::label)
                .unwrap_or_default(),
            if tags.is_empty() {
                names
            } else {
                format!("{names} ({})", tags.join(", "))
            },
            format_pricing(entry, manifest),
            format_context(entry),
        );
    }

    // The first default per lane in table order, which is the answer
    // `find_default_for_purpose` gives a session with no model to read a line
    // from. Tables are ordered newest line first, so that is the newest line.
    // A default that retires hands the lane to the next one on its day.
    let wide: Vec<String> = [true, false]
        .into_iter()
        .filter_map(|small| {
            let mut defaults = entries
                .iter()
                .filter(move |entry| entry.small == small && entry.default);
            let mut current = defaults.next()?;
            let mut answer = label(current)?;
            while let Some(until) = manifest
                .availability(current)
                .and_then(|row| row.during.until)
                && let Some(next) = defaults.next()
            {
                let _ = write!(answer, " until {until}, then {}", label(next)?);
                current = next;
            }
            Some(answer)
        })
        .collect();

    if !wide.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "Routing defaults: {}", wide.join(", "));
    }

    let lines: Vec<String> = manifest
        .generations
        .iter()
        .filter_map(|line| {
            let within: Vec<String> = by_lane()
                .filter(|entry| entry.default && line_of(entry) == Some(line.label))
                .filter_map(label)
                .collect();
            (!within.is_empty()).then(|| format!("On {} that is {}", line.label, join_and(&within)))
        })
        .collect();

    if !lines.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "`Fast` and `Best` stay within the release line you are on. {}.",
            lines.join(". ")
        );
    }
}

/// Oxford-free list for prose, where a trailing comma before "and" would read
/// as another item.
pub fn join_and(items: &[String]) -> String {
    match items.split_last() {
        None => String::new(),
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
    }
}

fn no_catalog_note(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::Ollama => {
            "`OLLAMA_HOST` accepts any OpenAI-compatible `/v1` server, including LocalAI and llama.cpp. \
             For example, use `http://localhost:8080` for llama.cpp."
        }
        ProviderKind::LlamaCpp => {
            "`LLAMA_CPP_HOST` accepts any OpenAI-compatible `/v1` server. \
             `caudra auth login llama-cpp` suggests `http://localhost:8080` and saves your choice in `providers.toml`. \
             Without either setting, Caudra reports a missing `LLAMA_CPP_HOST`."
        }
        ProviderKind::Aperture => {
            "`APERTURE_HOST` sets the Tailscale Aperture gateway for model discovery, such as \
             `https://your-host.tailnet.ts.net`. Tailscale handles sign-in without an API key."
        }
        ProviderKind::OpenRouter => {
            "One OpenRouter key covers [models from multiple providers](https://openrouter.ai/models). \
             Use the full ID, such as `openrouter/anthropic/claude-sonnet-4`."
        }
        _ => "Caudra accepts any model ID this provider supports.",
    }
}

fn write_section(out: &mut String, section: &ProviderSection) {
    let _ = writeln!(out, "### {}\n", section.name);
    let _ = writeln!(out, "- **Env var**: {}", section.auth_line);

    if section.urls.len() == 1 {
        let _ = writeln!(out, "- **API**: `{}`", section.urls[0]);
    } else {
        let _ = writeln!(out, "- **API endpoints**:");
        for url in &section.urls {
            let _ = writeln!(out, "  - `{url}`");
        }
    }

    if let Some(features) = section.features {
        let _ = writeln!(out, "- **Features**: {features}");
    }

    // Rendered from the schedule, so the docs cannot drift from what we bill.
    if let Some(schedule) = ManifestRegistry::get(&section.kind.to_string())
        .and_then(|manifest| manifest.pricing_schedule)
    {
        let _ = writeln!(
            out,
            "- Prices below are off-peak. Each turn uses the rate in effect at the time: {schedule}"
        );
    }

    let _ = writeln!(out);

    if section.kind == ProviderKind::CopilotEnterprise {
        let _ = writeln!(out, "{COPILOT_ENTERPRISE_NOTE}");
        return;
    }

    if section.manifest.models.is_empty() {
        let _ = writeln!(out, "{}", no_catalog_note(section.kind));
    } else {
        write_model_table(out, section.manifest);
    }

    if section.kind == ProviderKind::Copilot {
        let _ = writeln!(out, "\n{COPILOT_OAUTH_NOTE}");
    }

    if section.kind == ProviderKind::Google {
        let _ = writeln!(out, "\n{GOOGLE_NOTE}");
    }

    if section.name == "Anthropic" {
        let _ = writeln!(out, "\n{ANTHROPIC_OAUTH_NOTE}");
        let _ = writeln!(out, "\n{LONG_CONTEXT_NOTE}");
        let _ = writeln!(out, "\n{BEDROCK_NOTE}");
    }

    if section.kind == ProviderKind::Opencode {
        let _ = writeln!(out, "\n{OPENCODE_FREE_MODELS_NOTE}");
    }

    if section.kind == ProviderKind::Xai {
        let _ = writeln!(out, "\n{XAI_OAUTH_NOTE}");
    }
}

pub fn generate() -> String {
    let mut out = page_header(
        "Providers",
        "Model catalogs, env vars, providers.toml, model jobs.",
    );
    let _ = writeln!(
        out,
        "Caudra uses providers' HTTP APIs to run each job on a configured or discovered model.\n"
    );
    let _ = writeln!(out, "{MODEL_JOBS_NOTE}\n");
    let _ = writeln!(out, "{MODEL_LIST}\n");
    let _ = writeln!(out, "{AUTH_RELOADING}\n");
    let _ = writeln!(out, "{BASE_URL_OVERRIDES}\n");
    let _ = writeln!(
        out,
        "## Built-in Providers\n\nBuilt-in providers work without a custom `providers.toml` entry.\n"
    );

    for section in &build_sections() {
        write_section(&mut out, section);
        let _ = writeln!(out);
    }

    // Opencode Go is catalog-backed (no ProviderKind), so it gets a static
    // section right after Opencode Zen, which is the last built-in section.
    let _ = writeln!(out, "{OPENCODE_GO_SECTION}\n");

    let _ = writeln!(out, "{MODEL_IDENTIFIERS}\n");
    let _ = writeln!(out, "{}\n", providers_toml_section());
    let _ = writeln!(out, "{}", dynamic_providers_section());

    out
}

#[cfg(test)]
mod tests {
    use caudra_config::files;
    use caudra_config::interpolation::{self, Lookup};
    use caudra_config::migration;
    use caudra_config::providers::{PROVIDERS_FORMAT, ProvidersConfig};
    use caudra_providers::manifest::{Availability, ProviderManifest};
    use caudra_providers::model::{ModelEntry, ModelFamily, ModelPricing, PricingTier};
    use caudra_providers::pricing::{Period, PricePeriod};
    use jiff::civil::{Date, date};
    use test_case::test_case;

    use caudra_config::decisions::DecisionProtocol;
    use caudra_providers::decision_pricing::{DecisionModelEntry, EntryPricePeriod};

    use super::{
        decision_price_row, format_availability, format_pricing, providers_toml_section,
        write_model_table,
    };
    use crate::gen_regions::reference;

    const TOML_FENCE: &str = "```toml\n";
    const FENCE_END: &str = "```";
    const DECISION_HEADER: &str = "[decisions.";
    const HANDOVER: &str = "retiring (Best) until 2026-12-01, then successor (Best)";
    const RETIRING: &str = "retiring";
    const SUCCESSOR: &str = "successor";
    const PERIOD_RATES: ModelPricing = ModelPricing {
        input: 4.00,
        output: 20.00,
        ..ModelPricing::ZERO
    };
    const DECEMBER: Date = date(2026, 12, 1);
    const JANUARY: Date = date(2027, 1, 1);
    const ENTRY: ModelEntry = ModelEntry {
        prefixes: &[RETIRING],
        small: false,
        default: true,
        vision: false,
        family: ModelFamily::Generic,
        pricing: ModelPricing {
            input: 0.30,
            output: 2.50,
            ..ModelPricing::ZERO
        },
        max_output_tokens: Some(8_000),
        context_window: 32_000,
        window_excludes_output: false,
        unsupported: None,
        reasoning_options: None,
        api: None,
        plan_context_window: None,
        supports_thinking: None,
    };
    const MANIFEST: ProviderManifest = ProviderManifest {
        slug: "test",
        display_name: "Test",
        family: ModelFamily::Generic,
        supports_thinking: false,
        accepts_arbitrary_models: false,
        fallback_max_output: ENTRY.max_output_tokens,
        fallback_context_window: ENTRY.context_window,
        models: &[],
        generations: &[],
        serves_fast_mode: false,
        pricing_schedule: None,
        price_periods: &[],
        availability: &[],
        catalog_slug: None,
    };

    #[test]
    fn a_steady_price_stands_alone() {
        const EXPECTED: &str = "$0.30 / $2.50";
        assert_eq!(format_pricing(&ENTRY, &MANIFEST), EXPECTED);
    }

    #[test_case(Period::from(DECEMBER), "$0.30 / $2.50, then $4.00 / $20.00 from 2026-12-01" ; "from_follows_the_table")]
    #[test_case(Period::until(DECEMBER), "$4.00 / $20.00 until 2026-12-01, then $0.30 / $2.50" ; "until_leads_the_table")]
    #[test_case(Period::between(DECEMBER, JANUARY), "$0.30 / $2.50, then $4.00 / $20.00 from 2026-12-01 until 2027-01-01, then $0.30 / $2.50" ; "between_returns_to_the_table")]
    fn pricing_reads_a_period_in_date_order(during: Period, expected: &str) {
        let periods: &'static [PricePeriod] = Box::leak(Box::new([PricePeriod {
            prefix: RETIRING,
            during,
            pricing: PERIOD_RATES,
        }]));
        let manifest = ProviderManifest {
            price_periods: periods,
            ..MANIFEST
        };
        assert_eq!(format_pricing(&ENTRY, &manifest), expected);
    }

    #[test]
    fn a_decision_price_period_reads_in_date_order() {
        const JEV_ROW: &str = "| `typesafe` | `jev-1.16` | $0.021 until 2027-01-01, then $0.042 | free | free | free | same rates |\n";
        let periods = Box::leak(Box::new([EntryPricePeriod {
            during: Period::until(JANUARY).into(),
            pricing: ModelPricing {
                input: 0.021,
                ..ModelPricing::ZERO
            },
            note: None,
            source: None,
        }]));
        let entry = DecisionModelEntry {
            protocol: DecisionProtocol::TypeSafe,
            prefixes: &["jev-1.16"],
            pricing: ModelPricing {
                input: 0.042,
                ..ModelPricing::ZERO
            },
            price_periods: periods,
            source: "fixture",
        };
        assert_eq!(decision_price_row(&entry), JEV_ROW);
    }

    #[test_case(Some(0.06), "past 200K tokens: $0.084 input, free cache read, free cache write, then past 200K tokens: $0.06 input, free cache read, free cache write from 2027-01-01 |\n" ; "a_changed_long_context_rate")]
    #[test_case(None, "past 200K tokens: $0.084 input, free cache read, free cache write, then same rates from 2027-01-01 |\n" ; "tiers_removed")]
    fn a_decision_period_that_changes_only_tiers_shows_them_dated(
        scheduled_tier: Option<f64>,
        tiers: &str,
    ) {
        let tier = |input: f64| PricingTier {
            above: 200_000,
            input,
            output: 0.0,
            cache_write: 0.0,
            cache_read: 0.0,
            fast: None,
        };
        let base = ModelPricing {
            input: 0.042,
            tiers: vec![tier(0.084)].into(),
            ..ModelPricing::ZERO
        };
        let periods = Box::leak(Box::new([EntryPricePeriod {
            during: Period::from(JANUARY).into(),
            pricing: ModelPricing {
                tiers: scheduled_tier.map(tier).into_iter().collect(),
                ..base.clone()
            },
            note: None,
            source: None,
        }]));
        let entry = DecisionModelEntry {
            protocol: DecisionProtocol::TypeSafe,
            prefixes: &["jev-1.16"],
            pricing: base,
            price_periods: periods,
            source: "fixture",
        };
        let row = decision_price_row(&entry);
        assert!(row.contains("| $0.042 | free | free | free | "), "{row}");
        assert!(row.ends_with(tiers), "{row}");
    }

    #[test_case(Period::until(DECEMBER), Some("retires 2026-12-01")                                   ; "a_shutdown")]
    #[test_case(Period::from(DECEMBER), Some("available from 2026-12-01")                             ; "an_opening")]
    #[test_case(Period::between(DECEMBER, JANUARY), Some("available from 2026-12-01, retires 2027-01-01") ; "both")]
    fn availability_reads_its_dates(during: Period, expected: Option<&str>) {
        let rows: &'static [Availability] = Box::leak(Box::new([Availability {
            prefix: RETIRING,
            during,
        }]));
        let manifest = ProviderManifest {
            availability: rows,
            ..MANIFEST
        };
        assert_eq!(format_availability(&ENTRY, &manifest).as_deref(), expected);
    }

    #[test]
    fn a_retiring_default_hands_its_lane_over_in_the_routing_line() {
        let models = Box::leak(Box::new([
            ENTRY,
            ModelEntry {
                prefixes: &[SUCCESSOR],
                ..ENTRY
            },
        ]));
        let availability = Box::leak(Box::new([Availability {
            prefix: RETIRING,
            during: Period::until(DECEMBER),
        }]));
        let manifest = ProviderManifest {
            models,
            availability,
            ..MANIFEST
        };
        let mut out = String::new();
        write_model_table(&mut out, &manifest);
        assert!(out.contains(HANDOVER), "{HANDOVER} missing from:\n{out}");
    }

    #[test]
    fn the_providers_section_lists_every_key_of_the_reference() {
        let section = providers_toml_section();
        for table in reference(&files::PROVIDERS).tables {
            for entry in table.entries {
                let row = format!("| `{}` |", entry.name);
                assert!(section.contains(&row), "{row}");
            }
        }
    }

    #[test]
    fn every_decision_endpoint_example_resolves() {
        let section = providers_toml_section();
        let examples: Vec<ProvidersConfig> = section
            .split(TOML_FENCE)
            .skip(1)
            .filter_map(|rest| rest.split_once(FENCE_END).map(|(body, _)| body))
            .filter(|body| body.contains(DECISION_HEADER))
            .map(|body| {
                let loaded = migration::upgrade_text(body.to_owned(), &PROVIDERS_FORMAT).unwrap();
                interpolation::from_str(&loaded.text, Lookup::Refused).unwrap()
            })
            .collect();
        assert!(!examples.is_empty());
        for (name, def) in examples.iter().flat_map(|config| &config.decisions) {
            def.resolve(name).unwrap();
        }
    }
}
