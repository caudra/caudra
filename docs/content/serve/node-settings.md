---
title: "Node configuration"
description: "Edit a machine's settings, models, providers, MCP servers, env and secrets, and skills from the web UI."
---

Each machine's tabs in the web UI edit the same files as its TUI. See [Nodes](/docs/serve/nodes/) to link and manage a machine.

## Node settings

Open `Settings` > `Manage` > `Server settings` for the server, or a linked node's `Settings` tab for that machine. Both edit the same keys in the machine's global `caudra.toml` as [`/settings`](/docs/configuration/) in its TUI.

Choose one section at a time on the left, or from the menu on narrow screens. If the machine cannot show settings, a notice replaces the form.

| On the page | What it shows or changes |
| --- | --- |
| Table card | Name, `[table]` path, and help button for that part of the [configuration reference](/docs/configuration/) |
| Key | Name, spelling in the file, default, and control for its type. The arrow resets the key to its default. |
| Badge | Source of the current value: `Default`, `Global`, `Environment`, or `Command line`. Point at the badge for details. |
| Icon | The change needs a new session or a restart. |
| `Compare project overrides` | Select a project to see read-only values from its `.caudra/caudra.toml` under each key they override. `Global only` marks keys the project cannot set. |
| `Web search` | Backends and keys, as on the TUI `Web` tab. Secrets never reach the browser. The form shows `{env:NAME}`, `{file:PATH}`, or `Set`. `Replace` accepts a value or reference. `Clear` removes it. |

Edits always change the global file, even with a project selected. Each key reports any environment variable or command-line override. If a variable has an invalid value, the running process ignores it and the form says so.

The bottom bar offers `Discard` and `Save` for unsaved changes.

- `Save` applies all changes together or none. The page lists which processes need a new session or restart. Edits made during the save stay on the page.
- If another browser or the TUI changed the file since the page loaded, the node refuses the save. `Reload` drops your edits, so make them again.

## Node models

