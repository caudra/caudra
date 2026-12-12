---
title: "Credentials"
description: "Name your subscriptions and API keys, borrow credentials from a hub, and choose which credential a conversation uses."
---

A credential is a named entry Caudra uses to send requests to a provider. It can be a subscription sign-in, a saved API key, a key from the environment, or a credential your hub lends you. For example, `personal` and `work` can name two subscriptions at the same provider.

A conversation uses one credential at a time. Pin one by name, or leave the provider on Auto so Caudra can switch when quota runs low. The status bar shows the credential and the transcript records switches once a provider has two or more credentials.

## Add a credential

```bash
caudra auth login anthropic                       # a first Claude subscription
caudra auth login anthropic --name work           # a second one
caudra auth login anthropic --method api-key --name api
caudra auth status
```

Signing in again with the same provider identity or API key refreshes the existing credential. Otherwise, Caudra adds one.

Caudra suggests the part of your email address before `@`, or your organization name. Without either, it uses `default`, then `credential-2`, `credential-3`, and so on. `--name` sets the name. If that name exists, the new sign-in replaces the old one. Without `--name`, a new login fills the first entry that [`providers.toml`](#configuration) lists as signed out, if there is one.

Claude subscription sign-in is experimental. Anthropic's terms limit Pro and Max subscriptions to official clients. See [Anthropic](/docs/providers/#anthropic).

When a provider already has credentials, `caudra auth login` in a terminal and `/login` in the TUI ask whether to add one or update an existing one. The terminal asks you to confirm the name for a new credential.

Caudra renews the OAuth token of every signed-in subscription in the background every five minutes, not only the one serving requests. Processes share one renewal through a lock on each credential, so a rotated refresh token is never used twice.

`caudra auth status` lists every provider with its selection and strategy, then each credential with its kind, the email or plan its provider reports, the quota left in each window, and whether it is blocked or signed out. `--refresh` asks each subscription for its quota first.

Caudra saves each sign-in in `auth/credentials/<provider>/<name>.json` under the state directory. Only you can read it. On first start after an upgrade, Caudra moves `auth/accounts/` to `auth/credentials/` and keeps the names. An older build will no longer see the moved credentials. If both directories already exist, Caudra logs a warning, leaves them in place, and reads only the new one. Sign-ins from before Caudra supported names become `default`. Secrets for MCP, decision endpoints, [embedding endpoints](/docs/providers/#embedding-endpoints), and [image backends](/docs/providers/#image-endpoints) stay where they are.

### Keys from the environment

A provider's key variable, such as `ANTHROPIC_API_KEY`, supplies a credential named `env`. Separate several keys with commas to get `env-1`, `env-2`, and so on. Auto can choose those credentials too. Caudra tries a key saved with `caudra auth login` before the environment key.

To give a variable's key a name of its own, list it with `api_key_env`:

```toml
[[anthropic.credentials]]
name = "ci"
api_key_env = "ANTHROPIC_API_KEY"
```

An entry that reads the variable replaces the `env` credential.

### Rename and sign out

```bash
caudra auth rename anthropic default personal
caudra auth logout anthropic work
caudra auth logout anthropic --all
```

Sessions using a renamed credential stay on it and keep its prompt cache, including sessions in other Caudra windows.

`logout` deletes the credential and its quota readings. An entry in `providers.toml` stays, listed as signed out, so the next login fills it. The name can be left out when the provider has one signed-in credential. Signing out of the pinned credential turns Auto back on. To remove a credential read from the environment, unset its variable.

## Choose the credential

Use `caudra auth use` to save a choice for all sessions that use a provider:

```bash
caudra auth use anthropic work     # every conversation uses work
caudra auth use anthropic auto     # let Caudra choose
```

A provider with no saved selection is on Auto. A pinned credential is used whatever its quota. When it runs out, the TUI asks what to do, as [In the TUI](#in-the-tui) describes, and `--print` and SDK runs wait for it to refill.

For one run, pass `--credential anthropic:work` to pin `work`, or `--credential anthropic:auto` to use Auto. Repeat the flag for other providers. `CAUDRA_CREDENTIAL` accepts the same values separated by commas. The flag takes precedence for each provider it names. Both work in the TUI, `--print`, SDK mode, and `caudra acp`. Neither changes your saved selection.

## How Auto switches

Providers cache prompts per credential. After a switch, the first request sends the whole prompt again at the full input price. Auto prefers to switch when the cache is cold.

A conversation starts with a cold cache. Compaction, a clear, a model change, or an idle period longer than the provider's cache lifetime makes it cold again. Caudra assumes one hour if the provider publishes no lifetime.

Each credential has a reading of the quota left in each of its windows, such as the 5-hour and weekly windows of a Claude or ChatGPT subscription. A window that applies to other models only, such as a weekly Opus limit while you use Sonnet, does not count. The lowest window decides the credential's state:

| State | Quota left | What Auto does |
|---|---|---|
| Healthy | `prefer_below` or more | Keeps the conversation on it |
| Low | Less than `prefer_below`, `switch_below` or more | Moves the conversation at its next cold point, when a Healthy credential exists |
| Spent | Less than `switch_below` | Moves the conversation at its next request, even with a warm cache |

`prefer_below` is 20 and `switch_below` is 5 unless [`[<provider>.switching]`](/docs/providers/#credentials) sets them. A conversation also moves at its next request when the provider refuses the credential with a rate limit longer than 30 seconds, when its sign-in fails, or when it cannot serve the model. A shorter rate limit waits on the same credential, which keeps the cache. When every credential is Spent and no [key may take over](#pay-per-token-keys), the conversation stays where it is and waits.

A subagent starts on its parent's credential while that credential is Healthy, so it reuses the prompt the parent already cached. Requests outside a conversation, such as titles, use the credential a new conversation would get.

### Strategies

`drain`, the default, uses the quota that would expire soonest. For each credential it compares the time when *all* its windows will have refilled. For Claude or ChatGPT, that is the weekly reset. After a reset, conversations move at their next cold point to the credential due to reset next. Credentials without a reset time come last. Priority order breaks ties. With the default thresholds, a switch to a Healthy credential can leave up to 20% unused on the old one. See [Drain completely](#drain-completely) to use the rest.

`ordered` uses the first usable credential in priority order: the order of the `providers.toml` entries, then credentials that no entry lists, oldest first, then the provider key and the environment key. Once the first credential's quota resets, conversations go back to it at their next cold point.

`paced` compares the percentage of each window that has elapsed with the percentage of quota used. It prefers the credential with the most quota to spare relative to its schedule, using each credential's tightest window. At a cold point, another credential must lead by at least 10 percentage points to justify a switch. Ties go to the earlier reset, then to priority order.

### Drain completely

To use each credential until the provider refuses it, set `switch_below` to 0 and `prefer_below` to 1, with `t` in `/credentials` or in `providers.toml`:

```toml
[anthropic.switching]
strategy = "drain"
switch_below = 0
prefer_below = 1
```

Quota alone then never moves a conversation while its prompt cache is warm. It moves when the provider refuses the credential, such as with a rate limit, and Caudra retries the request on another credential. This has two costs:

- Each credential runs out in the middle of a conversation, so every switch rebuilds the prompt cache on the next credential.
- A Claude account with extra usage turned on may start paid overage at 100% instead of refusing. Caudra does not count the extra-usage window and has not verified what the provider does at that point.

### Pay-per-token keys

Auto keeps subscription conversations on subscriptions. It moves one onto an API key only when the key's entry sets `fallback = true` and every subscription is Spent. A conversation on a key goes back to a subscription at its next cold point. A pinned key is used whatever `fallback` says.

### Quota readings

Claude and ChatGPT subscriptions report their quota with every response, so the readings stay current without extra requests. Other providers have a reading when they report usage, as `/usage` shows it. A ChatGPT subscription also reports its credit balance, which `/usage` shows on a line of its own, marked `in use` while the plan's limits are reached and requests spend credits. Auto never counts credits, so a subscription whose windows are used up stays Spent. When a reading is older than 10 minutes, Caudra asks for a new one in the background, and no request waits for it. A credential without a reading counts as Healthy. Running Caudra processes share readings and rate limits, so a second process skips a credential the first found spent.

## Across providers

When every subscription of one provider runs out, Auto can move the conversation to a subscription of another provider. The model changes with it. Moving is off until the global `providers.toml` lists the providers to move across, first to last:

```toml
[switching]
providers = ["anthropic", "openai"]
```

The list needs two or more providers. A conversation moves only while its provider is on Auto. Auto never moves a conversation off a pinned provider, and never moves one onto or off a provider the list leaves out. Only subscriptions take a moved conversation, never API keys.

A conversation leaves its provider at its next request when every subscription there is Spent, refused, or rate limited for longer than 30 seconds. At a cold point, it also leaves when none of them is Healthy. It goes to the first provider in the list with a Healthy subscription, else the first with a Low one. When no provider has room, it stays and waits as before.

On the new provider, the conversation takes the first of your [favorite models](/docs/providers/#model-jobs) there in the same [size lane](/docs/providers/#supply-metadata) as the model you chose, such as a flagship for a flagship. Without one, it takes that provider's default for the lane. A provider whose subscriptions cannot serve that model is skipped.

At each cold point, a moved conversation goes back to the model you chose once that provider has a Healthy subscription again, or to a provider earlier in the list. A run moves at most twice, so two providers that both run out do not trade a conversation back and forth.

Every move rebuilds the prompt cache on the new provider. The transcript records the move with its cause and cost:

```text
Switched to OpenAI gpt-6-astra: every Anthropic subscription is spent (5h 97% used). Prompt cache rebuilds (~84K tokens).
```

In the TUI, a move changes the model of every session, as choosing a model does, and choosing a model yourself ends the move. `--print` reports a move on stderr, and SDK mode as a `system` event with the subtype `model_rerouted`.

## Credentials from a hub

A node can borrow credentials from the [`caudra serve` hub](/docs/serve/#hub-credentials) that manages it (experimental). Sign in once on the hub's **Credentials** page at `/hub/credentials`. Open the node's **Credentials** tab at `/nodes/<node>/credentials` and choose what it may borrow. The node appends `(hub)` to each borrowed name, such as `work (hub)`. Auto can choose these alongside local credentials.

For GitHub Copilot, the hub lends only tokens from its own GitHub sign-in. It trusts the token source recorded in the saved file on the hub.

A credential of a hub's [custom provider](/docs/serve/#custom-providers) brings the provider's definition with it, model settings included. To edit the providers of the hub or a node in the browser, open that machine's [Providers](/docs/serve/#node-providers) tab.

Borrowed tokens and keys stay in the node's memory. The node drops them when the link closes and asks again when it reconnects. Only the hub renews a subscription, so its refresh token stays there. While the hub is unreachable, `/credentials` and `caudra auth status` show `hub unreachable` and Auto uses local credentials.

### Lend only

To reserve a saved credential for nodes, open **Manage nodes…** on the hub's **Credentials** page and clear **This hub**, or clear **Use on this hub** on the credential in the hub's own **Credentials** tab under **Nodes**. You can also set `lend_only = true` in the hub's `providers.toml`. The hub still stores the credential, renews its token, reads its quota, and lends it to the assigned nodes.

On the hub, Auto, **Next new session**, image generation, and model discovery skip lend-only credentials. A conversation using one switches on its next request. You cannot pin a lend-only credential. Before making a pinned credential lend only, choose another credential or Auto. If every credential for a provider is lend only, sessions using that provider on the hub stop with an error.

Only a credential that `caudra auth login` saved can be lend only. `/credentials` and `caudra auth status` mark it `lend only`, but neither can change it.

## In the TUI

Open `/credentials` or press `Ctrl+X i`. The list starts with the current model's provider and shows the remaining quota and reset time for each window. Opening it refreshes subscription readings more than a minute old. The list updates as readings arrive.

| Key | Action |
|---|---|
| `Enter` | Pin the selected credential. On a signed-out credential, sign in again |
| `a` | Turn on Auto |
| `n` | Add a credential |
| `r` | Rename the credential |
| `d` | Sign out of the credential and remove its `providers.toml` entry. Press it twice |
| `Ctrl+↑` / `Ctrl+↓` | Move the credential in the priority order |
| `s` | Cycle through `drain`, `ordered`, and `paced` |
| `t` | Edit `switch_below` and `prefer_below`, typed as two numbers such as `5 20` |
| `o` | Add the credential's provider to the [order across providers](#across-providers), or drop it |
| `Alt+↑` / `Alt+↓` | Move the credential's provider in the order across providers |
| `Ctrl+R` | Ask each credential for a new quota reading |

Each key acts on the provider of the selected credential. The first `o` on another provider's credential lists the current model's provider first and that provider second. The footer lists these keys. Click one to press it, or rest the pointer on it to see what it does.

The orders and the strategy are saved to `providers.toml`, which keeps its comments. Moving a credential adds entries for the saved credentials the file does not list yet.

With two or more credentials, the status bar shows the credential the conversation uses and the quota it has left in its tightest window, as `[auto·personal 41% wk]`, beside the spend. `auto·` means Auto is selected, and a short name such as `5h` or `wk` names the window. A narrow terminal shortens the chip to the quota alone, as `[41% wk]`, and drops it before the spend. The chip takes the warning color below `prefer_below` and the error color below `switch_below`. Click it to open `/credentials`.

Every switch adds a row to the transcript with its cause and its cost:

```text
Switched Anthropic credential personal → work: personal weekly 96% used. Prompt cache rebuilds (~84K tokens).
```

When the pinned credential is spent, or every credential is spent on Auto, a card asks what to do:

- Switch to one of up to three other subscriptions, each shown with the quota it has left.
- Switch and turn on Auto, when a credential was pinned.
- Use an API key for this run only, whether or not it sets `fallback`.
- Wait until the credential's quota resets, at the time the provider reported.
- Choose another credential from the full list.
- Use another model, which opens the model list for the chat that waits. See [Switch models while work runs](/docs/commands/#switch-models-while-work-runs).

`Esc` puts the card away, and the request keeps waiting until the credential's quota resets.

`/usage` lists every credential of the provider with its quota, the current one first. Press `g` for lifetime spend, which has a **Per credential** section.

## In the web UI

A machine's **Credentials** tab under **Nodes** in [`caudra serve`](/docs/serve/#nodes-in-the-web-ui) shows a card for each provider, on this server or on a node it [manages](/docs/serve/#manage-a-node). The card makes the same changes as `/credentials` in the TUI:

- Under **Selection**, choose **Auto**, or choose **Pinned** and pick a credential. You can pin a signed-in credential or one the hub currently lends.
- **How Auto chooses** sets the strategy. **Use the quota that resets soonest first** is `drain`, **Keep to my order** is `ordered`, and **Spread use evenly** is `paced`.
- **When a conversation moves** sets `prefer_below` and `switch_below` in percent left, with the two handles of the slider or the two fields. Each quota bar marks both, and the marks move as you change them.
- **Order** moves a credential when you drag its handle. From the keyboard, focus the handle, press `Space`, move the credential with the arrow keys, and press `Space` again. `Esc` puts it back. Credentials from a hub and keys with no `providers.toml` entry stay below the others, as the TUI lists them. A [lend only](#lend-only) credential keeps its place, greyed, with a note that Auto skips it.
- A switch on each saved API key sets its `fallback`.

**Next new session** shows which credential Auto would choose now and whether a new session would wait for quota. It ignores limits specific to a single model. With two or more providers, **Across providers** sets the [provider order](#across-providers) for new sessions. Running sessions keep their original provider order.

Save your changes together in the bar at the bottom of the page. It counts unsaved changes and blocks edits while saving. If credentials changed elsewhere, the page stops the save, lists the providers it already saved, and offers **Reload**.

Other changes apply at once. If `--credential` or `CAUDRA_CREDENTIAL` overrides the selection for the server process, the card shows both the override and the saved selection. Other processes without an override use the saved selection. The server uses it when you restart without the override.

## Configuration

Credentials and switching live in the global `providers.toml`, next to the provider's other settings:

```toml
[anthropic.switching]
strategy = "paced"
switch_below = 5
prefer_below = 25
windows = ["5h", "weekly"]

[[anthropic.credentials]]
name = "personal"

[[anthropic.credentials]]
name = "work"

[[anthropic.credentials]]
name = "api"
fallback = true
```

The entries set priority order and options such as `fallback`. Credentials saved with `caudra auth login` need no entry. Unlisted credentials come after the ones in the file. If you copy the file to another machine, an entry with no matching sign-in there shows as signed out. A table such as `[anthropic]` that holds only `credentials` and `switching` leaves the rest of the built-in provider unchanged.

Caudra upgrades the global `providers.toml` to format v4 automatically. It reads older project files in the new format without writing them. Run `caudra config migrate --project` to update a project file on disk.

[Credentials in providers.toml](/docs/providers/#credentials) lists every key with its default and range.
