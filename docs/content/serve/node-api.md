---
title: "Node and hub API"
description: "The HTTP routes that manage a node's configuration and the resources a hub lends."
---

These routes manage nodes and the resources a hub lends them. Use [Caudra Serve API](/docs/serve/api/) authentication. Replace `<node>` with a node ID or `self` for the server's own machine.

## Node management

The [node management](/docs/serve/nodes/#manage-a-node) routes under `/api/n/<node>/manage/` read and change a node's configuration, usage, and memory.

### Revisions and `If-Match`

For conditional writes, copy the `revision` from the read response's `ETag` into `If-Match`, including the quotes.

| Request | Answer |
|---|---|
| Current strong `ETag` | The revision matches |
| No `If-Match` | `428 Precondition Required` with `kind: "revision_required"` |
| A stale, weak, or unquoted `If-Match` | `412 Precondition Failed` with `kind: "stale_revision"` |

### Management capabilities

`GET /api/n/<node>/manage/capabilities` lists supported operations as `{"version": 1, "operations": ["provider_accounts.read", "provider_accounts.refresh", "provider_accounts.write", "logins.choices", "logins.begin", "logins.read", "logins.finish", "logins.cancel", "settings.read", "settings.write", "limits.read", "limits.write", "models.read", "models.write", "models.test", "models.available", "image_models.read", "image_models.write", "mcp.read", "mcp.write", "mcp.auth", "usage.read", "usage.write", "speed.read", "speed.reset", "efficiency.read", "env.read", "env.write", "env.reveal", "library.read", "library.write", "memory.read", "memory.write", "providers.read", "providers.write"]}`.

- New operations do not change `version`. Only a change in meaning does.
- Nodes too old for management cannot link. `GET /api/nodes` marks them `incompatible`.

### Link limits of a node

These routes read and replace a node's [link limits](/docs/serve/nodes/#link-limits).

| Route | What it does |
|---|---|
| `GET /api/n/<node>/manage/limits` | Both sets of limits, the active set, and the revision in `ETag` |
| `PATCH /api/n/<node>/manage/limits` | Replaces your set with `If-Match` and `{"limits": {...}}`. An unreadable `link-limits.json` returns `409` with `kind: "unreadable"` |

### Provider accounts of a node

`GET /api/n/<node>/manage/provider-accounts` returns the accounts, quotas, and `Auto` settings shown in `/providers`: `{"revision": "…", "providers": [{"provider": "anthropic", "name": "Anthropic", "auto": true, "selection": "auto", "effective_selection": "auto", "overridden": false, "locked_by": null, "strategy": "drain", "switch_below": 5, "prefer_below": 20, "windows": null, "next": {"provider_account": "work", "exhausted": false}, "accounts": [{"name": "work", "kind": "subscription", "state": "healthy", "pinned": false, "pin": "work", "pinnable": true, "orderable": true, "fallback": false, "takes_fallback": false, "plan": "max", "left_percent": 70, "windows": [{"label": "5h", "used_percent": 30.0, "resets_at": "…"}], "observed_at": "…", "reading_age_secs": 90, "rate_limited_until": null}]}], "across": [], "refreshing": false}`. No key, token, or email address is listed.

| Field | Value |
|---|---|
| `auto` | `false` when the process uses the `pinned` account |
| `selection` | Saved choice: `auto` or an account's `pin` |
| `effective_selection` | Current choice. Only `--account` or `CAUDRA_ACCOUNT` can override `selection` |
| `locked_by` | Override (`PROVIDER:NAME` or `PROVIDER:auto`), otherwise `null` |
| `next` | What `Auto` picks for a new session on any model, or `null` if none qualifies. With `exhausted: true`, the session waits for quota to reset |
| `kind` | `subscription`, `api_key`, `keyless`, or `signed_out` |
| `state` | `healthy`, `low`, `spent`, or `signed_out`, as [How Auto switches](/docs/accounts/#how-auto-switches) describes |
| `pin` | Account name or `hub:<hub>/<name>`, stable even if the pool displays another name |
| `pinnable` | `false` for signed-out accounts and accounts the hub no longer lends |
| `orderable` | `false` for hub accounts and keys absent from `providers.toml`. These come last |
| `takes_fallback` | `true` for a saved key |
| `windows` | Quota windows. Reset windows count as unused |
| `observed_at`, `reading_age_secs` | `null` for an account without a [quota reading](/docs/accounts/#quota-readings) |
| `across` | Providers `Auto` can switch between |
| `refreshing` | `true` during refresh. Older nodes omit it |

Unreadable saved selections return `500` with `kind: "selections_unreadable"`.

`POST /api/n/<node>/manage/provider-accounts/refresh` refreshes subscription windows last read at least a minute ago, like opening `/providers`. It returns `202 Accepted` immediately.

- Rate limits since the last reading do not count as readings.
- Each hub receives the latest windows for every subscription it lends, regardless of age.
- Concurrent requests share one refresh.

### Change how `Auto` chooses

`PATCH /api/n/<node>/manage/provider-accounts/<provider>` updates any subset of these `Auto` settings together: `{"selection": "auto", "strategy": "ordered", "switch_below": 5, "prefer_below": 20, "windows": ["5h"], "order": ["work", "home"], "fallback": {"api": true}}`. It answers `{"revision": "…", "applies": "now"}`, and takes [`If-Match`](#revisions-and-if-match).

- `selection` takes `auto` or an account's `pin`.
- `order` lists all `orderable` accounts in priority order.
- `fallback` takes saved keys only.
- Both thresholds take 0 to 100. `switch_below` must be lower than `prefer_below`.
- `applies` is `restart` if `--account` or `CAUDRA_ACCOUNT` overrides the selection.

| Status | `kind` | When |
|---|---|---|
| `422` | `hub_provider_account` | A hub's account in `order` |
| `422` | `signed_out` or `hub_unreachable` | Pinning an account with `pinnable: false` |
| `422` | `invalid` | Thresholds out of range |
| `500` | | Saving the selection failed. The node restores `providers.toml` |
| `503` | `provider_accounts_busy` | Another process is changing provider accounts |

### Rename a provider account

`POST /api/n/<node>/manage/provider-accounts/<provider>/<name>/rename` renames an account with `{"to": "team"}` and answers `{"revision": "…", "applies": "now"}`. It takes [`If-Match`](#revisions-and-if-match).

- Renaming preserves the key, pin, order, quota readings, usage, and switch history.
- The same nodes keep borrowing under the new name. Their pins, readings, usage, switch history, and live sessions follow it. Leases continue unless the key changed too.

| Status | `kind` | When |
|---|---|---|
| `404` | `unknown_provider_account` | An account the node does not own, including a hub account |
| `409` | `provider_account_exists` | Name already in use under this provider |
| `422` | `invalid` | Invalid account name |
| `500` | `lending_kept` | Only the hub assignments failed to update. Reassign the account to the affected nodes |
| `500` | `partly_renamed` | Incomplete rename. Repeat the request with any revision to finish. The node completes this rename before another |

### Providers `Auto` moves across

`PUT /api/n/<node>/manage/provider-accounts/switching` sets which providers `Auto` can switch between with `{"providers": ["anthropic", "openai"]}` and [`If-Match`](#revisions-and-if-match).

- Send two or more providers. An empty list disables switching. One provider returns `422` with `kind: "too_few_providers"`.
- `applies` is `new_session`. Running sessions keep their providers.

### Settings of a node

`GET /api/n/<node>/manage/settings/schema` lists editable [node settings](/docs/serve/node-settings/#node-settings) as `{"version": 1, "sections": [{"id": "web", "title": "Web", "tables": [{"path": ["web"], "docs": "configuration#web", "title": "Web access", "summary": "…", "fields": [{"key": "web.user_agent", "name": "user_agent", "label": "User agent", "kind": "text", "default": …, "default_text": …, "min": null, "max": null, "choices": [], "env": null, "env_overrides": true, "description": "…", "secret": false, "scope": "global", "applies": "now"}]}]}]}`.

| Field | Value |
|---|---|
| `kind` | `bool`, `integer`, `float`, `text`, `choice`, or `list` |
| `applies` | `now`, `new_session`, or `restart` |
| `default` | Absent for a secret |
| `env_overrides` | `false` if `env` applies only when the global key is unset, as in `[websearch]` |
| `version` | Rises when the shape changes meaning |

`GET /api/n/<node>/manage/settings` answers each key as `{"revision": "…", "project": null, "settings": {"web.user_agent": {"stored": …, "effective": …, "source": "global", "locked_by": null, "revision": "…", "applies": "now", "env_invalid": false}}}`, with the revision in `ETag` too.

| Field | Value |
|---|---|
| `stored` | Global file value |
| `effective` | Current value |
| `source` | `default`, `global`, `project`, `env`, or `cli` for this process |
| `env_invalid` | `true` if the process ignored an invalid environment value |

`stored` and `effective` leave references unexpanded:

| Form | Meaning |
|---|---|
| `null` | No value |
| `{"state": "value", "value": …}` | A value |
| `{"state": "reference", "reference": "{env:NAME}"}` | A secret's reference |
| `{"state": "raw", "toml": "…"}` | A table |
| `{"state": "hidden"}` | Other secrets and values of the wrong type |

For a listed project or checkout, `?project=<root>` includes `.caudra/caudra.toml` in `source` and `effective`. Each key adds `project` for that file's value.

| Status | `kind` | When |
|---|---|---|
| `403` | `outside_roots` | The project file resolves outside the link `roots`, including via symlinks |
| `404` | | An unlisted root |
| `409` | `project_unreadable` | Unreadable project file |

`PATCH /api/n/<node>/manage/settings` writes `{"edits": [{"op": "set", "key": "web.user_agent", "value": "…"}, {"op": "unset", "key": "ui.update_check"}]}`, all or none, to the global file. It answers `{"revision": "…", "changed": [{"key": "web.user_agent", "applies": "now"}]}`, and takes [`If-Match`](#revisions-and-if-match). No answer repeats a value you sent.

| Status | `kind` | When |
|---|---|---|
| `409` | `migration_pending` | The file needs `caudra config migrate` |
| `409` | `config_unparseable` | The file does not parse |
| `422` | `invalid` | Invalid edits. `errors` lists them as `[{"index": 0, "key": "…", "kind": "above_max", "message": "…"}]`. Nothing changes |
| `503` | `config_lock_unavailable` | Cannot lock the file's folder. Nothing changes. Retry |

### Models of a node

`GET /api/n/<node>/manage/models` lists the node's [models](/docs/serve/node-settings/#node-models) as `{"revision": "…", "decisions": {"active": "local", "applies": "now", "protocols": ["typesafe", "openai", "google"], "endpoints": [{"name": "local", "protocol": "openai", "base_url": "…", "model": "…", "dimensions": null, "key": "stored", "api_key_text": null, "allow_http": false, "preset": null, "source": "own", "problem": null, "usage_provider": null, "default_usage_provider": "ninfer", "lent_to": ["node_…"]}], "presets": [{"name": "openai", "label": "OpenAI Luna", "protocol": "openai", "base_url": "…", "model": "…", "key_url": "…", "keyless": false, "dimensions": false, "usage_provider": "openai"}]}, "embeddings": {…}, "usage_providers": [{"slug": "ninfer", "name": "Ninfer"}]}`, with the revision in `ETag`. Endpoints keep `providers.toml` order and unexpanded `{env:}` and `{file:}` references.

| Field | Value |
|---|---|
| `key` | `stored` for a saved key or `api_key` other than a single `{env:NAME}`, `env` for named or preset variables, `hub`, or `none`. Never the key itself |
| `api_key_text` | Literal `api_key` for a single `{env:}` or `{file:}` reference or `""`, otherwise `null` |
| `base_url` | `null` for invalid URLs or those with credentials, a query, or a fragment |
| `source` | `own` or `hub` |
| `lent_to` | IDs of nodes borrowing this hub endpoint. Absent if none |
| `active_source` | Whether `active` belongs to the node or hub |
| `lapsed` | `{"name", "reason"}` for an unused selection. `reason` is `missing`, `lease_ended`, or `name_taken` |
| `problem` | Why a table does not resolve |
| A preset's `dimensions` | Whether its server takes a vector width |
| `usage_provider` | Provider that records endpoint spend |
| `default_usage_provider` | Provider credited with spend if `usage_provider` is absent |
| `usage_providers` | Allowed providers |

`409` means `providers.toml` cannot load (`kind: "providers_unreadable"`) or needs migration (`kind: "migration_pending"`).

`<kind>` is `decisions` or `embeddings`. Changes require [`If-Match`](#revisions-and-if-match).

| Route | What it does |
|---|---|
| `PUT …/manage/models/<kind>/<name>` | [Add or replace an endpoint](#add-or-replace-a-model-endpoint) |
| `DELETE …/manage/models/<kind>/<name>` | Deletes the table and saved key. Returns `{"revision": "…", "deactivated": true, "applies": "now"}`. If previously active, `deactivated` is `true` and none remains active. Unknown names return `404` (`kind: "unknown_endpoint"`), borrowed endpoints `409` (`kind: "lent_endpoint"`) without changes |
| `POST …/manage/models/<kind>/<name>/rename` | [Rename a local endpoint](#rename-a-model-endpoint) |
| `PUT …/manage/models/<kind>` | Selects a local endpoint with `{"active": "local"}`, a borrowed one with `{"active": "judge", "source": "hub"}`, or none with `{"active": null}`. Returns `{"revision": "…", "active": "local", "active_source": "own", "applies": "new_session"}`. A local name conflict blocks hub selection with `409` (`kind: "name_taken"`) |
| `POST …/manage/models/<kind>/<name>/test` | [Test an endpoint](#test-a-model-endpoint) |
| `POST …/manage/models/<kind>/<name>/available` | [List the models of an endpoint's server](#list-endpoint-models) |

### Add or replace a model endpoint

`PUT /api/n/<node>/manage/models/<kind>/<name>` adds or replaces an endpoint from `{"protocol": "openai", "base_url": "…", "model": "…", "dimensions": 512, "allow_http": false, "api_key": "…", "keyless": false, "preset": "openai"}`. It answers `{"revision": "…", "added": true, "active": false, "applies": "now"}`, with `201` when it added one.

| Field | Rule |
|---|---|
| `protocol`, `base_url` | Required. All other fields are optional |
| `model` | Defaults to the protocol's model for decisions |
| `api_key` | Omit or leave blank to keep the key if `protocol` and `base_url` match. A `{env:}` or `{file:}` reference replaces the saved key with the reference in `api_key` |
| `keyless` | `true` deletes the saved key and writes `api_key = ""` |
| `preset` | Accepted for compatibility and ignored. Preset addresses use the preset variable without saving it |
| `usage_provider` | Attributes spend. Omit to keep the saved provider, send `null` or blank for automatic selection |

| Status | `kind` | When |
|---|---|---|
| `422` | `key_required` | A changed address without `api_key` or `keyless: true` |
| `422` | `plain_http` | Plain HTTP to a host other than numeric loopback without `allow_http` |
| `422` | `invalid` | Unknown `usage_provider` other than the saved one, or an unresolved table |

### Rename a model endpoint

`POST /api/n/<node>/manage/models/<kind>/<name>/rename` renames a local endpoint with `{"to": "laptop"}` and [`If-Match`](#revisions-and-if-match). The saved key and active selection follow the name. The response includes the `GET` fields, `applies`, `"active": true` if selected, and the revision in `ETag`.

Borrowing nodes also get the new name.

| Status | `kind` | When |
|---|---|---|
| `400` | `invalid_body` | A body without `to` |
| `404` | `unknown_endpoint` | An unknown name |
| `409` | `name_in_use` | The name already exists for this `<kind>` locally |
| `409` | `lent_endpoint` | A borrowed endpoint |
| `422` | `invalid` | Invalid name or one used by a borrowed endpoint |
| `500` | `partly_renamed` | Incomplete rename, including failed hub updates. The next model read, change, or identical rename finishes it regardless of revision |

### Test a model endpoint

`POST /api/n/<node>/manage/models/<kind>/<name>/test` tests the saved endpoint or an unsaved `PUT` body. Tests take up to 30 seconds without `If-Match`.

It answers `{"outcome": "passed", "latency_ms": 212, "model": "…", "width": 1536, "probability": null}` or `{"outcome": "failed", "reason": "…"}`:

| Field | Value |
|---|---|
| `model` | The configured model |
| `width` | Embedding vector width |
| `probability` | Decision endpoint confidence in a true sentence |

| Status | `kind` | When |
|---|---|---|
| `409` | `test_running` | Test already running for this endpoint |
| `422` | `key_required` | New address without a key or `keyless: true`. Saved keys never follow address changes |

### List endpoint models

`POST /api/n/<node>/manage/models/<kind>/<name>/available` asks the server of the saved endpoint, or of an unsaved `PUT` body, for the [models it lists](/docs/providers/#listed-endpoint-models) for `<kind>`. The body's `model` may be missing, and the request needs no `If-Match`.

It answers `{"outcome": "listed", "models": [{"id": "…", "suggested": true, "widths": [256, 1024]}]}` or `{"outcome": "failed", "reason": "…"}`:

| Field | Value |
|---|---|
| `suggested` | `true` if the server or the model's name says it fits `<kind>`, `false` if the server says nothing about it. Suggested models come first |
| `widths` | Vector widths an embedding model reports, or `[]` |

A new address without a key or `keyless: true` returns `422` (`kind: "key_required"`), as in a test.

### Image model of a node

These routes read and select the [image model](/docs/providers/#image-endpoints) for `image_generate`.

| Route | What it does |
|---|---|
| `GET /api/n/<node>/manage/image-models` | Returns `{"picked": "openai/…", "in_use": {"model": "openai/…", "source": "picked"}, "choices": [{"model": "openai/…", "label": "…", "backend": "OpenAI", "price": "…", "login_hint": null}]}` |
| `PUT /api/n/<node>/manage/image-models` | Selects a model with `{"model": "<backend>/<model>"}`, or the default with `{"model": null}`. Needs no `If-Match` and returns the `GET` body |
| `POST /api/n/<node>/manage/image-models/available` | Asks signed-in backends for [models not in `choices`](/docs/providers/#listed-image-models). Returns `{"choices": […], "failures": [{"backend": "OpenAI", "reason": "…"}]}` |

| Field | Value |
|---|---|
| `picked` | The selected model, or `null` for the default |
| `in_use` | The model the next image uses, or `null` if no backend is signed in or the chosen model's backend no longer exists. `source` is `picked`, `configured` for `[images] model`, or `automatic` |
| `login_hint` | How to sign in to a backend without a credential, otherwise `null` |

A model whose backend the node does not have returns `422` (`kind: "unknown_image_backend"`).

### Usage of a node

Usage routes report and reassign recorded spend.

| Route | What it does |
|---|---|
| `GET /api/n/<node>/manage/usage` | Billed and subscription-covered usage, breakdowns, time series, and cache warming. `X-Caudra-Usage-Version` selects the response format |
| `POST /api/n/<node>/manage/usage/merge` | [Merge usage](#merge-usage) between names |
| `GET /api/n/<node>/manage/usage/merge/targets?from=<name>` | Current targets for `from`, suggestions first: `{"version": 2, "from": "anthropic:default", "kind": "provider account", "targets": [{"name": "anthropic:work", "suggested": true}]}` |
| `GET /api/n/<node>/manage/usage/sessions` | Ranks sessions by recorded spend. The time range applies to their last update |
| `GET /api/n/<node>/manage/usage/sessions/<id>` | Shows one session's recorded usage by model and purpose, with its cache warming |

| `X-Caudra-Usage-Version` | Answer |
|---|---|
| Absent | `"version": 2`. Separate row per endpoint |
| `3` | `"version": 3`. Provider rows nest `endpoints` and include their spend. Provider and account filters include those endpoints |
| `4` | `"version": 4`. Extends version 3 with a provider account row for each provider's spend without a recorded account. Both row and series use the provider plus `/`, such as `anthropic/` |

Versions 2 and 3 omit unassigned spend from account rows and use `""` in the series. `stale` maps obsolete provider, account, and endpoint labels to `from` names for `manage/usage/merge`.

### Merge usage

`POST /api/n/<node>/manage/usage/merge` reassigns usage with `{"from": "anthropic:default", "into": "anthropic:work", "model": "claude-*", "before": "2026-06-01", "dry_run": true}`. Names are spelled as for [`caudra usage merge`](/docs/cli/subcommands/#caudra-usage).

- `model`, `before`, and `dry_run` are optional.
- `before` accepts `--before` times and excludes usage at or after that time.
- Merging a provider into its own account moves only unassigned usage.
- A dry run changes nothing.

It answers `{"version": 2, "dry_run": true, "from": "…", "into": "…", "model": "claude-*", "no_account": false, "before": "2026-06-01T00:00:00Z", "tables": [{"table": "usage_ledger", "rows": 12, "tokens": 48000, "cost": 0.42, "turns": 30}], "backup": null}`.

| Field | Value |
|---|---|
| `no_account` | `true` for unassigned usage |
| `before` | The time in RFC 3339, else `null` |
| `backup` | After merging, the backup filename for [`caudra usage undo`](/docs/cli/subcommands/#caudra-usage) on this node |

| Status | `kind` | When |
|---|---|---|
| `400` | `bad_usage_merge` | Duplicate names, incompatible kinds, accounts of different providers, a provider paired with another provider's account, or an invalid or future `before` |
| `404` | `no_usage_to_merge` | No usage under that name |

### Speed and efficiency of a node

These routes report endpoint speed and task efficiency.

| Route | What it does |
|---|---|
| `GET /api/n/<node>/manage/speed` | Lists the node's [speed](/docs/serve/usage/#speed) estimates per endpoint. `bands` holds the 80% interval of each rate, the overhead, and `ttft_s` as `{"low", "high"}`, and `covariance` the fit's 7×7 covariance matrix. Both are `null` for a borrowed estimate |
| `GET /api/n/<node>/manage/speed/endpoints/<id>` | One endpoint's estimate and last 500 responses, newest first. Unknown IDs return `404` |
| `DELETE /api/n/<node>/manage/speed/endpoints/<id>` | Deletes one endpoint's speed measurements, answering `{"removed": 0}` or `1` |
| `DELETE /api/n/<node>/manage/speed` | Deletes every speed measurement on the node |
| `GET /api/n/<node>/manage/efficiency` | Up to 20,000 [tasks](/docs/serve/usage/#efficiency) closed in range, newest first. `truncated` indicates more |

`GET /api/n/<node>/manage/efficiency` parameters and results:

| Parameter or field | Value |
|---|---|
| `from`, `to` | Unix seconds |
| `kind` | `main` or `subagent` |
| `project` | A project root |
| `judge` | What the decision model spent on labels since `from`, and `awaiting`, the turns still waiting for a label |
| A task's `capabilities` | Each `true`, `false`, or `null` when unknown |
| A task's `wrote_files` | Whether the task wrote files |

### Provider logins on a node

[Provider logins](/docs/serve/hub/#hub-provider-accounts) sign the node in to a provider.

| Route | What it does |
|---|---|
| `GET /api/n/<node>/manage/logins/choices` | Lists available providers |
| `POST /api/n/<node>/manage/logins` | Starts a login |
| `GET /api/n/<node>/manage/logins/<id>` | Reads a login's state |
| `POST /api/n/<node>/manage/logins/<id>/finish` | Finishes with pasted text or an API key |
| `DELETE /api/n/<node>/manage/logins/<id>` | Cancels a login |

### MCP servers of a node

`GET /api/n/<node>/manage/mcp` lists the [node's MCP servers](/docs/serve/node-settings/#node-mcp-servers) as `{"revision": "…", "applies": "now", "servers": [{"name": "github", "enabled": true, "timeout": 30000, "transport": "http", "url": "https://api.githubcopilot.com/mcp/", "headers": [{"name": "Authorization", "reference": "{env:GITHUB_TOKEN}"}], "sign_in": {"signed_in": true, "issuer": "…", "expires_at_ms": 1767225600000}, "live": {"connected": 2}}], "projects": [{"root": "…", "servers": [{"name": "local", "enabled": true, "transport": "stdio", "command": ["…"], "environment": ["TOKEN"], "trust": "untrusted"}]}], "projects_omitted": 0, "sessions": 3, "server_sets": 2}`, with the revision in `ETag`.

| Field | Value |
|---|---|
| `command`, `environment` | Replace `url` and `headers` for stdio. Display-only `command` shows the filename, flags, and plain paths, masking other arguments with `…`. Send `null` to keep it |
| `oauth` | For a server with a static client: `{"client_id", "client_secret", "callback_port", "callback_path", "callback_hostname"}` |
| A header without `reference` | Holds a value |
| `live` | Running sessions by state: `connected`, `connecting`, `awaiting_trust`, `disabled`, `failed`, `needs_auth`, or `refused` |
| `sessions` | Running session count |
| `server_sets` | Distinct server sets in use. Sessions can share sets |
| A project's `trust` | `trusted`, `untrusted`, `not_required`, or `unknown` for HTTP hostnames pending resolution at session start |
| A project's `problem` | `unreadable`, or `outside_roots` when its file is not listed |
| `projects_omitted` | Projects beyond the first 64 |
| `url_reference` | `true` for local HTTP servers with URL references. `sign_in` then omits `issuer` |
| `lent` | While the managing hub lends the node servers: `{"hub", "servers": [{"name", "url", "url_hidden", "timeout", "live"}], "refused": [{"name", "code"}]}` |
| `url_hidden` | `true` instead of `url` when the hub reads the address from a variable or file |
| A refused server's `code` | `name_taken`, `too_many_providers`, or another `invalid_` or `unsupported_` code |
| `replaced_by_hub` | `true` when a borrowed server replaces a project server |

For changes, `sessions` and `server_sets` count sessions and sets asked to reload:

| Route | What it does |
|---|---|
| `PUT …/manage/mcp/<name>` | [Add or replace a server](#add-or-replace-an-mcp-server) |
| `PATCH …/manage/mcp/<name>` | Turns the server on or off from `{"enabled": false}`, and answers `{"revision": "…", "enabled": false, "applies": "now", "sessions": 3, "server_sets": 2}`. Takes `If-Match` |
| `DELETE …/manage/mcp/<name>` | Removes the server and its tokens, and answers `{"revision": "…", "signed_out": true, "applies": "now", "sessions": 3, "server_sets": 2}`. Takes `If-Match`. See below for its errors |
| `POST …/manage/mcp/<name>/reconnect` | Restarts the server in every running session, and answers `{"sessions": 3, "server_sets": 2}` |
| `POST …/manage/mcp/<name>/auth` | [Begin OAuth sign-in](#sign-in-to-an-mcp-server) |
| `POST …/manage/mcp/<name>/auth/<flow>/finish` | [Finish OAuth sign-in](#sign-in-to-an-mcp-server) |
| `DELETE …/manage/mcp/<name>/auth` | Deletes sign-in tokens and returns `{"signed_out": true, "sessions": 3, "server_sets": 2}`. Missing servers return `404` (`kind: "unknown_server"`), active sign-ins `503` (`kind: "retry"`) |

If `DELETE …/manage/mcp/<name>` leaves tokens behind, retry with the new `ETag`. The response is `503` (`kind: "retry"`) while sign-in is in use, otherwise `500` (`kind: "partly_removed"`). A name neither configured nor signed in returns `404` (`kind: "unknown_server"`).

### Add or replace an MCP server

`PUT /api/n/<node>/manage/mcp/<name>` adds or replaces a server from `{"enabled": true, "timeout": 30000, "command": ["…"], "environment": {"TOKEN": "…"}}` or `{"url": "…", "headers": {"Authorization": "…"}, "oauth": {"client_id": "…", "client_secret": "…"}, "allow_http": false}`. It answers `{"revision": "…", "added": true, "applies": "now", "sessions": 3, "server_sets": 2}`, with `201` when it added one, and takes [`If-Match`](#revisions-and-if-match).

- Omit `enabled` or `timeout` to keep its value.
- `null` or `""` preserves a value only with an unchanged command or URL.
- `"command": null` keeps the stdio command.
- `"url": null` keeps the original HTTP URL, even if displayed redacted or normalized.
- `url` requires `http` or `https` and a host. Omit credentials, query, and fragment.

| Status | `kind` | When |
|---|---|---|
| `409` | `migration_pending` | Pending format upgrade |
| `409` | `mcp_unreadable` | The file does not load |
| `422` | `secret_required` | No saved value, command, or URL to keep |
| `422` | `invalid` | Invalid URL or server configuration, including reserved names |
| `422` | `reference_refused` | A new `{env:}` or `{file:}` reference |
| `422` | `plain_http` | HTTP outside numeric loopback without `allow_http`, including retained `{env:}` URLs after expansion |
| `422` | `too_large` | Over 64 entries, 8 KiB per value, or 2 KiB per URL |

### Sign in to an MCP server

`POST /api/n/<node>/manage/mcp/<name>/auth` begins an OAuth sign-in to an HTTP server, and answers `201` with `{"flow": "…", "authorize_url": "…", "redirect_uri": "…"}`. Each sign-in replaces the previous one for that server.

| Status | `kind` | When |
|---|---|---|
| `409` | `static_authorization` | The server has an `Authorization` header |
| `409` | `sign_in_beginning` | Sign-in still starting for this server |
| `422` | `not_http` | A stdio server |
| `422` | `url_has_credentials` | The URL has a user name, password, or query |
| `422` | `url_reference` | An `{env:}` or `{file:}` reference would expose its value in the authorization URL |
| `429` | `too_many_sign_ins` | The node already holds 8 sign-ins |

`POST /api/n/<node>/manage/mcp/<name>/auth/<flow>/finish` takes the browser's final address as `{"redirect_url": "…"}` and returns `{"sign_in": {"signed_in": true, …}, "sessions": 3, "server_sets": 2}`. Only the initiating browser or CLI can finish.

| Status | `kind` | When |
|---|---|---|
| `404` | `unknown_sign_in` | An unknown flow |
| `409` | `spent` | The sign-in already used its code |
| `409` | `server_changed` | Changed URL or client, server removal, sign-out, or another sign-in. No tokens saved |
| `410` | `expired` | The sign-in expired |
| `422` | `redirect` or `denied` | Invalid redirect. The flow awaits another |

### Providers of a node

`GET /api/n/<node>/manage/providers` lists the [node's providers](/docs/serve/node-settings/#node-providers) as `{"revision": "…", "providers": [{"slug", "kind", "hub", "display_name", "written", "definition", "references", "api_key", "api_key_text", "toml", "problems", "saved_provider_accounts", "lent_to"}]}`, with the revision in `ETag`. Providers appear in `providers.toml` order, then borrowed providers, then unlisted built-ins.

| Field | Value |
|---|---|
| `kind` | `custom`, `builtin`, or `hub_defined` |
| `hub` | Hub defining a `hub_defined` provider |
| `written` | Whether the provider has a table |
| `definition` | Form fields without the key. `null` for unreadable tables or built-ins without tables. For older clients, `api_key_env` gives `NAME` for an exact `{env:NAME}` key, otherwise `null` |
| `references` | Fields reading variables or files among `display_name`, `base_url`, and `default_model` |
| `api_key` | `unset` for no key or `api_key = ""`, `reference` for a single `{env:}` or `{file:}` reference, otherwise `set` |
| `api_key_text` | Literal `api_key` for a single reference or `""`, otherwise `null` |
| `toml` | Original provider tables with comments, excluding `accounts` and `switching`. Written keys show as `"<hidden>"` except single `{env:}` or `{file:}` references |
| `problems` | Load errors, unknown keys, keys ignored by built-ins, and slugs also lent by the managing hub. Hubs report why they withhold custom providers from borrowers |
| `saved_provider_accounts` | Whether the provider has saved accounts |
| `lent_to` | Node IDs borrowing this custom provider from the hub. Omitted if none |

`409` indicates a file error outside provider tables (`kind: "providers_unreadable"`) or a pending upgrade (`kind: "migration_pending"`).

`GET /api/n/<node>/manage/provider-schema` describes the keys the provider form edits, as `{"provider": [...], "purposes": [...], "model": [...], "model_entry": [...]}`, each key as `{"name", "type", "default", "min", "max", "choices", "description", "secret", "applies_to"}`.

- `model` covers `model_defaults` and `models` entries. `model_entry` lists entry-only keys such as `id`.
- `applies_to` is `custom`, `builtin`, or `both`. Only `api_key` has `secret: true`.
- Provider account routes edit `accounts` and `switching`. Only text edits change `plan`, `overrides`, and `enable_free_models`.

### Save a provider from the form

`PUT /api/n/<node>/manage/providers/<slug>` saves the provider from `{"display_name", "protocol", "base_url", "api_key_env", "api_key", "default_model", "discover_models", "purposes", "model_defaults", "models"}`. It answers `{"revision": "…", "created": false}`, with `201` and `"created": true` when it added the provider, and takes [`If-Match`](#revisions-and-if-match).

- Blank or omitted form fields remove their keys, with these exceptions:
  - Omit `api_key` or send `"<hidden>"` to keep it. `null` removes it. Blank writes `api_key = ""`.
  - Legacy `api_key_env` writes `api_key = "{env:NAME}"`. Blank or `null` removes this form of key.
  - Built-ins keep ignored keys.
- Keys outside the form stay unchanged.
- New custom slugs allow lowercase letters, digits, and dashes.
- Changed literal base URLs require `http` or `https`, at most 512 characters, and no username, password, query, or fragment.

If changing the base URL would send credentials to a new origin, check these response fields:

| Field | `true` while | Send |
|---|---|---|
| `written_key` | The save keeps the written key | A new `api_key`, or `null` |
| `keys_elsewhere` | A saved account or a named or default environment key would follow | `"keep_credentials_for_new_origin": true` beside the form's keys |

| Status | `kind` | When |
|---|---|---|
| `409` | `broken` | Unreadable table. Save its text instead |
| `409` | `providers_unreadable` | Another unreadable table blocks all saves |
| `409` | `hub_defined` | A slug the managing hub lends |
| `413` | | A body over 256 KiB |
| `422` | `hidden_key` | `"<hidden>"` on a provider without a written key |
| `422` | `builtin_key` | Changed value for an ignored built-in key |
| `422` | `invalid_slug` | Invalid new custom slug |
| `422` | `incomplete` | A custom provider missing `protocol`, `base_url`, or both |
| `422` | `base_url` | Invalid changed base URL |
| `422` | `invalid` | A provider that does not load |
| `422` | `reference` | An `{env:}` or `{file:}` reference that does not expand on the node |
| `422` | `key_for_old_origin` | Credentials would follow the origin change |
| `422` | `unlendable` | Borrowing nodes would refuse the edit. Includes the refusal `code` |
| `422` | `too_large` | The edit exceeds one link message for the listed `nodes` |
| `503` | `config_lock_unavailable` | The node cannot lock the file |

### Save a provider from its text

`PUT /api/n/<node>/manage/providers/<slug>/toml` saves `{"toml": "…"}` with `"keep_credentials_for_new_origin"` when needed. The [form route](#save-a-provider-from-the-form) response and checks apply except `broken`.

- Send only this provider's tables.
- Tables retain their position and comments. `accounts` and `switching` stay unchanged.
- `api_key = "<hidden>"` keeps the saved key.

Each of these gets `422` with its `kind`:

| `kind` | When |
|---|---|
| `syntax` | Invalid TOML. Only line and column returned |
| `too_deep` | Arrays and inline tables nested over 64 levels |
| `missing_table` | Missing provider table |
| `foreign_table` | Another table |
| `accounts_elsewhere` | An `accounts` or `switching` table |
| `unknown_key` | Unknown provider key |
| `hidden_key` | `"<hidden>"` without a written key or outside `api_key` |
| `invalid` | A provider that does not load |
| `conflicting` | Conflict with the rest of the file |

### Delete a provider

`DELETE /api/n/<node>/manage/providers/<slug>` removes a custom provider's tables and answers `{"revision": "…", "provider_accounts_deleted": 0}`. It takes [`If-Match`](#revisions-and-if-match).

`{"delete_provider_accounts": true}` also signs out and counts all saved accounts, even after table removal.

| Status | `kind` | When |
|---|---|---|
| `404` | `unknown_provider` | Unlisted slug unless deleting remaining accounts |
| `409` | `builtin` | A built-in |
| `409` | `hub_defined` | A provider the managing hub lends |
| `409` | `lent` | Borrowing node IDs in `nodes` |
| `500` | `provider_accounts_not_deleted` | Accounts remain after table removal. Retry with the new `revision` |

### Rename a provider

`POST /api/n/<node>/manage/providers/<slug>/rename` renames a custom provider, sent as `{"to": "<new slug>"}`. It answers `{"revision": "…", "slug": "<new slug>", "warnings": […]}`, with the revision in `ETag`, and takes [`If-Match`](#revisions-and-if-match). Borrowers get the new slug too.

Each warning has a `kind`:

| `kind` | Fields | Meaning |
|---|---|---|
| `env_name` | `from`, `to`, `set` | The provider reads the new variable. `set` indicates a value in the old one on this node |
| `key_env_written` | `name` | The node preserved the old key variable in `api_key` as `{env:NAME}` |
| `model_filter` | `key`, `pattern` | A global `caudra.toml` pattern in `allowed_models` or `excluded_models` matches only the old slug. Renaming leaves it unchanged |
| `steering_kept` | `key` | The old `[agent.steering.models]` key remains because the new slug already has one for this model |
| `history_kept` | `rows` | Count of rows retained under the old slug because the new slug already has them |

| Status | `kind` | When |
|---|---|---|
| `404` | `unknown_provider` | Unlisted slug |
| `409` | `builtin_provider` | A built-in |
| `409` | `hub_provider` | A provider the managing hub defines |
| `409` | `lent_provider` | The managing hub lends accounts for this provider |
| `409` | `provider_exists` | Another provider, saved account, or history uses the new slug |
| `409` | `busy` | Account rename in progress for this provider |
| `422` | `invalid` | Invalid new slug |
| `422` | `unlendable` | Borrowers would refuse the new slug |
| `500` | `partly_renamed` | Hub assignments failed to move or the rename stopped after its first change. Repeat the rename to finish without an `If-Match` check |
| `500` | `write_failed` | Other write failures |

## Hub provider accounts and assignments

Hub routes manage resources this server lends to nodes.

| Route | What it does |
|---|---|
| `GET /api/hub-provider-accounts` | Lists [hub provider accounts](/docs/serve/hub/#hub-provider-accounts), borrowers, and latest quota readings |
| `GET /api/nodes/<id>/hub-provider-accounts` | Lists hub provider accounts and which the node may borrow, with the revision in `ETag` |
| `POST /api/hub-provider-accounts/providers` | Adds a custom provider to the server's `providers.toml`, as [Custom providers](/docs/serve/hub/#custom-providers) describes |
| `PUT /api/nodes/<id>/hub-provider-accounts` | Replaces the provider accounts the node may borrow from `{"assigned": [...]}`. A server that cannot read its provider accounts answers `500` with `kind: "unreadable"` |
| `GET /api/hub-mcp` | Lists [hub MCP servers](/docs/serve/hub/#hub-mcp-servers), lending eligibility and refusals, sign-ins, and assigned nodes |
| `GET /api/hub-assignments` | Lists paired nodes and their allowed provider accounts, models, and MCP servers. `ETag` holds the revision |
| `POST /api/hub-assignments` | [Assign or withdraw](/docs/serve/hub/#managing-nodes-in-bulk) provider accounts, models, and MCP servers across nodes in one save |

## Hub projects

These routes list the [projects](/docs/projects/) of this server and its nodes, and decide which project a folder belongs to.

| Route | What it does |
|---|---|
| `GET /api/hub-projects` | Lists the projects with their folders on each machine, and the folders refused every project |
| `GET /api/hub-projects/review` | Lists the folders that wait for a decision and the projects that may merge |
| `PATCH /api/hub-projects/<id>` | Changes a project from `{"name": "…", "description": "…", "revision": 3}`, where `name` or `description` may be left out |
| `DELETE /api/hub-projects/<id>` | Deletes a project from `{"revision": 3}` and refuses its folders every project |
| `POST /api/hub-projects/merge` | Folds the project `from` into the project `into` |
| `POST /api/hub-projects/bind` | Binds a folder to `project` |
| `POST /api/hub-projects/unbind` | Refuses a folder every project |
| `POST /api/hub-projects/split` | Binds a folder to a new project of its own |

`PATCH` and `DELETE` read the `revision` of the project from the JSON body rather than from `If-Match`.

`bind`, `unbind` and `split` name the folder by its `local_id`, and by its `node` unless it is on this server. They answer the `project` the folder belongs to now, or `null` after `unbind`.

When a session does not start because its folder [only looks like a project](/docs/acp/sessions/#space-of-a-session) of another space, send the user's answer to `bind` or `unbind` with that project as `guess`:

- The answer counts only while Caudra still matches the folder to that project and nobody confirmed it.
- Otherwise nothing changes, and the server answers `409 Conflict` with `kind: "guess_outdated"`. Start the session again.
- `project` and `guess` of a `bind` must name the same project. `split` takes no `guess`.

The server refuses a change of projects or folders with one of these answers:

| Status | `kind` | When |
|---|---|---|
| `400` | `invalid_body` | The route does not take this body |
| `403` | `not_managing` | This server does not manage the node |
| `404` | `unknown_project` | The server has no project with this id |
| `404` | `unknown_folder` | The server has no folder with this `local_id` |
| `404` | `unknown_node` | No node with this id is paired |
| `409` | `revision_conflict` | The project changed after its `revision` |
| `409` | `spaces_apart` | The projects to merge belong to different spaces |
| `409` | `guess_outdated` | The folder was decided before the answer arrived |
| `409` | `node_offline` | The node is not linked, or cannot take the change now |
| `500` | `unreadable` | The server cannot read or save its projects |

## Nodes and memory

These routes pair, list, and remove nodes, and manage the memory collections they share.

| Route | What it does |
|---|---|
| `GET /link` | Connects a [linked process](/docs/serve/nodes/) without a bearer token |
| `POST /link/gather` | Reports node addresses before [hole punching](/docs/connect/#direct-connections) without a bearer token |
| `GET /api/nodes` | [List paired nodes and linked local processes](#list-nodes) |
| `POST /api/nodes/invitations` | [Invite one node](#invite-a-node) |
| `PATCH /api/nodes/<id>` | Renames a paired node from `{"label": "…"}`, replaces its [scopes](/docs/serve/nodes/#node-scopes) from `{"scopes": ["sessions", "mail"]}`, or both, and returns it as listed. A body with neither gets `422 Unprocessable Entity`, and an unknown `id` gets `404 Not Found` |
| `DELETE /api/nodes/<id>` | Revokes a node (`204 No Content`). Unknown IDs return `404 Not Found`. If saving fails, the server returns `500 Internal Server Error` and still refuses the node |
| `POST /api/nodes/<id>/remove` | Returns `204 No Content` after reclaiming loans and removing the node. Unknown IDs return `404 Not Found`, revoked nodes `409 Conflict`. After `500 Internal Server Error`, retry until removal succeeds before pairing again with a new invitation |
| Routes under `/api/memory` | Manage memory collections, as [Memory collections](#memory-collections) describes |

### List nodes

`GET /api/nodes` lists paired nodes and local processes linked now, as `[{"id": "…", "label": "…", "kind": "remote", "online": true, "instances": [{"instance": "…", "process_kind": "tui", "pid": …, "app_version": "…", "linked_at": …, "policy": {"revision": 1, "paused": false, "allow_new_sessions": false, "roots": [], "max_permission_mode": "ask", "services": []}}], "sessions": {"total": 2, "offline": 0}, "scopes": ["sessions", "workbench", "terminal", "browser", "mail", "mail:wake", "memory"], "created_at": …, "last_seen": …, "revoked_at": null, "invitation_id": "…"}]`. Times are UTC milliseconds.

| Field | Value |
|---|---|
| `kind` | `"remote"` or `"local"` |
| `invitation_id` | Last pairing invitation ID. `null` for local processes and pairings before ID recording |
| An instance's `pid` | For display, not identity |
| An instance's `policy` | Its own, from its first appearance online |
| `created_at`, `last_seen` | `null` for local processes |
| `spaces` | How the node follows the hub's [spaces](/docs/spaces/#spaces-on-linked-machines), such as `{"confirmed": 12, "blocked": null}`. `confirmed` is the last revision it applied since this server started, or `null`. `blocked` says why no session opens there, and is `null` while the node is not linked. The whole field is `null` for local processes and while spaces are not in use |

### Invite a node

`POST /api/nodes/invitations` mints an invitation that pairs one node, as `{"urls": ["ws://…/link#v=1&id=…&secret=…&hub=…"], "expires_at": …, "invitation_id": "…"}`, with a URL at each interface, in the order `caudra serve pair` lists them. An optional JSON body, such as `{"scopes": ["sessions", "mail"], "label": "vm-0042", "ttl_secs": 60}`, sets what the invitation grants:

| Key | Value |
|---|---|
| `scopes` | Replaces the [scopes](/docs/serve/nodes/#node-scopes) the node gets |
| `label` | Overrides the node's listed name |
| `ttl_secs` | Invitation lifetime in seconds. Values below 1 become 1 and values above 300 become 300 |

- All keys are optional. Defaults: every scope and a 5-minute invitation.
- Unknown keys, unknown scopes, and names invalid for `--name` return `400 Bad Request`.
- `GET /api/nodes` shows the non-secret `invitation_id` after pairing.
- Signed-in browsers also get `interfaces` (interface and address) and `qr_codes` in URL order. These match `links` and `qr` in [`POST /api/devices/invitations`](/docs/serve/api/#invite-a-device).

### Memory collections

The `/api/memory` routes manage every memory collection on the server. While the server shares no memory, every `/api/memory` route answers `503 Service Unavailable`.

| Route | What it does |
|---|---|
| `GET /api/memory/collections` | Lists all collections |
| `POST /api/memory/collections` | [Create a shared collection](#create-a-memory-collection) |
| `GET /api/memory/collections/<id>` | Answers the collection as the list shows it, with `notes: [{"name": "deploy.md", "bytes": 120, "revision": 41, "updated_ms", "origin": {"kind": "session", "session": "…"}}]` and its revision in the `ETag`. An unknown ID gets `404 Not Found` |
| `PATCH /api/memory/collections/<id>` | [Change a collection](#change-or-delete-a-memory-collection) |
| `DELETE /api/memory/collections/<id>` | [Delete a shared collection](#change-or-delete-a-memory-collection) |
| `GET`, `PUT`, `DELETE /api/memory/collections/<id>/notes/<name>` | Read, write, and delete [notes](#memory-notes) |
| `POST /api/memory/bulk` | [Move or delete notes](#memory-notes) in bulk |
| `GET /api/memory/search?q=<text>` | Finds collections and notes by a text of up to 200 characters. `limit` is 20 by default and at most 50. `collection=<id>` searches the notes of one collection, with a `limit` of up to 200. `space=<space>` searches only what the agents of that [space](/docs/spaces/) may use. A space this server does not have gets `404 Not Found` with the `kind` `unknown_space` |
| `GET` and `POST /api/memory/assignments` | Read and change [sync assignments](#memory-assignments) |

`GET /api/memory/collections` answers `{"revision": "…", "collections": [{"id": "work", "scope": "global/work", "kind": "shared", "description", "belongs", "excludes", "sensitive", "everywhere", "targets", "created_by", "revision": 3, "note_count": 2, "bytes": 240, "members": [{"id": "<node>", "label", "online", "memory_allowed"}]}]}`, with `revision` also in the `ETag`.

- A shared collection's `id` is its name.
- Each project's own memory follows as `local:` and the base64url of its state directory's name, with `project` naming that directory and no members. Once you have a second [space](/docs/spaces/), `project_id` is the ID of the [project](/docs/projects/) that the memory belongs to. The memory of a folder in no project has none and belongs to `General`.
- A collection this server mirrors from another hub has `mirrored_from`.
- A note's `revision` is the journal number of its current version. `origin.kind` is `session`, `external`, `import`, `learner`, `dream`, `revert`, or `synced`.

### Create a memory collection

`POST /api/memory/collections` creates a shared collection from `{"name", "description", "belongs", "excludes", "sensitive", "everywhere", "targets": [{"project": "prj_…", "subpath": "…"}], "space": "spc_…"}`. `space` is the ID of the [space](/docs/spaces/) it belongs to, `General` when it is left out. It answers `201 Created` with the collection, its revision in the `ETag`.

| Status | `kind` | When |
|---|---|---|
| `404` | `unknown_space` | A space this server does not have |
| `409` | `name_taken` | A name in use |
| `409` | `cap_reached` | The server already has 32 shared collections |
| `422` | `invalid` | An invalid draft, with the `field` at fault |
| `428 Precondition Required` | | A request without `If-None-Match: *` |

### Change or delete a memory collection

`PATCH /api/memory/collections/<id>` updates `description`, `belongs`, `excludes`, `sensitive`, `everywhere`, or `targets` as the operator at the `If-Match` revision. Operators can clear `sensitive`. Project memory accepts only text changes.

`DELETE /api/memory/collections/<id>` removes a shared collection at the revision in `If-Match`. Each node drops its synced copy. `?with_notes=true` deletes notes first.

| Status | `kind` | When |
|---|---|---|
| `409` | `read_only` | A mirrored collection |
| `409` | `not_empty` | A `DELETE` of a collection with notes, without `?with_notes=true` |
| `409` | `undeletable` | A `DELETE` of the `default` collection |
| `409` | `local_collection` | A `DELETE` of a project's own memory |
| `412` | `stale_revision` | Stale `PATCH`. `current` contains the latest collection |

### Memory notes

`GET /api/memory/collections/<id>/notes/<name>` answers `{"name", "bytes", "revision", "updated_ms", "origin", "body"}`, with `revision` in the `ETag`.

- `PUT` takes `{"body": "…"}`. It creates the note with `If-None-Match: *` and answers `201 Created`, or replaces it at the revision in `If-Match`.
- `DELETE` takes `If-Match` too.
- A note that changed since gets `412` with its current revision in `current`.
- The server records the change as made outside Caudra, and it syncs like any other.

`POST /api/memory/bulk` moves or deletes up to 1,024 notes, as `{"action": "move", "to": "<id>", "items": [{"collection": "<id>", "name", "revision"}]}` or `{"action": "delete", "items": […]}`, at the list's `revision` in `If-Match`.

- When the collections, their members, or which ones the server's own sessions use changed since, it gets `412` and changes nothing.
- Otherwise it answers `{"results": [{"collection", "name", "outcome", "detail"}]}`.

| `outcome` | Meaning |
|---|---|
| `moved`, `deleted` | Done |
| `stale` | The note's revision changed |
| `taken` | The target holds a note of that name |
| `missing` | The note does not exist |
| `refused` | Refused, with the reason in `detail` |

### Memory assignments

`GET /api/memory/assignments` lists the nodes each shared collection syncs with, as `{"revision": "…", "assignments": [{"collection": "work", "nodes": ["<node>", "self"]}], "nodes": [{"id", "label", "online", "memory_allowed"}]}`.

- `self` in a collection's `nodes` includes the server's own sessions.
- Top-level `nodes` lists unrevoked paired nodes. `memory_allowed` indicates the `memory` scope.

`POST /api/memory/assignments` takes `{"changes": [{"collection": "work", "add": ["<node>"], "remove": ["<node>"]}]}` at the list's `revision` in `If-Match`, and gets `412` when the revision changed.

- Added nodes mirror the collection on next link. Removed nodes drop their copies.
- Removing `self` hides the collection from server sessions next turn. Adding it shows it after session start or compaction. Other nodes keep syncing.

It answers `{"revision", "results": [{"collection", "node", "outcome", "reason"}]}`, where `outcome` is `added`, `removed`, `unchanged`, or `refused`, and `reason` is `unknown_collection`, `local_collection`, `unknown_node`, `no_memory_grant`, or `mirrored`.

### A node's own memory

`GET /api/n/<node>/manage/memory/collections` answers the node's own memory as `GET /api/memory/collections` answers it, without members. Only the server that [manages](/docs/serve/nodes/#manage-a-node) the node reaches these routes.

- `GET` and `PATCH …/collections/<id>`, `GET`, `PUT`, and `DELETE …/notes/<name>`, and `POST /api/n/<node>/manage/memory/bulk` work as on the server.
- A collection the node mirrors gets `409` with `kind: "read_only"` for `PATCH`, while its notes change and sync.
- The node lists `memory.read` and `memory.write` among its operations.