`Models` lists the [decision](/docs/providers/#decision-endpoints) and [embedding endpoints](/docs/providers/#embedding-endpoints) in the machine's `providers.toml`, the same endpoints `/login` and `caudra decisions` change. If the machine cannot list models, the tab shows a notice.

Each card shows the preset or protocol, model, host, and key status: `Key saved`, `Key from environment`, `Key leased from hub`, `Lease ended`, or `No key`. `From hub` marks [borrowed endpoints](/docs/serve/hub/#hub-models).

`In use` selects an endpoint or `Off` for each kind.

| Selection or state | Effect |
| --- | --- |
| Decision endpoint | All sessions switch immediately, including running and terminal sessions. They keep what the decision engine already flagged. The link under `Decision models` opens `Decisions` for thresholds and features. |
| Embedding endpoint | The next [`embeddings` call](/docs/code/#embeddings) of a session or [app](/docs/apps/#embeddings) uses it. |
| `Off` | A notice offers a button such as `Use judge` for each usable hub endpoint of that kind. |
| `Chosen, off` | The selected endpoint is unavailable. A notice above the list explains why. |

### Add or change a model endpoint

`Add` on the node's `Models` tab opens searchable presets and `Custom endpoint` for other servers. The form asks only for values the preset leaves open, including the model, key, and vector width for embeddings that support it.

| Control | Effect |
| --- | --- |
| Base URL | Required for custom endpoints and local servers such as Ollama. Outside numeric loopback, `http://` requires permission for plain HTTP (`allow_http`). |
| `Get a key` | Opens the service's key page. |
| `Model` | Lists the [models of the endpoint's server](/docs/providers/#listed-endpoint-models) when you open it. Type to filter, or enter a name that is not listed. |
| `Count usage under` | Sets `usage_provider` for spending reports. `Automatic` names the provider the node would choose. |
| `Test` | Tests the unsaved form or a saved card as `caudra decisions test` or `caudra embeddings test` does. Shows latency, vector width for embeddings, or the failure reason. |
| Card menu | Offers `Edit`, `Rename`, `Use this one`, and `Remove`. Removal requires confirmation. |

The node lists references as written in `providers.toml`. These rules protect saved keys:

- The browser sends keys to the node and never gets them back. In `Edit`, leaving the empty key field blank keeps the key. A whole `{env:NAME}` or `{file:PATH}` reference appears as written and the node reads it from `api_key`.
- Changing the address makes `Test` and `Save` require the key again or `This address takes no key`. That choice works at any address, deletes the saved key, and writes `api_key = ""`.
- A URL containing a user name, password, query, or fragment never reaches the browser. The card omits the host and `Edit` asks for the address again.

If the models changed since the form opened, the node refuses the save. `Reload` loads the current endpoint or closes the form if the endpoint is gone. Read-only access hides `Add` and menu actions that change models. Without permission to test, the tab hides `Test`.

### Choose the image model

`Image model` on the node's `Models` tab shows the model the next image uses and why: your selection, [`[images] model`](/docs/configuration/#images), or the first signed-in backend.

`Model to use` searches the known image models and [those your signed-in backends list](/docs/providers/#listed-image-models). A selection applies to the next image in every session, like `Images` in `/model`. `Default` clears it.

To sign in to a backend, run `caudra auth login --image <backend>` on the machine.

### Rename a model endpoint

`Rename` on a node's `Models` tab changes the name of an endpoint the node owns. Borrowed endpoints have no `Rename`.

- Use up to 64 lowercase letters, digits, hyphens, or underscores. Start with a letter or digit. The name must be unique among local and borrowed endpoints of that kind.
- The `providers.toml` table and saved key move together. Active endpoints stay active. On a hub, the dialog counts borrowing nodes and [assignments follow the new name](/docs/serve/hub/#hub-models).
- Usage reports move past spend to the new name. Speed readings keep the old name.

## Node providers

`Providers` lists provider accounts and edits the machine's global [`providers.toml`](/docs/providers/#providers-toml), the file `caudra auth login` and `/providers` write. Providers with accounts come first, with accounts beside the definition controls. The rest appear in groups.

| Group | Providers |
| --- | --- |
| `Custom` | Custom definitions in the file |
| `Built-in` | Every built-in provider, even without a table |
| `From hub` | Read-only [custom providers](/docs/serve/hub/#custom-providers) marked `Defined by` and the managing hub's name |

The machine's [operations](/docs/serve/api/) control access. Without `providers.read`, the tab shows only accounts. Without `providers.write`, definitions open with `View` and the tab omits `Add provider` and `Delete`.

| Action | Result |
| --- | --- |
| `Add provider` | Asks for a slug, display name, protocol, and base URL, then opens the editor for other options. |
| `Delete` | Removes a custom provider's tables. `Also delete saved accounts` signs out of its saved accounts too. For a built-in, remove the keys in its table instead. |
| `Rename` | [Changes a custom provider's slug](/docs/providers/#renaming-a-provider). Model IDs change from `old-slug/model` to `new-slug/model`. Old IDs still work. |

Rename rules:

- Save or discard account changes to enable `Rename`. The node refuses to rename providers the managing hub defines or lends accounts for.
- Use lowercase letters and digits in words joined by single hyphens. The dialog rejects another provider's slug. The machine also rejects slugs with saved accounts or history.
- On a hub, the dialog counts borrowing nodes. The rename reaches them too.
- Afterward, the dialog lists manual changes, such as a key variable named after the old slug or a model filter in `caudra.toml`.

### Edit a provider definition

`Edit` on a node's `Providers` tab opens two views of the same provider.

| Tab | Fields |
| --- | --- |
| `Form` | Provider keys, `Purposes`, `Model defaults`, and `Models`. Each `models` row has `Edit`. Empty fields show the value they inherit, such as a model default. `Reasoning options` accepts `Inherit`, `Takes none`, or a list of `Toggle`, `Effort levels`, and `Token budget` options. |
| `Edit as TOML` | Provider tables as written, including comments. Also accepts `plan`, `overrides`, and `enable_free_models`. |

For a built-in, the form shows only [supported fields](/docs/providers/#provider-fields): `display_name`, `base_url`, `api_key`, `default_model`, `purposes`, and the `context_window` and `max_output_tokens` fields in `model_defaults` and `models`. The machine rejects new or changed values for ignored keys such as `protocol` or a price. Existing values stay with a warning.

Both tabs keep comments, layout, `accounts`, and `switching`. TOML edits cannot set the last two. Use the [provider card](/docs/accounts/#in-the-web-ui) for those.

| When | What happens |
| --- | --- |
| You edit a field | `Save` and `Revert` become available at the bottom. Closing or switching tabs asks before discarding edits. |
| Providers changed since you opened the editor | The machine saves nothing. `Reload` keeps form edits or the TOML draft and warns if the saved TOML changed. |
| A table fails to load | It opens in `Edit as TOML` with the error above it. Fix the table before changing any other provider. |
| No provider reads a key | The editor warns about the key. |
| A local slug matches a borrowed provider | The editor warns that the node ignores both the hub definition and its accounts. |

The hub also lists its [custom providers](/docs/serve/hub/#custom-providers) on its `Providers` page. It lends model defaults, purposes, and per-model options without the key. Definitions that read a variable or file anywhere stay on the hub. Older nodes that cannot read the full definition refuse it, so update the hub and nodes together.

- The hub refuses edits that borrowers would reject or that would make a node's assignments too large for one link message.
- If a manual `providers.toml` edit causes that problem, the provider lists it and the hub withholds the provider until fixed. If the combined assignments grow too large, the hub withholds the largest providers and keeps the link open.

### Provider keys and base URLs

Changing a provider's scheme, host, or port changes its origin. The editor requires approval before sending a saved provider account or environment key to the new origin.

```mermaid
flowchart TD
  Origin{Origin changed?} -->|No, only the path| Keep[Keep keys]
  Origin -->|Yes| Written{Nonempty key in file?}
  Written -->|Yes| Replace[Replace or remove it]
  Written -->|No| Other{Saved account or environment key in use?}
  Replace --> Other
  Other -->|Yes| Allow[Allow use at new origin]
  Other -->|No| Ready[No approval needed]
```

The provider editor never returns a saved key to the browser. It refuses to save a new origin while the old written key remains. With `api_key = ""` and no saved account, the provider needs no approval.

| Field or action | Result |
| --- | --- |
| `API key` | Blank keeps the saved key. Enter plain text or a whole `{env:NAME}` or `{file:PATH}` reference. Both tabs show whole references as written. |
| `Remove` | Deletes the key on save. The provider reads its default variable again, such as `<SLUG>_API_KEY`. |
| `Send no key` | Writes `api_key = ""`. |
| `api_key = "<hidden>"` | Keeps the written key in `Edit as TOML`. The machine rejects `"<hidden>"` for any other field. |

## Node MCP servers

`MCP` groups servers by where the node gets them.

| Group | Servers and controls |
| --- | --- |
| `This node's servers` | Global `mcp.toml`. `Add server` opens the form. Each card has an on/off switch, session status such as `Connected in 2 sessions`, and a [menu to edit, reconnect, sign in or out, or remove](/docs/mcp/#manage-servers-from-the-web). Older nodes without editing support show an update notice instead of controls. |
| `From the hub` | Locked [borrowed servers](/docs/serve/hub/#hub-mcp-servers) marked `From hub` and reasons for refusals. URLs read from variables or files show `Address hidden by the hub`. |
| `Project servers` | Each listed project's `.caudra/mcp.toml` and trust decisions. Only the node changes them. |

A global stdio server runs as the node's user in every session on its own files, without review, even when the managing hub added it. Link with `--no-manage` to prevent a hub from running commands.

`Edit` and the [routes under `/api/n/<node>/manage/mcp`](/docs/serve/node-api/#node-management) change the same global file as `/mcp` and `caudra mcp`. Saves preserve comments and layout. Server sessions apply changes immediately. Terminal sessions treat them like any file edit.

| Field | Display and save rules |
| --- | --- |
| Environment variables, headers, client secrets | Only names and existing `{env:}` or `{file:}` references or set status appear. Responses and logs omit values. `Edit` leaves saved values blank. Blank keeps a value only until the command or URL changes. Then re-enter or remove each value. |
| Command | Shows the program file name, flags, and plain paths. `…` hides other arguments. Send `null` to keep the command. |
| URL | Redacted as in `/mcp`. Web edits require `http` or `https`, a host, and no user name, password, query, or fragment. Outside numeric loopback, HTTP needs `Allow plain HTTP` (`allow_http`), even for a retained `{env:}` URL that resolves there. |
| References | The hub can keep existing references but cannot add references to the node's files or environment. |
| `enabled`, `timeout` | Omit either field to keep its value. |

If servers changed since the form opened, the node saves nothing and offers `Reload`.

Sign-in works as on a [headless machine](/docs/mcp/#headless-machines). Open the URL the node returns and finish with the browser's final address.

- Only the latest sign-in saves tokens on the node, and only if the URL and client still match.
- Sign-in passes the URL to the authorization server. For URLs with a user name, password, or query, web sign-in is unavailable. Run `caudra mcp auth` on the node.
- If removal left tokens behind, `Retry sign-out cleanup` removes them unless a server with that name is back in `mcp.toml`.

## Node env and secrets

On a linked machine, open `Variables and secrets` to edit what shell commands receive, as [`/env`](/docs/cli/#forwarding-more-variables) does. On the hub, open `Settings` > `Manage` > `Variables` for variables and [`Secrets`](/docs/secrets/#manage-secrets) in the sidebar for secrets.

| Section | Contents and actions |
| --- | --- |
| `Lent by the hub` | Read-only [borrowed entries](/docs/secrets/#secrets-from-the-hub) with label, kind, and status. `Active` reaches commands. `Overridden` means the node's own value wins. `Unavailable` means the link is down. `Refused` includes the reason. |
| `From the lending list` | On the server's own `Variables` tab under `Nodes`, this replaces `Lent by the hub`. For each [variable name](/docs/serve/hub/#hub-env-and-secrets), choose the entry for server shell commands or `None`, as in `Manage nodes…` under `This hub`. |
| `Variables` | `[agent.shell_env]` entries under `set`. `Add variable`, `Edit`, and `Delete` change them. References appear as `{env:}` or `{file:}`. Literal values stay masked until `Reveal`. |
| `Secrets` | Remembered and per-session secrets by name, scope, and time left. If you use [spaces](/docs/secrets/#secrets-and-spaces), the list includes every space and names each secret's space. Each secret offers `Replace`, `Renew 24 h`, `Move to all sessions`, and `Delete` as applicable. `Move to all sessions` covers sessions in the same space. `Add secret` saves one in the chosen space. |
| `Forwarded from this machine` | `pass` patterns and node environment variables by name, each with a switch to forward it. |

The node returns only literal `set` values on request and audits each reveal by name. Writes require the read's `ETag` in `If-Match`.

| Route under `/api/n/<node>/manage/env` | Methods |
| --- | --- |
| Base route | `GET`, `PATCH` |
| `/reveal` | `POST` |
| `/secrets` | `POST`, `DELETE` |
| `/secrets/move`, `/secrets/renew` | `POST` |

`POST /secrets` saves `{"name": "…", "value": "…", "scope": …}`. The `scope` says which sessions receive the secret:

| `scope` | Sessions |
| --- | --- |
| `"remembered"` | All sessions of the [space](/docs/spaces/) `General` |
| `{"space": "<id>"}` | All sessions of the space with that ID. A space the node does not know gets `404 Not Found` with the `kind` `unknown_space` |
| `{"session": "<id>"}` | That session and its subagents. This only replaces a secret that the session already has |

## Node skills and prompts

`Skills & prompts` at `/nodes/<id>/library` groups [skills](/docs/skills/), [system prompt profiles](/docs/system-prompts/), and [custom commands](/docs/commands/#custom-commands) under `This node's own`, `From the hub`, and `Builtin`. A node with only `library.read` among its library [operations](/docs/serve/api/) shows a read-only tab. Changes require `library.write`.

| Mark or group | Meaning |
| --- | --- |
| `Not loaded` | Sessions skip or refuse the entry. |
| `Linked` | The entry is or contains a symbolic link. Only the node changes it. |
| `From the hub` | Read-only copy. `View on hub` opens it in the [hub library](/docs/serve/hub-library/). |

`New` and `Edit` open the editor. `Delete` removes the entry from disk. Every Caudra process on the node [applies changes immediately](/docs/configuration/#hot-reload).

| Kind | Contents | Limit |
| --- | --- | --- |
| Skill | Folder with `SKILL.md` and optional files. Add, rename, delete, upload, download, or mark files executable. | 256 files, 8 MiB total |
| Profile | One Markdown file. The node rejects invalid profiles with the load error. | 64 KiB |
| Command | One Markdown file | 256 KiB |

The node saves where sessions read, such as `~/.config/caudra/skills/` or `~/.claude/skills/`. If no skill directory exists, the page asks before creating `~/.config/caudra/skills/` for the first skill. The node then stops reading [compatibility directories](/docs/skills/#where-skills-live) under `.claude`, `.opencode`, and `.agents`.

| Action | Result |
| --- | --- |
| `Copy to nodes…` | Copies a local entry to other managed nodes as their own. Review shows replacements by name and first skill directories before copying. Each node reports `Created`, `Replaced`, `Failed`, or `Skipped` with a reason such as an offline node. |
| `Add to hub library` | Copies an entry under a name you choose. The node keeps its own. |
| `Upload…` | [Imports files, a folder, or a `.zip`](/docs/serve/hub-library/#import-and-upload) as local or hub entries when the hub can edit the node. |
| `Add all to hub library…` | Preselects the node and all its own entries in the import wizard. The hub omits this button because its library already lists its entries. |

### Node library API

`GET /api/n/<node>/manage/library` lists each kind by `own`, `hub`, and `builtin`, with its save directory. Individual entries use `.../library/<kind>/<name>` with `skills`, `profiles`, or `commands` as `<kind>`.

| Method | Request or result |
| --- | --- |
| `GET` | Returns each file's content, in base64 for binary files. |
| `PUT` | Takes `{"files": [{"path", "content", "binary", "executable"}], "rename"}`. Create with `If-None-Match: *`. Replace or rename with the revision from the read in `If-Match`. |
| `DELETE` | Requires the read revision in `If-Match`. |

The response identifies errors by status and `kind`.

| Status | `kind` | Cause |
| --- | --- | --- |
| `409` | `"symlink"` | A write or delete would follow a symbolic link at the directory or between it and the config or home directory. |
| `409` | `"hub_entry"` | Write to a hub copy |
| `409` | `"exists"` | Name already in use |
| `422` | `"invalid_profile"` | Profile fails to load |
| `422` | `"invalid_entry"` | Front matter `name` differs from the entry name |
| `413` | `"too_large"` | Entry exceeds [its limits](#node-skills-and-prompts) |
