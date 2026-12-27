---
title: "Hub resources"
description: "Provider accounts, models, MCP servers, and secrets that Caudra Serve keeps and lends to its nodes."
---

A hub lends resources to the [nodes it manages](/docs/serve/nodes/#manage-a-node). Choose the nodes for each resource in [Manage nodes…](#managing-nodes-in-bulk). See [Hub library](/docs/serve/hub-library/) for skills, prompts, and commands.

## Hub provider accounts

Sign in once on the hub to share a provider account across managed nodes.

1. On the server's `Providers` page, choose `Sign in`.
2. Select a provider or type a name to filter the list. Subscription providers come first, followed by other built-ins, custom providers, and the bundled catalog.
3. Choose a login method and complete the prompt. The hub saves the account as `caudra auth login` does. Closing the dialog cancels a pending login.
4. On a paired node's `Providers` tab, check the accounts under `Hub accounts`. The bottom bar counts changes and offers `Save` and `Discard`. Unmanaged nodes show why they cannot borrow new accounts.

Every provider accepts an API key. Anthropic, OpenAI, xAI, GitHub Copilot, and GitHub Enterprise also offer subscription login.

| Login | Prompt |
| --- | --- |
| API key | Enter the key. |
| Device code | The dialog shows the code and waits for the provider. |
| Paste | Paste the code the provider shows. |
| GitHub Enterprise | First enter the host, such as `company` or `company.ghe.com`. The dialog rejects `github.com`. |
| Claude subscription | The dialog first shows Anthropic's notice. Its terms limit Pro and Max subscriptions to official clients. |

The node marks borrowed accounts with `(hub)`, as in `work (hub)`. Auto chooses among local and borrowed accounts. A pinned hub account stays pinned across restarts even if a local account later takes its name.

- If another browser changed the list, the hub saves nothing and offers `Reload`.
- The tab warns under a borrowed Claude subscription or Copilot account when another node shares it.
- On the server's own `Providers` tab under `Nodes`, `Use on this hub` for an account saved by `caudra auth login` matches `This hub` in `Manage nodes…`. An account the hub's own sessions never use is marked `Lend only`, as [Lend only](/docs/accounts/#lend-only) describes.

### Sign in again

`Sign in again` on an account's card on the hub's `Providers` page renews a subscription that expired or was revoked. The new sign-in replaces only that account, so its assignments, order, and pins stay.

1. Choose `Sign in again`. When the provider refused the saved sign-in, the card also shows `Sign-in refused`.
2. Complete the provider's subscription login. xAI first asks for `Device code` or `Browser`, and GitHub Enterprise for its host.
3. Sign in as the same account as before. If the provider reports a different one, the hub saves nothing and the dialog says so. When the provider does not name the account, the hub saves the sign-in.

A chat turn that fails because the provider refused a subscription shows the same button on its error. It signs in on the hub for an account the hub lends, and on the session's own node for any other. When Caudra cannot tell which account failed, the error links to `Open Providers`.

Running sessions use the new sign-in on their next request, so send the message again. API key accounts have no `Sign in again`. Use `Sign in` and enter the new key.

### Copilot accounts

Copilot signs each request with the GitHub token itself, so the hub lends GitHub Copilot and GitHub Enterprise accounts only from its own GitHub sign-in with just `read:user` scope.

- Tokens from `gh`, `GH_TOKEN`, `COPILOT_GITHUB_TOKEN`, a paste, or a sign-in before Caudra recorded token sources stay on the hub. Both `Providers` views mark them `Not lendable`. Sign in again on the hub to lend the account.
- The node never saves the borrowed token or Enterprise host to disk. Only the hub signs in again. Revoking the token on GitHub signs out the hub and every borrower.

### Provider account leases

A node receives keys and tokens only for assigned provider accounts and never saves them to disk.

| Event | Effect |
| --- | --- |
| Link active | The node renews 15-minute API key leases. Only the hub renews subscription tokens. |
| Key changes on hub | The node drops the old key within 15 seconds. |
| Link ends | The node drops keys and tokens and requests them again on reconnect. While the hub is unreachable, the node shows `hub unreachable` and Auto uses local accounts. |
| Assignment removed, node revoked, or management transferred | The hub tells the node to drop access. Once the node's pins name another managing hub, the node independently drops the old hub's keys and tokens and rejects late arrivals. |

### Subscription quotas

`Providers` groups the hub's accounts by provider and names who uses each one, for example `Used on this hub, lent to gpu`. Borrowers share the same quota, so the page shows the newest reading with its source and time.

```mermaid
sequenceDiagram
  participant Page as Providers
  participant Hub
  participant Node as Borrowing node
  participant Provider
  Page->>Hub: Open or refresh
  Hub->>Provider: Read quota
  Hub->>Node: Request quota refresh
  Node->>Provider: Read quota
  Node->>Hub: Report reading
  Hub->>Page: Latest reading
```

- Opening the page or choosing `Refresh` reads every subscription the hub keeps, with or without linked nodes, and asks each managed node that holds a lease of one to read its own.
- The page keeps showing the accounts during a refresh, which ends when every node asked reports or after 20 seconds.
- Opening or refreshing a node's `Providers` tab also reads borrowed subscriptions. Nodes resend the readings they hold on each refresh, so they reappear after a hub restart.
- `This server` comes first. Its status distinguishes no reading yet, no quota from the provider, failures with reasons, and readings over 10 minutes old. Reported credit balances appear too, such as ChatGPT credits.
- Bars use the warning color below the hub's `prefer_below` and the error color below `switch_below`.

### Custom providers

`Add custom provider` on the hub's `Providers` page adds a local server or company gateway to `providers.toml` under a slug derived from its name, as `caudra auth login` does.

| Field | Rules |
| --- | --- |
| Name | No existing provider can answer to the name. |
| Protocol | OpenAI Chat Completions, OpenAI Responses, Anthropic Messages, or Google Gemini |
| Base URL | `http` or `https`, without a user name, password, query, or fragment. This keeps keys out of addresses. |
| Models | List the models or leave the list empty for nodes to ask the endpoint. |
| API key | A key becomes a regular provider account. Without one, the `default` account runs keyless. A later key creates a separate account that nodes borrow only when checked. |

The form rejects a name, base URL, or model that reads a variable or a file.

`Custom providers` lists each provider and its borrowers.

- `Edit` opens the [node provider editor](/docs/serve/node-settings/#node-providers). Newly added providers show `Edit options…` for model defaults, purposes, and per-model options omitted from the dialog.
- `Delete` removes the provider. While nodes borrow it, the hub refuses deletion and names the nodes to remove it from first.
- Use `Rename` under `Nodes` on the hub's own `Providers` tab. [Renaming](/docs/providers/#renaming-a-provider) keeps assignments under the new slug. Even nodes offline during the rename follow it.

### Custom provider limits

Borrowing a custom provider account also gives the node the hub's definition without writing it to the node's `providers.toml`.

| Part of the definition | What reaches the node |
| --- | --- |
| Provider | Name, protocol, base URL, `discover_models`, `default_model`, `purposes`, and `model_defaults` as written |
| `models` | Each entry with all keys, including reasoning options, prices, and limits |
| Hub-only fields | The definition excludes `api_key`, `accounts`, `switching`, `plan`, `overrides`, and `enable_free_models`. |

The hub withholds definitions that nodes would reject or that contain `{env:NAME}` or `{file:PATH}` anywhere in the shared fields. `Providers` marks the accounts `Not lendable` and explains why. The node's `Providers` tab shows the base URL under `Sends to` and any refusal reason.

| Check | Node limit |
| --- | --- |
| Providers | 8 custom providers per list, each with a valid base URL |
| Models | 32 per provider, IDs up to 128 characters |
| Model settings | Valid model fields only. Token counts up to 16,777,216, nonnegative prices, up to 8 reasoning options, and up to 16 levels per effort option. |
| Purposes | Only `fast` and `best`, each with 1 to 32 prefixes. A prefix cannot belong to both. |
| Older nodes | Nodes without support for full definitions refuse all custom providers with `unsupported_version`. Update the hub and nodes together. |

The node uses only the borrowed accounts and the hub's base URL. Local keys, variables, and `<SLUG>_BASE_URL` cannot override them.

- A matching built-in, catalog, or local `providers.toml` slug blocks both the definition and its accounts, even at the same URL. Adding that slug locally stops use immediately. The hub shows the refusal next time it sends the list.
- Unchecking the accounts or ending management removes the borrowed definition.

### Provider account and quota API

`GET /api/hub-provider-accounts` returns `{"provider_accounts": [{"provider", "provider_account", "kind", "leasable", "nodes", "readings", "hub_reading", "switch_below", "prefer_below"}], "refreshing"}`.

| Field | Meaning |
| --- | --- |
| `kind` | `subscription`, `api_key`, or `keyless` |
| `leasable`, `unlendable` | `false` for ineligible Copilot tokens or withheld custom providers. `unlendable` gives `token_origin`, `reference`, or the node's refusal code. |
| `base_url` | Destination for a custom provider |
| `readings` | Each reading is `{"node", "observed_at_ms", "windows": [{"label", "used_percent", "resets_at_ms"}]}`. |
| `hub_reading` | Hub subscription status. `reading` is `true` during a read. `state` is `not_read`, `read` with `observed_at_ms`, `stale`, and `windows`, `unsupported`, or `failed` with a `reason`. A failed read adds `"sign_in_refused": true` when the provider refused the sign-in with `401` or `403`. |
| `refreshing` | `true` during reads, requests to nodes, and the wait for reports of up to 20 seconds |

`POST /api/hub-provider-accounts/refresh` starts a [quota refresh](#subscription-quotas) and returns `202 Accepted` before providers reply. A request during reads or requests to nodes starts no second refresh.

### Node provider account API

`GET /api/nodes/<id>/hub-provider-accounts` returns assignments and an `ETag` containing `revision`.

```json
{
  "revision": "4",
  "managed": true,
  "provider_accounts": [{"provider": "anthropic", "provider_account": "work", "kind": "subscription", "leasable": true, "assigned": true, "shared_with": 1, "warning": "..."}]
}
```

| Field | Meaning |
| --- | --- |
| `managed` | Whether the hub manages the node |
| `shared_with`, `warning` | Count of other eligible borrowers. `warning` holds the provider notice for a shared Claude subscription or Copilot account. Anthropic limits Pro and Max subscriptions to official clients. |
| `usage`, `switch_below`, `prefer_below` | Node's latest reading if available and the hub's thresholds for that provider |
| `base_url` | Destination for each custom provider account |
| `refused` | Latest custom provider refusals as `{"slug", "code"}`. Codes include `slug_taken`, `invalid_base_url`, `invalid_models`, `invalid_model_fields`, `invalid_purposes`, `invalid_default_model`, `too_many_providers`, `unsupported_version`, and other `invalid_` or `unknown_` codes. |

`PUT` replaces the whole list with `{"assigned": [{"provider": "anthropic", "provider_account": "work"}]}`. Add `"keyless": true` for a keyless custom provider account. Send the exact quoted `ETag` in `If-Match`.

| Status | Cause |
| --- | --- |
| `428` | Missing `If-Match` |
| `412` | Stale, weak, or differently written `ETag` |
| `409` | `kind: "not_managing"` for an unmanaged node. An empty list is always allowed. |
| `422` | Unknown account, `kind: "not_leasable"` for an ineligible account, or `kind: "too_many_provider_accounts"` for a list larger than one link message. `limit_bytes` gives the limit. |

### Custom provider API

`POST /api/hub-provider-accounts/providers` adds a provider with `{"name", "protocol", "base_url", "models", "keyed"}` and returns `201` with `{"provider": "<slug>"}`. Use `openai`, `openai-responses`, `anthropic`, or `google` for `protocol`. `keyed` indicates that a key login follows.

| Status | `kind` | Cause |
| --- | --- | --- |
| `409` | `"taken"` | Name already in use, including a simultaneous addition |
| `409` | `"busy"` | Other edits keep changing `providers.toml` |
| `422` | `"reference"` | Field contains `{env:NAME}` or `{file:PATH}` |
| `422` | Node refusal code | Definition violates [custom provider limits](#custom-provider-limits) |

### Provider login API

The hub's sign-in dialog uses `/api/n/self/manage/logins`. Each [managed node](/docs/serve/nodes/#manage-a-node) offers the same routes. Only the initiating browser or command line can read or finish a login. Responses never include tokens or keys.

| Method and path under the login route | Request or result |
| --- | --- |
| `GET /choices` | Returns `{"providers": [{"provider", "name", "source", "methods", "key_optional", "needs_host"}]}` in dialog order. `source` is `built_in`, `custom`, or `catalog`. Hub-defined providers use only borrowed accounts and do not appear. |
| `POST` to the base route | Takes `{"provider", "method", "notice_accepted"}` plus `host` for `copilot-enterprise`. Add `provider_account` to [sign in again](#sign-in-again) to a stored account of that provider. Choose a listed method: `subscription`, `device`, `browser`, or `api_key`. Returns `201` with `{"id", "provider", "state", "challenge"}`. `challenge.kind` is `device_code`, `paste`, or `api_key`. |
| `POST /<id>/finish` | Takes `{"pasted": "..."}` or `{"api_key": "..."}`. |
| `GET /<id>` | Returns `state`: `pending`, `in_progress`, `done`, `cancelled`, `expired`, or `failed`. A successful save gives `done` and the saved name in `provider_account`. A failed save gives `failed` and says why in `problem`, as `{"kind", "error"}`. |
| `DELETE /<id>` | Cancels the login. |

Login limits:

- When a notice applies, requests return `409` with `kind: "notice_required"` and the `notice` until you set `notice_accepted`.
- With `provider_account`, the base route returns `422` when the node does not store that account. The login ends `failed` with `kind: "other_account"` when the provider reports a different account, or `"account_gone"` when the account was removed or renamed during the login. Neither saves anything.
- Nodes that run an older Caudra return `400` for `provider_account`. Update them first.
- Each node holds up to 8 logins, then returns `429`. Logins disappear 5 minutes after ending or 30 minutes after starting, whichever comes first.

## Hub models

The hub lends [decision](/docs/providers/#decision-endpoints) and [embedding endpoints](/docs/providers/#embedding-endpoints) from its `providers.toml`, listed on its `Models` tab. On `Providers`, `Decision and embedding models` lists each endpoint and its borrowers. `Used on this hub` marks the active model of each kind.

1. On a [managed node](/docs/serve/nodes/#manage-a-node), open `Models` and check endpoints under `Hub models`.
2. Choose `Save` in the bottom bar. Lending a model never activates it automatically.
3. If another model of that kind is active, choose `Use` to switch or `Keep` to stay with it. When the kind is `Off`, the tab offers available models. Select a `From hub` endpoint by its hub name under `In use`.

The hub sends protocol, base URL, model, and settings as written. The node never writes borrowed endpoints to `providers.toml`. Requests use only the hub's address and leased key, never local keys or variables.

| Condition | Result |
| --- | --- |
| Base URL or model contains `{env:NAME}` or `{file:PATH}`, or URL contains a user name, password, query, or fragment | Both pages show `Not lendable` with the reason. The endpoint stays on the hub. |
| No key saved on hub | Each time a node asks, `caudra serve` reads `api_key` or the preset's variable. Only the hub resolves key references. Without a required key, the endpoint stays on the hub. |
| Key required | The [15-minute lease](#provider-account-leases) renews while linked. A key change drops the old key. |
| Lent without a key | No lease needed. Adding a key on the hub and saving assignments again leaves the node keyless. The row notes the missing key. Choose `Lend the key`, then `Save`. |
| Local name taken for that kind or more than 8 borrowed endpoints | The node refuses the endpoint. The hub explains why. |
| Assignment or management ends | The node drops the endpoint and key. A lease also ends with its link. If the active lease ends, the node turns that kind off without a fallback. `Models` explains why. |

Sessions check the lease at startup. Running sessions, including terminal sessions started before linking, switch when the active endpoint arrives, its key changes, or the hub withdraws it.

### Rename a hub model

Renaming an endpoint on the hub's `Models` tab keeps assignments, leases, and active selections, even for nodes offline during the rename.

- Running sessions keep using the endpoint as long as the same hub lends it under the same management. Swapping names preserves each selection.
- Recorded spend follows the rename unless the node owns an endpoint under either name.
- If a local endpoint takes the borrowed name, including after a rename, the node uses neither. `Models` reports the name conflict and the hub shows the refusal.
- If the hub reuses a removed endpoint's name or lends two endpoints with one name, the node clears that selection.
- If the rename stops partway through the assignments, repeat the same rename to finish it.

### Hub models API

`GET /api/hub-models` returns `{"endpoints": [{"class", "name", "protocol", "model", "base_url", "keyed", "lendable", "unlendable", "reason", "nodes"}]}`.

| Field | Meaning |
| --- | --- |
| `class` | `decisions` or `embeddings` |
| `base_url` | Present only for endpoints the hub can lend |
| `unlendable` | `reference`, `key_unset` for an unset variable, `key_unreadable`, `key_too_large` for a key exceeding one link message, or a node refusal code |

`GET /api/nodes/<id>/hub-models` returns `revision` in the `ETag`, `managed`, and the same endpoints with `assigned` instead of `nodes`. `assigned_keyless` marks assignments without keys. `refused` lists the last refusals as `{"class", "name", "code"}` with `name_taken`, `too_many_providers`, or an `invalid_` or `unsupported_` code.

`PUT` replaces the list with `{"assigned": [{"class": "decisions", "name": "judge"}]}`. Follow the [account `If-Match` rules](#node-provider-account-api). Preserve `assigned_keyless` as `"keyless": true` until the user chooses the key.

| Status | Cause |
| --- | --- |
| `409` | `kind: "not_managing"` for an unmanaged node |
| `422` | Unknown endpoint, an ineligible endpoint with its `unlendable` code in `kind`, or `kind: "too_many_provider_accounts"` when endpoints and accounts exceed one link message |

The hub logs each loan or withdrawal at `info` with the requesting browser or command line, node, endpoint kind, and name. Logs omit keys and addresses.

## Hub MCP servers

`MCP servers` at `/hub/mcp` lists every server in the hub's global `mcp.toml`. The hub lends [remote servers](/docs/mcp/#servers-from-a-hub) to managed nodes. Command servers run only on the hub, as their cards indicate.

`Add server` in the header or empty page opens the [node MCP form](/docs/serve/node-settings/#node-mcp-servers). Each card shows the URL as written, header names, hub session status, assignments, and sign-in method: `No sign-in`, `Headers`, or `OAuth`.

| Control | Effect |
| --- | --- |
| `On this hub` | Switches hub sessions immediately without changing assignments. Turn it off and assign nodes for `Nodes only`. Cards name users, for example `Used on this hub, lent to gpu`. |
| Card menu | Edit, reconnect, sign in or out, or remove the server. |
| `Manage nodes…` | [Choose borrowers](#managing-nodes-in-bulk). `This hub` matches the card switch and is the only adjustable row for a command server. Node refusals include reasons, such as an existing local server with the same name. |

All borrowers with the same headers or OAuth sign-in appear to the MCP server as one user with the same access. The card warns while multiple nodes share that identity. `Review` warns before a save shares it. Lend only to trusted nodes or configure separate servers on each node's `MCP` tab.

### MCP sign-in and lending

A node keeps the MCP sign-in method it received at assignment. If it received no sign-in and the hub signs in later, remove the assignment and add it again as the dialog suggests.

- `Not lendable` includes the reason. For unset variables or unreadable files in headers, the card names the affected headers. No node gets those values until the hub can read them.
- OAuth cards show `Signed in`, `Signed out`, or `Sign-in refused` when renewal fails at the authorization server. Lending requires `Signed in`.
- Use `Sign in` or `Sign in again` and [paste the redirect address](/docs/mcp/#sign-in-from-the-web). A server that registers its own client counts as `No sign-in` until the hub signs in through the card menu.

### Hub MCP API

`GET /api/hub-mcp` returns `{"servers": [{"name", "transport", "url", "auth", "allow_private", "lendable", "unlendable", "reason", "headers", "sign_in", "url_reference", "unresolved", "nodes", "shared_identity"}]}`. Responses omit header values and tokens.

| Field | Meaning |
| --- | --- |
| `transport`, `auth` | `stdio` or `http`, with `none`, `headers`, or `oauth` for authentication |
| `url`, `headers` | Only for lendable servers. URL as written, including unexpanded `{env:}` or `{file:}` references, and header names only. |
| `unlendable`, `reason` | `stdio`, `url_unresolved` for an unreadable URL reference, `headers_and_oauth`, `header_values`, or the node refusal code. `reason` explains it. |
| `unresolved` | Headers with unreadable references. The server remains lendable. Requests for the values get `header_unresolved` until resolved. |
| `sign_in` | OAuth status: `signed_in`, `signed_out`, or `refused` |
| `url_reference` | `true` for a URL reference. Sign in only with `caudra mcp auth` on the hub. |
| `nodes` | Assigned nodes, including offline nodes that have yet to receive the server |
| `shared_identity` | `true` when multiple nodes hold the server with hub headers or sign-in. `false` also covers a signed-out hub until it signs in again. It does not imply separate identities. |

Use the [assignment API](#bulk-assignment-api) to assign MCP servers. The hub supplies credentials over the link only to managed nodes with a matching assignment and server definition.

## Hub env and secrets

`Variables` at `/hub/env` shows the [hub's own settings](/docs/serve/node-settings/#node-env-and-secrets), then `Lendable entries` grouped by variable name. For a space's saved secrets, open [`Secrets`](/docs/secrets/#manage-secrets) in the sidebar. [Managed nodes borrow values](/docs/secrets/#secrets-from-the-hub) over the link for 15 minutes at a time while the assignment matches the current entry. The node page shows refusals for unreadable secret files or references.

`Add entry` takes a label unique for that variable name, the name, kind, and value. `Use on this hub` defaults on if the hub uses no other entry of that name.

| Entry | Visibility and editing |
| --- | --- |
| `Variable` | `Reveal` shows a masked literal. The hub reads `{env:}` or `{file:}` references on each loan. Mixed text and references stay masked and `Reveal` refuses them. |
| `Secret` | Write-only. The page shows name, label, and nodes. |
| Hub config | `set` entries and remembered secrets carry their name as label and a config marker. Edit them in the hub's own sections. They do not count toward the 256 other entries the hub can keep. |

Each node holds one entry per name. [Manage nodes…](#managing-nodes-in-bulk) changes assignments.

- `Uses` names an existing entry. Checking that node switches entries in one change. `Review` lists switches separately. If the node switched while the dialog was open, it keeps its new entry and the dialog names it.
- `This hub` replaces the hub's choice and names the previous entry. With none checked, shell commands omit the variable and the config entry reads `Lend only`. All Caudra processes on the machine follow the choice, including the TUI.
- Renaming fails if a holder already has another entry under the new name. Deleting withdraws the entry from all holders after a prompt counts them.

### Keep a chat secret on the hub

`Keep it on the hub` on a managed node's web chat secret card saves a secret on the hub. Only sessions in the [space](/docs/spaces/) `General` offer it, because the hub lends nothing to the others. The node receives it only through a lease, which the tool waits up to 30 seconds for.

| What the node holds under that name | Result |
| --- | --- |
| Nothing | A new `Secret` goes only to that node, unused by the hub. The label defaults to the node name. |
| A hub `Secret` outside its config | `Replace` names the entry and counts other nodes that will receive the value. |
| A `Variable` or hub config entry | The node switches to a new `Secret`. Other holders keep the old entry unchanged. |
| Holders changed since the card loaded | The hub saves nothing. |

### Hub env API

`GET /api/hub-env` lists entries by name with their nodes and the hub's choice, never secret values. Send the read's `ETag` in `If-Match` for writes.

| Route under `/api/hub-env` | Effect |
| --- | --- |
| `POST /entries` | Adds an entry with `lend_to` for nodes and `use_on_hub`. |
| `PATCH /entries/<id>` | Changes an entry. Changing `kind` returns `409` with `kind: "kind_mismatch"`. |
| `DELETE /entries/<id>` | Removes an entry. |
| `POST /reveal` | Returns only a literal variable value. |
| `PUT /hub-uses/<name>` | Sets the hub choice. `{"entry": null}` clears it. |
| `POST /keep` | Takes `{"node", "name", "value", "label", "replace": {"id", "holders"}}`. Include the current entry and all holders in `replace` or omit it when the node holds none. Returns `{"revision", "entry", "digest", "lent"}`. |

`POST /keep` returns `409` with `kind: "holders_changed"`, `held`, and `holders` if `replace` no longer matches. A node refusal returns `409` with `kind: "not_kept"` and outcomes in `lent`.

For [bulk assignments](#bulk-assignment-api), use `{"kind": "variable"}`. Another entry under that name returns `conflict` with the current entry unless the request also removes it. Removal waits until the node receives the replacement. Otherwise removal returns `refused` with `code: "switch_refused"` and the replacement's code in `reason`.

## Hub firewall profiles

The hub keeps firewall profiles and gives each to the machines you choose. `Computers` > `Firewalls` lists them first. If you use spaces, choose `All spaces` to see that tab. [Hub firewall profiles](/docs/computers/#hub-firewall-profiles) describes how to make, assign, and move them. Only managed nodes get hub profiles.

### Hub firewall API

`GET /api/hub-firewall` returns the store's `revision` in the `ETag` and `{"revision", "profiles": [{"profile", "holders"}]}`.

- `profile` has `id`, `name`, `policy`, `presets` when made from presets, `revision`, and `all_nodes`.
- Each holder is `{"node", "assigned", "status", "reported_revision", "reason", "computers", "unreviewed"}`, with `self` for the hub. `status` is `applied`, `failed`, `unreviewed`, `updating`, or `offline`. `unreviewed` means the machine kept the profile's old rules because the new ones let computers nobody reviewed reach more. `unreviewed` lists the IDs of those computers. A holder whose `reported_revision` differs from the profile's is still applying it.

| Route | Effect |
| --- | --- |
| `POST /api/hub-firewall/profiles` | Adds `{"name", "policy"}` or `{"name", "presets": "github@1+development@1"}`, with `all_nodes` optional |
| `PUT /api/hub-firewall/profiles/{id}` | Changes any of `name`, `policy` or `presets`, and `all_nodes` |
| `DELETE /api/hub-firewall/profiles/{id}` | Deletes the profile. Machines keep detached copies |
| `POST /api/hub-firewall/import` | Moves a node's own profile `{"node", "profile", "revision"}` to the hub, renamed when `name` is given, and gives it back to that node |

`PUT` and `DELETE` need the `ETag` in `If-Match` and return `412` with `kind: "stale_revision"` when the profiles changed since. Refusals carry `kind`: `invalid_body`, `invalid_name`, `invalid_policy`, `name_taken` with the ID of the profile that has the name, `too_many` past 128 profiles, `not_local` when the import names no local profile at that revision, or `node_reply`. To give a profile to named nodes, send `{"kind": "firewall_profile", "id"}` through the [bulk assignment API](#bulk-assignment-api).

## Managing nodes in bulk

`Manage nodes…` assigns one resource to many nodes in one save. Open it on `Providers` for accounts or models, `MCP servers`, `Variables`, or the [hub library](/docs/serve/hub-library/).

1. Check nodes to add and clear nodes to remove. The dialog lists paired nodes with online and assignment status. Typing filters nodes but keeps `This hub` first.
2. Choose `Review` to see additions, removals, and hub changes. Offline nodes receive changes on reconnect. The review warns before sharing a Claude subscription, Copilot account, or authenticated MCP server across nodes. Anthropic limits Pro and Max subscriptions to official clients.
3. Choose `Save`. The hub applies its own change first, saves node changes together, then notifies linked nodes without waiting for them.

`Select all` checks every adjustable listed node and `This hub`, or clears them when all are checked. Clearing every row stops use everywhere.

| `This hub` choice | Review and result |
| --- | --- |
| MCP server | `Turn on for this hub` or `Turn off for this hub`, then `Turned on` or `Turned off`. |
| Provider account | `Use on this hub` becomes `Used on this hub`. Clearing it sets `Lend only`, available for accounts saved by `caudra auth login`. For an ineligible account only `This hub` can change. |
| Model | The hub uses one model of each kind, so checking replaces the model in use and clearing turns that kind off. The review names which. Results show `Used on this hub` or, for example, `Embeddings off on this hub`. |

Assignment limits:

- Existing assignments can always be removed. Unmanaged nodes and nodes that refused the provider, model, or MCP server stay unchecked for new assignments. The row explains why.
- For a resource the hub cannot lend, such as a command server, the dialog explains why and lists only current holders for removal.

### Bulk assignment results

Each node in `Manage nodes…` reports `Assigned`, `Already had it`, `Removed`, `Did not have it`, or `Refused` with a reason.

- When refusals occur, `Refused only` filters the list. `Retry refused` resends just those changes and keeps other results.
- If node changes fail after `This hub` saves, the review shows the hub result. `Save` retries only node changes.
- If another browser changed assignments or the hub's `mcp.toml`, the conflicting change fails. The dialog rereads current values, names affected nodes or `This hub`, and retains only intended changes still needed.
- `Assigned without its key` links to the node's `Models` tab to lend the key. A repeat assignment keeps the model keyless.
- A button such as `Use judge on 2 nodes where decision models are off` counts online recipients without an active model of that kind. It waits for each node to list the model before activating it. Results link to `Models` and show activation, a refusal reason, an offline node, or a model not yet listed.

### Bulk assignment API

`GET /api/hub-assignments` returns `revision` in the `ETag` and lists every paired node as `{"revision", "nodes": [{"node", "label", "managed", "provider_accounts", "endpoints", "mcp", "refused", "refused_endpoints", "refused_mcp"}]}`.

- `provider_accounts` and `endpoints` use the [account](#node-provider-account-api) and [model](#hub-models-api) assignment formats.
- `mcp` lists `{"name", "keyless"}` per assignment. `refused_mcp` lists `{"name", "code"}` for the latest refusals.

`POST` takes `{"changes": [{"resource": {"kind": "provider_account", "provider": "anthropic", "provider_account": "work", "keyless": false}, "add": [{"node": "<id>"}], "remove": [{"node": "<id>"}]}]}`. Send `If-Match` as for [provider accounts](#node-provider-account-api). For models use `{"kind": "endpoint", "class", "name", "keyless"}` and for MCP use `{"kind": "mcp", "name", "keyless"}`.

The hub saves changes together at the requested revision or saves none if it changed. `200` confirms the hub save, not delivery. A save without changes keeps the revision. Removal alone works even with an invalid `providers.toml`.

| Request limit | Rule |
| --- | --- |
| Changes | 1 to 64, at most 4,096 nodes across changes |
| Duplicates | Each resource appears once per request and each node once per change. A model with and without a key counts as one resource. |
| Length | Up to 128 bytes each for node ID, provider, model name, or MCP server name |

Violations return `400` with `kind: "invalid_body"` and an `error` naming the limit. Success returns the updated list with `results`, one `{"resource", "node", "outcome", "keyless"}` per named node.

- `outcome` is `assigned`, `already_assigned`, `removed`, `not_assigned`, or `refused`. The last two omit `keyless`. Otherwise `keyless` describes the actual current or removed assignment, even if the request differs. Adding an assigned model preserves its key status. Removal covers either status.
- Refusals give a `code`: `unknown_node`, `not_managing`, `unknown_provider_account`, `unknown_endpoint`, `unknown_mcp_server` for missing servers or mismatched `keyless`, `not_leasable` with `unlendable` in `reason`, `too_many_provider_accounts` including over 8 MCP servers per node, or `node_refused` with the node code in `reason`.
- The hub logs additions and removals at `info` with the requesting browser or command line, node, and account, model, or MCP server name. Logs omit keys and addresses.

## Applying a setting to many nodes

Settings and account strategies belong to each node. A bulk change applies once to online nodes. Nothing queues for later.

| Starting point | What to copy |
| --- | --- |
| `Nodes` | Check machines, choose `Apply settings…` or `Apply account strategy…` in the bottom bar, and select the source machine. Select any number of keys grouped by `Settings` section, or strategies, switch thresholds, and quota windows for any number of providers. A group checkbox toggles visible matches. Unavailable keys stay unchecked with a reason. |
| `Settings` | The share button beside a key copies its global `caudra.toml` value. An unset source removes the key on recipients so their defaults apply. Secrets, locked keys, and `{env:…}` or `{file:…}` references never copy, because a reference can mean something else on each node. A key with a reference says so beside its control. |
| `Providers` | `Apply to other nodes…` on a provider card copies how Auto chooses, both thresholds, and their windows. Each node keeps its pins and account order because account names are local. |

Long lists show 50 nodes per page. `Select all` on `Nodes` and in the dialog counts search matches and checks them across all pages.

### Review settings before applying

`Review` reads each selected node and compares stored settings, so even an explicit default can count as a different value.

```mermaid
flowchart TD
  Key{Stored value matches target?} -->|Yes| Same[Already set]
  Key -->|No| Edit{Source key saved on this page?}
  Edit -->|Yes| Previous{Matches source before last save?}
  Edit -->|No| Unset{Key unset on node?}
  Previous -->|Yes| Apply[Apply change]
  Unset -->|Yes| Apply
  Previous -->|No| Replace{Replace different values?}
  Unset -->|No| Replace
  Replace -->|Yes| Apply
  Replace -->|No| Keep[Keep node value]
```

- A node that stores the value already is listed under `Already set`. A node with a value of its own keeps it unless you choose `Replace different values`.
- A node takes the change while its file stores what the source stored before your last save of the key on that page. Without such a save, a node takes it only when its file does not set the key.
- For each node, the review lists each key or provider, current and proposed file values, and when changes apply. It shows effective command-line or variable overrides and names a default only when the node reports it in use.
- `Replace different values` applies separately to each key on each node. For strategies, the review compares selected fields with their defaults or, after a save on the source provider card, their values before that save.
- `Not attempted` includes a reason even with replacement on: offline, unmanaged, or incompatible node, locked key, reference, or value the page cannot show. Apply again when the node can accept the change.

### Apply settings and retry failures

`Apply` writes to each node against the revision its review read, through the node's [management routes](/docs/serve/nodes/#manage-a-node). The hub logs writes as on the node page.

| Change | What the node saves |
| --- | --- |
| Settings | All selected keys together. One refusal saves none and names the offending key and reason. Results show when each key applies if times differ. |
| Providers | One at a time, using each saved revision for the next. A failed or partial save stops that node's remaining providers. Partial saves require another review. |

Results group key or provider outcomes by node. Use the buttons above the list to filter by `Saved`, `Already set`, `Skipped`, `Refused` with a reason, `Changed on the node`, `Not attempted`, `Offline` for a lost link, `Failed`, or `Outcome unknown` for a sent change without a reply.

- A change on the node after review blocks the write. The dialog rereads the node. `Review changed nodes` shows current values without items already saved in this run. Nothing saves until you apply again.
- `Retry failed` resends failed or unanswered items against the last successful revision or the reviewed revision if none saved. Changed nodes save nothing and move to `Review changed nodes`.
- Closing the dialog stops unsent writes, including between providers. Sent writes still receive replies.

The browser tab keeps the run's keys or providers and node outcomes without values. The hub keeps no run history. After a reload, `Nodes` shows the run and `Show nodes` lists all items and outcomes. `Not sent` means only earlier writes reached that node. Check nodes marked `Outcome unknown`.
