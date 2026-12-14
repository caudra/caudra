---
title: "Provider accounts"
description: "Sign in to one provider with several subscriptions and API keys, borrow accounts from a hub, and choose which account a conversation uses."
---

A provider account is a named entry Caudra uses to send requests to a provider: a subscription sign-in, an API key that `caudra auth login` saved, a key read from an environment variable, or an account your hub lends you. A provider can have several, each with a name such as `personal` or `work`.

A conversation uses one account at a time. Pin one by name, or leave the provider on Auto so Caudra can switch before an account runs out. The status bar shows the account and the transcript records switches once a provider has two or more accounts.

## Add an account

```bash
caudra auth login anthropic                       # a first Claude subscription
caudra auth login anthropic --name work           # a second one
caudra auth login anthropic --method api-key --name api
caudra auth status
```

Each login adds an account. Signing in again as an account Caudra already has refreshes it and adds nothing. Caudra recognizes the account by the identity the provider reports, or by the key itself.

A new account is named after who it signs in as: the part of its email address before the `@`, or its organization. Without either, it is `default`, then `account-2`, `account-3`, and so on. `--name` sets the name, and a name that already exists has its sign-in replaced. A login without `--name` fills the first account that [`providers.toml`](#configuration) lists as signed out.

Anthropic's terms limit Pro and Max subscriptions to official clients. See [Anthropic](/docs/providers/#anthropic).

When a provider already has accounts, `caudra auth login` in a terminal and `/login` in the TUI ask whether to add an account or to sign in again as one of them. The terminal asks you to confirm the name of a new account.

Caudra renews the OAuth token of every signed-in subscription in the background every five minutes, including the ones not serving requests. Processes share one renewal through a lock on each account, so a rotated refresh token is never used twice.

`caudra auth status` lists every provider with its selection and strategy, then each account with its kind, the email or plan its provider reports, the quota left in each window, and whether it is blocked or signed out. `--refresh` asks each subscription for its quota first.

Each sign-in is a file of its own under the state directory, `auth/accounts/<provider>/<name>.json`, readable only by you. Sign-ins from before Caudra supported names become the provider's `default` account. Secrets for MCP, decision endpoints, [embedding endpoints](/docs/providers/#embedding-endpoints), and [image backends](/docs/providers/#image-endpoints) stay where they are.

### Keys from the environment

A provider's key variable, such as `ANTHROPIC_API_KEY`, gives an account named `env`. A variable that holds several keys separated by commas gives `env-1`, `env-2`, and so on, one account per key. The variable is the one that the provider's [`api_key`](/docs/providers/#provider-fields) names when it is one whole `{env:NAME}`. Without that, it is the provider's default variable: a built-in's own, or `<SLUG>_API_KEY` for a custom provider that writes no `api_key`. Any other `api_key`, such as plain text, a `{file:PATH}` reference, or `sk-{env:NAME}`, gives one account named `config`. Auto treats them like any other accounts. A key that `caudra auth login` saved is tried before them, and `api_key = ""` turns off both `config` and `env`.

Caudra reads these variables from its own environment and the global `.env`. A project `.env` never supplies a key.

To give a key a name of its own, list it with `api_key`:

```toml
[[anthropic.accounts]]
name = "ci"
api_key = "{env:ANTHROPIC_API_KEY}"
```

An entry that reads the variable replaces the `env` account. An entry takes only the first key of a variable that holds several.

### Rename and sign out

```bash
caudra auth rename anthropic default personal
caudra auth logout anthropic work
caudra auth logout anthropic --all
```

A renamed account keeps its pin, quota readings, usage, and switch history. Sessions using it stay on it and keep its prompt cache, including sessions in other Caudra windows. A hub lends a renamed account to its nodes under the new name, and each node keeps its lease. On the node, the pin, quota readings, usage, switch history, and sessions using the account move to the new name too. If a rename stops partway, run the same rename again to finish it. Caudra also finishes it the next time it loads the provider's accounts, and before the next rename of any account.

To rename a custom provider rather than one of its accounts, see [Renaming a provider](/docs/providers/#renaming-a-provider). Its accounts move to the new slug with their names, pins, and usage.

`logout` deletes the account's sign-in and its quota readings. An entry in `providers.toml` stays, listed as signed out, so the next login fills it. The name can be left out when the provider has one signed-in account. Signing out of the pinned account turns Auto back on. To remove an account read from the environment, unset its variable.

## Choose the account

Each provider has one selection, saved for every session: `auto`, or one account pinned by name.

```bash
caudra auth use anthropic work     # every conversation uses work
caudra auth use anthropic auto     # let Caudra choose
```

A provider with no saved selection is on Auto. A pinned account is used whatever its quota. When it runs out, the TUI asks what to do, as [In the TUI](#in-the-tui) describes, and `--print` and SDK runs wait for it to refill.

`--account PROVIDER:NAME` or `--account PROVIDER:auto` chooses for one run and saves nothing. Repeat it for more providers. `CAUDRA_ACCOUNT` takes the same values separated by commas, and the flag wins for a provider that both name. Both work in the TUI, `--print`, SDK mode, and `caudra acp`.

## How Auto switches

Providers cache a conversation's prompt per account. The first request on another account sends the whole prompt again at the full input price. Auto therefore keeps a conversation on its account, and prefers to move it when the cache is cold.

A conversation's cache is cold when the conversation starts, after compaction or a clear, after a model change, and after it sat idle longer than the provider keeps a cache. For a provider that publishes no cache lifetime, Caudra assumes one hour. These moments are the conversation's cold points.

Each account has a reading of the quota left in each of its windows, such as the 5-hour and weekly windows of a Claude or ChatGPT subscription. A window that applies to other models only, such as a weekly Opus limit while you use Sonnet, does not count. The lowest window decides the account's state:

| State | Quota left | What Auto does |
|---|---|---|
| Healthy | `prefer_below` or more | Keeps the conversation on it |
| Low | Less than `prefer_below`, `switch_below` or more | Moves the conversation at its next cold point, when a Healthy account exists |
| Spent | Less than `switch_below` | Moves the conversation at its next request, even with a warm cache |

`prefer_below` is 20 and `switch_below` is 5 unless [`[<provider>.switching]`](/docs/providers/#accounts) sets them. A conversation also moves at its next request when the provider refuses the account with a rate limit longer than 30 seconds, when its sign-in fails, or when it cannot serve the model. A shorter rate limit waits on the same account, which keeps the cache. When every account is Spent and no [key may take over](#pay-per-token-keys), the conversation stays where it is and waits.

A subagent starts on its parent's account while that account is Healthy, so it reuses the prompt the parent already cached. Requests outside a conversation, such as titles, use the account a new conversation would get.

### Strategies

`drain`, the default, uses the quota that would expire soonest. For each account it compares the time when *all* its windows will have refilled. For Claude or ChatGPT, that is the weekly reset. After a reset, conversations move at their next cold point to the account due to reset next. Accounts without a reset time come last. Priority order breaks ties. With the default thresholds, a switch to a Healthy account can leave up to 20% unused on the old one. See [Drain completely](#drain-completely) to use the rest.

`ordered` uses the first usable account in priority order: the order of the `providers.toml` entries, then accounts that no entry lists, oldest first, then the provider key and the environment key. Once the first account's quota resets, conversations go back to it at their next cold point.

`paced` compares, in each window, how much time has passed with how much quota is used, and picks the account furthest ahead of its schedule, using each account's tightest window. At a cold point, a conversation moves only to an account at least 10 points further ahead. Between equal accounts, the earlier reset wins, then the order.

### Drain completely

To use each account until the provider refuses it, set `switch_below` to 0 and `prefer_below` to 1, with `t` in `/providers` or in `providers.toml`:

```toml
[anthropic.switching]
strategy = "drain"
switch_below = 0
prefer_below = 1
```

Quota alone then never moves a conversation while its prompt cache is warm. It moves when the provider refuses the account, such as with a rate limit, and Caudra retries the request on another account. This has two costs:

- Each account runs out in the middle of a conversation, so every switch rebuilds the prompt cache on the next account.
- A Claude account with extra usage turned on may start paid overage at 100% instead of refusing. Caudra does not count the extra-usage window and has not verified what the provider does at that point.

### Pay-per-token keys

Auto keeps subscription conversations on subscriptions. It moves one onto an API key only when the key's entry sets `fallback = true` and every subscription is Spent. A conversation on a key goes back to a subscription at its next cold point. A pinned key is used whatever `fallback` says.

### Quota readings

Claude and ChatGPT subscriptions report their quota with every response, so the readings stay current without extra requests. Other providers have a reading when they report usage, as `/usage` shows it. A ChatGPT subscription also reports its credit balance, which `/usage` shows on a line of its own, marked `in use` while the plan's limits are reached and requests spend credits. Auto never counts credits, so a subscription whose windows are used up stays Spent. When a reading is older than 10 minutes, Caudra asks for a new one in the background, and no request waits for it. An account without a reading counts as Healthy. Running Caudra processes share readings and rate limits, so a second process skips an account the first found spent.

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

## Accounts from a hub

A node can borrow provider accounts from the [`caudra serve` hub](/docs/serve/hub/#hub-provider-accounts) that manages it (experimental). Sign in once on the hub's **Providers** page at `/hub/providers`. Open the node's **Providers** tab at `/nodes/<node>/providers` and choose what it may borrow under **Hub accounts**. The node appends `(hub)` to each borrowed name, such as `work (hub)`. Auto can choose these alongside local accounts.

For GitHub Copilot, the hub lends only tokens from its own GitHub sign-in. It trusts the token source recorded in the saved file on the hub.

An account of a hub's [custom provider](/docs/serve/hub/#custom-providers) brings the provider's definition with it, model settings included. To edit the providers of the hub or a node in the browser, open that machine's [Providers](/docs/serve/node-settings/#node-providers) tab under **Nodes**.

Borrowed tokens and keys stay in the node's memory. The node drops them when the link closes and asks again when it reconnects. Only the hub renews a subscription, so its refresh token stays there. While the hub is unreachable, `/providers` and `caudra auth status` show `hub unreachable` and Auto uses local accounts.

### Lend only

To reserve a saved account for nodes, open **Manage nodes…** on the hub's **Providers** page and clear **This hub**, or clear **Use on this hub** on the account in the hub's own **Providers** tab under **Nodes**. You can also set `lend_only = true` in the hub's `providers.toml`. The hub still stores the account, renews its token, reads its quota, and lends it to the assigned nodes.

On the hub, Auto, **Next new session**, image generation, and model discovery skip lend-only accounts. A conversation using one switches on its next request. You cannot pin a lend-only account. Before making a pinned account lend only, choose another account or Auto. If every account of a provider is lend only, sessions using that provider on the hub stop with an error.

Only an account that `caudra auth login` saved can be lend only. `/providers` and `caudra auth status` mark it `lend only`, but neither can change it.

## In the TUI

Open `/providers` or press `Ctrl+X i`. The list shows the accounts of every provider you signed in to, the current model's provider first, with the quota left in each window and when each one resets. Opening it refreshes subscription readings more than a minute old, and the list updates as readings arrive.

| Key | Action |
|---|---|
| `Enter` | Pin the selected account. On a signed-out account, sign in again |
| `a` | Turn on Auto |
| `n` | Add an account |
| `r` | Rename the account |
| `d` | Sign out of the account and remove its `providers.toml` entry. Press it twice |
| `Ctrl+↑` / `Ctrl+↓` | Move the account in the priority order |
| `s` | Cycle through `drain`, `ordered`, and `paced` |
| `t` | Edit `switch_below` and `prefer_below`, typed as two numbers such as `5 20` |
| `o` | Add the account's provider to the [order across providers](#across-providers), or drop it |
| `Alt+↑` / `Alt+↓` | Move the account's provider in the order across providers |
| `Ctrl+R` | Ask each account for a new quota reading |

Each key acts on the provider of the selected account. The first `o` on another provider's account lists the current model's provider first and that provider second. The footer lists these keys. Click one to press it, or rest the pointer on it to see what it does.

The orders and the strategy are saved to `providers.toml`, which keeps its comments. Moving an account adds entries for the saved accounts the file does not list yet.

With two or more accounts, the status bar shows the account the conversation uses and the quota it has left in its tightest window, as `[auto·personal 41% wk]`, beside the spend. `auto·` means Auto is selected, and a short name such as `5h` or `wk` names the window. A narrow terminal shortens the chip to the quota alone, as `[41% wk]`, and drops it before the spend. The chip takes the warning color below `prefer_below` and the error color below `switch_below`. Click it to open `/providers`.

Every switch adds a row to the transcript with its cause and its cost:

```text
Switched Anthropic account personal → work: personal weekly 96% used. Prompt cache rebuilds (~84K tokens).
```

When the pinned account is spent, or every account is spent on Auto, a card asks what to do:

- Switch to one of up to three other subscriptions, each shown with the quota it has left.
- Switch and turn on Auto, when an account was pinned.
- Use an API key for this run only, whether or not it sets `fallback`.
- Wait until the account's quota resets, at the time the provider reported.
- Choose another account from the full list.
- Use another model, which opens the model list for the chat that waits. See [Switch models while work runs](/docs/commands/#switch-models-while-work-runs).

`Esc` puts the card away, and the request keeps waiting until the account's quota resets.

`/usage` lists every account of the provider with its quota, the current one first. Press `g` for lifetime spend, which has a **Per provider account** section.

## In the web UI

A machine's **Providers** tab under **Nodes** in [`caudra serve`](/docs/serve/nodes/#nodes-in-the-web-ui) shows a card for each provider that has accounts, on this server or on a node it [manages](/docs/serve/nodes/#manage-a-node). The card lists the accounts beside the buttons that edit the provider's [definition](/docs/serve/node-settings/#node-providers). It makes the same changes as `/providers` in the TUI:

- Under **Selection**, choose **Auto**, or choose **Pinned** and pick an account. You can pin a signed-in account or one the hub currently lends.
- **How Auto chooses** sets the strategy. **Use the quota that resets soonest first** is `drain`, **Keep to my order** is `ordered`, and **Spread use evenly** is `paced`.
- **When a conversation moves** sets `prefer_below` and `switch_below` in percent left, with the two handles of the slider or the two fields. Each quota bar marks both, and the marks move as you change them.
- **Order** moves an account when you drag its handle. From the keyboard, focus the handle, press `Space`, move the account with the arrow keys, and press `Space` again. `Esc` puts it back. Accounts from a hub and keys with no `providers.toml` entry stay below the others, as the TUI lists them. A [lend only](#lend-only) account keeps its place, greyed, with a note that Auto skips it.
- A switch on each saved API key sets its `fallback`.

**Next new session** shows which account Auto would choose now and whether a new session would wait for quota. It ignores limits specific to a single model. With two or more providers, **Across providers** sets the [provider order](#across-providers) for new sessions. Running sessions keep their original provider order.

Save your changes together in the bar at the bottom of the page. It counts unsaved changes and blocks edits while saving. If accounts changed elsewhere, the page stops the save, lists the providers it already saved, and offers **Reload**.

Other changes apply at once. If `--account` or `CAUDRA_ACCOUNT` overrides the selection for the server process, the card shows both the override and the saved selection. Other processes without an override use the saved selection. The server uses it when you restart without the override.

**Rename account**, the pencil on the row of an account the machine saved or `providers.toml` lists, [renames it](#rename-and-sign-out) at once, and its pin, usage history, and lending to nodes follow. Save or discard the bar's changes first. If a hub cannot move the lending, the page says so, and you assign the account to its nodes again on the hub's **Providers** page.

## Configuration

Accounts and switching live in the global `providers.toml`, next to the provider's other settings:

```toml
[anthropic.switching]
strategy = "paced"
switch_below = 5
prefer_below = 25
windows = ["5h", "weekly"]

[[anthropic.accounts]]
name = "personal"

[[anthropic.accounts]]
name = "work"

[[anthropic.accounts]]
name = "api"
fallback = true
```

The entries set the priority order and hold options such as `fallback`. Accounts that `caudra auth login` saved need no entry, and they come after the listed ones. A listed account with no sign-in on this machine shows as signed out, so the same file can move between machines. A table such as `[anthropic]` that holds only `accounts` and `switching` changes nothing else about the built-in provider.

Caudra upgrades the global `providers.toml` to the current format automatically. It reads older project files in the new format without writing them. Run `caudra config migrate --project` to update a project file on disk.

[Accounts in providers.toml](/docs/providers/#accounts) lists every key with its default and range.
