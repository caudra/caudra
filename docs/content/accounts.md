---
title: "Provider accounts"
description: "Sign in to one provider with several subscriptions and API keys, borrow accounts from a hub, and choose which account a conversation uses."
---

A provider account is a named entry Caudra uses to send requests to a provider. A provider can have several, each with a name such as `personal` or `work`.

| Kind | Comes from |
| --- | --- |
| Subscription | A sign-in with `caudra auth login` or `/login` |
| Saved API key | `caudra auth login <provider> --method api-key` |
| Environment key | A key variable, as [Keys from the environment](#keys-from-the-environment) describes |
| Borrowed | A hub that lends it, as [Accounts from a hub](#accounts-from-a-hub) describes |

A conversation uses one account at a time. Pin one by name, or leave the provider on `Auto` so Caudra can switch before an account runs out. Once a provider has two or more accounts, the status bar shows the account and the transcript records switches.

## Add an account

`caudra auth login` adds an account each time you sign in as someone new.

```bash
caudra auth login anthropic                       # a first Claude subscription
caudra auth login anthropic --name work           # a second one
caudra auth login anthropic --method api-key --name api
caudra auth status
```

Anthropic's terms limit Pro and Max subscriptions to official clients. See [Anthropic](/docs/providers/#anthropic).

These rules decide whether a login adds an account and what it is called:

- Caudra recognizes an account by the identity the provider reports, or by the key itself. Signing in again as an account Caudra already has refreshes it and adds nothing.
- A new account is named after who it signs in as: the part of its email address before the `@`, or its organization. Without either, the name is `default`, then `account-2`, `account-3`, and so on.
- `--name` sets the name. A name that already exists has its sign-in replaced.
- A login without `--name` fills the first account that [`providers.toml`](#configuration) lists as signed out.
- When a provider already has accounts, `caudra auth login` in a terminal and `/login` in the TUI ask whether to add an account or to sign in again as one of them. The terminal asks you to confirm the name of a new account.

`caudra auth status` lists every provider with its selection and strategy, then each account with these details:

- its kind
- the email or plan its provider reports
- the quota left in each window
- whether it is blocked or signed out

`caudra auth status --refresh` asks each subscription for its quota first.

### Token renewal and storage

Caudra renews the OAuth token of every signed-in subscription in the background, including the ones not serving requests.

- Anthropic ends a Claude sign-in about four weeks after you sign in, however often Caudra renews its token. Only a new sign-in starts another four weeks.
- From three days before the end, `caudra auth status`, `/providers`, a message when the terminal UI starts, and `Needs you` in the web UI ask you to sign in again. The account's page in the web UI shows the date.
- To sign in again, run `caudra auth login anthropic --name <name>` with the account's name, use `/login`, or choose [`Sign in again`](/docs/serve/hub/#sign-in-again) in the web UI. You do not have to wait for the old sign-in to end.
- Once a provider refuses to renew a sign-in, Caudra stops asking it and shows the account as ended or signed out. The other accounts keep working.
- OpenAI and xAI do not announce an end date, so their accounts show no warning in advance.
- For an account a hub lends, the warning appears on the hub.
- Each sign-in is a file of its own under the state directory, `auth/accounts/<provider>/<name>.json`, readable only by you.
- Sign-ins from before Caudra supported names become the provider's `default` account.
- Secrets for MCP, decision endpoints, [embedding endpoints](/docs/providers/#embedding-endpoints), and [image backends](/docs/providers/#image-endpoints) stay where they are.

### Keys from the environment

The provider can use keys from an environment variable like any other account. The provider's [`api_key`](/docs/providers/#provider-fields) decides which variable Caudra reads and what the accounts are called.

| `api_key` | Variable | Accounts |
| --- | --- | --- |
| Not set, built-in provider | The provider's own, such as `ANTHROPIC_API_KEY` | `env`, or `env-1`, `env-2`, and so on when the variable holds several keys separated by commas |
| Not set, custom provider | `<SLUG>_API_KEY` | The same as above |
| One whole `{env:NAME}` | `NAME` | The same as above |
| Other nonempty values, such as plain text, `{file:PATH}`, or `sk-{env:NAME}` | None | One account named `config` |
| `""` | None | Neither `config` nor `env` |

- A key that `caudra auth login` saved is tried before `config` and `env`.
- Caudra reads these variables from its own environment and the global `.env`. A project `.env` never supplies a key.

To give a key a name of its own, list it with `api_key`:

```toml
[[anthropic.accounts]]
name = "ci"
api_key = "{env:ANTHROPIC_API_KEY}"
```

An entry that reads the variable replaces the `env` account. An entry takes only the first key of a variable that holds several.

### Rename and sign out

`caudra auth rename` and `caudra auth logout` change an account by name.

```bash
caudra auth rename anthropic default personal
caudra auth logout anthropic work
caudra auth logout anthropic --all
```

A renamed account keeps its pin, quota readings, usage, and switch history.

- Sessions using the account stay on it and keep its prompt cache, including sessions in other Caudra windows.
- A hub lends the account to its nodes under the new name, and each node keeps its lease. On the node, the pin, quota readings, usage, switch history, and sessions using the account move to the new name too.
- If a rename stops partway, repeat it to finish. Caudra also retries when it loads that provider's accounts or before another rename.
- To rename a custom provider instead of one of its accounts, see [Renaming a provider](/docs/providers/#renaming-a-provider). Its accounts move to the new slug with their names, pins, and usage.

`logout` deletes the account's sign-in and its quota readings.

- An entry in `providers.toml` stays, listed as signed out, so the next login fills it.
- You can leave out the name when the provider has one signed-in account.
- Signing out of the pinned account turns `Auto` back on.
- To remove an account read from the environment, unset its variable.

## Choose the account

Each provider has one selection, saved for every session: `auto`, or one account pinned by name. A provider with no saved selection is on `Auto`.

```bash
caudra auth use anthropic work     # every conversation uses work
caudra auth use anthropic auto     # let Caudra choose
```

A pinned account is used whatever its quota. When it runs out, the TUI asks what to do, as [In the TUI](#in-the-tui) describes. `--print` and SDK runs wait for it to refill.

To choose for one run and save nothing, use one of these:

| Option | Value |
| --- | --- |
| `--account` | `PROVIDER:NAME` or `PROVIDER:auto`. Repeat it for more providers. |
| `CAUDRA_ACCOUNT` | The same values, separated by commas |

For the same provider, `--account` wins. Both work in the TUI, `--print`, SDK mode, and `caudra acp`.

## How Auto switches

`Auto` prefers to switch provider accounts when the prompt cache is cold. Providers cache a conversation's prompt per account, so the first request on another account sends the whole prompt again at the full input price.

A conversation's cache is cold at these moments, called its cold points:

- when the conversation starts
- after compaction or a clear
- after a model change
- after it sat idle longer than the provider keeps a cache. For a provider that publishes no cache lifetime, Caudra assumes one hour.

Each account has a reading of the quota left in each of its windows, such as the 5-hour and weekly windows of a Claude or ChatGPT subscription. The lowest remaining percentage among the windows you track determines the state. A window that applies to other models only, such as a weekly Opus limit while you use Sonnet, does not count.

| State | Quota left | What `Auto` does |
|---|---|---|
| Healthy | `prefer_below` or more | Keeps the conversation there while warm. At a cold point the [strategy](#strategies) can pick another Healthy account. |
| Low | Less than `prefer_below`, `switch_below` or more | Moves the conversation at its next cold point, when a Healthy account exists |
| Spent | Less than `switch_below` | Moves the conversation at its next request, even with a warm cache |

`prefer_below` is 20 and `switch_below` is 5 unless [`[<provider>.switching]`](/docs/providers/#accounts) sets them.

A conversation also moves at its next request in these cases:

- The provider refuses the account with a rate limit longer than 30 seconds. A shorter rate limit waits on the same account, which keeps the cache.
- The account's sign-in fails.
- The account cannot serve the model.

When every account is Spent and no [key may take over](#pay-per-token-keys), the conversation stays where it is and waits.

A subagent starts on its parent's account while that account is Healthy, so it reuses the prompt the parent already cached. Requests outside a conversation, such as titles, use the account a new conversation would get.

### Strategies

The strategy decides which account `Auto` moves a conversation to.

| Strategy | Chooses | Ties and resets |
| --- | --- | --- |
| `drain` (default) | The quota that would expire soonest. For each account, Caudra compares the time when *all* its windows will have refilled. For Claude or ChatGPT, that is the weekly reset. | After a reset, conversations move at their next cold point to the account due to reset next. Accounts without a reset time come last. Priority order breaks ties. |
| `ordered` | The first usable account in priority order | Once the first account's quota resets, conversations go back to it at their next cold point. |
| `paced` | The account furthest ahead of its schedule, using its tightest window. In each window, Caudra compares how much time has passed with how much quota is used. | At a cold point, a conversation moves only to an account at least 10 points further ahead. Between equal accounts, the earlier reset wins, then the order. |

The priority order is the order of the `providers.toml` entries, then accounts that no entry lists, oldest first, then the provider key and the environment key.

With the default thresholds, a `drain` switch to a Healthy account can leave up to 20% unused on the old one. See [Drain completely](#drain-completely) to use the rest.

### Drain completely

To use each account until the provider refuses it, set `switch_below` to 0 and `prefer_below` to 1, with `t` in `/providers` or in `providers.toml`:

```toml
[anthropic.switching]
strategy = "drain"
switch_below = 0
prefer_below = 1
```

Quota alone then never moves a conversation while its prompt cache is warm. The conversation moves when the provider refuses the account, such as with a rate limit, and Caudra retries the request on another account. This setting has two costs:

- Each account runs out in the middle of a conversation, so every switch rebuilds the prompt cache on the next account.
- A Claude account with extra usage turned on may start paid overage at 100% instead of refusing. Caudra does not count the extra-usage window and has not verified what the provider does at that point.

### Pay-per-token keys

`Auto` keeps subscription conversations on subscriptions. It moves one onto an API key only when the key's entry sets `fallback = true` and every subscription is Spent.

- At a cold point, a conversation on a key returns to a subscription if one is available.
- A pinned key is used whatever `fallback` says.

### Quota readings

Claude and ChatGPT subscriptions report their quota with every response, so the readings stay current without extra requests. Caudra refreshes stale readings in the background without delaying requests. For other providers, `/usage` shows readings when the provider reports usage.

- A ChatGPT subscription also reports its credit balance. `/usage` shows it on a line of its own, marked `in use` while the plan's limits are reached and requests spend credits. `Auto` never counts credits, so a subscription whose windows are used up stays Spent.
- An account without a reading counts as Healthy.
- Running Caudra processes share readings and rate limits, so a second process skips an account the first found spent.

## Across providers

When every subscription of one provider runs out, `Auto` can move the conversation to a subscription of another provider, and the model changes with it. Moving is off until the global `providers.toml` lists the providers to move across, first to last:

```toml
[switching]
providers = ["anthropic", "openai"]
```

At a [cold point](#how-auto-switches), `Auto` looks for a Healthy subscription. Only an exhausted provider can trigger a move to a Low subscription.

```mermaid
flowchart TD
  A{All subscriptions Spent or refused?} -->|yes| B{Healthy subscription elsewhere?}
  B -->|yes| H[Move to the first Healthy provider]
  B -->|no| C{Low subscription elsewhere?}
  C -->|yes| L[Move to the first Low provider]
  C -->|no| W[Stay and wait for quota]
  A -->|no| D{Cold point?}
  D -->|no| S[Stay]
  D -->|yes| E{First Healthy provider differs from current?}
  E -->|yes| H
  E -->|no or none Healthy| S
```

| Current provider | When and where the conversation moves |
| --- | --- |
| All subscriptions Spent, refused, or rate limited for more than 30 seconds | On the next request, to the first listed provider with a Healthy subscription, otherwise the first with a Low one. If none has quota, the conversation waits. |
| At least one usable subscription | At a cold point, to the first Healthy provider, preferring the model you originally chose. With no Healthy subscription, the conversation stays put. |

These limits apply:

- The list needs two or more providers.
- The current provider must be on `Auto`. Both providers must be on the list.
- Only subscriptions take a moved conversation, never API keys.

On the new provider, the conversation takes the first of your [favorite models](/docs/providers/#model-jobs) there in the same [size lane](/docs/providers/#supply-metadata) as the model you chose, such as a flagship for a flagship. Without one, it takes that provider's default for the lane. `Auto` skips a provider whose subscriptions cannot serve that model.

A run moves at most twice.

Every move rebuilds the prompt cache on the new provider. The transcript records the move with its cause and cost:

```text
Switched to OpenAI gpt-6-astra: every Anthropic subscription is spent (5h 97% used). Prompt cache rebuilds (~84K tokens).
```

| Where | How a move shows |
| --- | --- |
| TUI | The move changes the model of every session, as choosing a model does. Choosing a model yourself ends the move. |
| `--print` | A report on stderr |
| SDK mode | A `system` event with the subtype `model_rerouted` |

## Accounts from a hub

A node can borrow provider accounts from the [`caudra serve` hub](/docs/serve/hub/#hub-provider-accounts) that manages it. `Auto` can choose these alongside local accounts.

1. Sign in once on the hub's `Providers` page at `/hub/providers`.
2. Open the node's `Providers` tab at `/nodes/<node>/providers`.
3. Under `Hub accounts`, choose what the node may borrow. The node appends `(hub)` to each borrowed name, such as `work (hub)`.

- For GitHub Copilot, the hub lends only tokens from its own GitHub sign-in.
- An account of a hub's [custom provider](/docs/serve/hub/#custom-providers) brings the provider's definition with it, model settings included. To edit the providers of the hub or a node in the browser, open that machine's [Providers](/docs/serve/node-settings/#node-providers) tab under `Nodes`.
- Borrowed tokens and keys stay in the node's memory and are never saved there. The node drops them when the link closes and borrows them again when it reconnects.
- Only the hub renews a subscription, so its refresh token stays there.
- While the hub is unreachable, `/providers` and `caudra auth status` show `hub unreachable`, and `Auto` uses local accounts.

### Lend only

A lend-only account is a saved account that the hub keeps for its nodes. The hub still stores the account, renews its token, reads its quota, and lends it to the assigned nodes.

Make an account lend only in one of these ways:

- On the hub's `Providers` page, open `Manage nodes…` and clear `This hub`.
- In the hub's own `Providers` tab under `Nodes`, clear `Use on this hub` on the account.
- Set `lend_only = true` in the hub's `providers.toml`.

On the hub, these rules apply:

- `Auto`, `Next new session`, image generation, and model discovery skip lend-only accounts. A conversation using one switches on its next request.
- You cannot pin a lend-only account. Before you make a pinned account lend only, choose another account or `Auto`.
- If every account of a provider is lend only, sessions using that provider on the hub stop with an error.
- Only an account that `caudra auth login` saved can be lend only. `/providers` and `caudra auth status` mark it `lend only`, but neither can change it.

## In the TUI

`/providers` or `Ctrl+X i` lists the accounts of every provider you signed in to, the current model's provider first. Each account shows the quota left in each window and when each one resets. Opening the list refreshes subscription readings more than a minute old, and the list updates as readings arrive.

| Key | Action |
|---|---|
| `Enter` | Pin the selected account. On a signed-out account, sign in again |
| `a` | Turn on `Auto` |
| `n` | Add an account |
| `r` | Rename the account |
| `d` | Sign out of the account and remove its `providers.toml` entry. Press it twice |
| `Ctrl+↑` / `Ctrl+↓` | Move the account in the priority order |
| `s` | Cycle through `drain`, `ordered`, and `paced` |
| `t` | Edit `switch_below` and `prefer_below`, typed as two numbers such as `5 20` |
| `o` | Add the account's provider to the [order across providers](#across-providers), or drop it |
| `Alt+↑` / `Alt+↓` | Move the account's provider in the order across providers |
| `Ctrl+R` | Ask each account for a new quota reading |

- Each key acts on the provider of the selected account.
- The first `o` on another provider's account lists the current model's provider first and that provider second.
- The footer lists these keys. Click one to press it, or rest the pointer on it to see what it does.
- Caudra saves the orders and the strategy to `providers.toml`, which keeps its comments. Moving an account adds entries for the saved accounts the file does not list yet.

### Account chip in the status bar

With two or more accounts, the status bar shows the account the conversation uses and the quota it has left in its tightest window, as `[auto·personal 41% wk]`, beside the spend.

- `auto·` means `Auto` is selected. A short name such as `5h` or `wk` names the window.
- A narrow terminal shortens the chip to the quota alone, as `[41% wk]`, and drops it before the spend.
- The chip takes the warning color below `prefer_below` and the error color below `switch_below`.
- Click the chip to open `/providers`.

Every switch adds a row to the transcript with its cause and its cost:

```text
Switched Anthropic account personal → work: personal weekly 96% used. Prompt cache rebuilds (~84K tokens).
```

`/usage` lists every account of the provider with its quota, the current one first. Press `g` for lifetime spend, which has a `Per provider account` section.

### When the account is spent

The TUI shows a choice card when the pinned provider account is spent or `Auto` has no quota left:

- Switch to one of up to three other subscriptions, each shown with the quota it has left.
- Switch and turn on `Auto`, when an account was pinned.
- Use an API key for this run only, whether or not it sets `fallback`.
- Wait until the account's quota resets, at the time the provider reported.
- Choose another account from the full list.
- Use another model, which opens the model list for the chat that waits. See [Switch models while work runs](/docs/commands/#switch-models-while-work-runs).

`Esc` puts the card away, and the request keeps waiting until the account's quota resets.

A new subagent does not start on a model without quota. The agent gets the reset time instead, and [picks another model or asks you](/docs/sessions/background-tasks/#tasks-waiting-for-a-model-provider).

## In the web UI

A machine's `Providers` tab under `Nodes` in [`caudra serve`](/docs/serve/nodes/#nodes-in-the-web-ui) makes the same changes as `/providers` in the TUI. It shows a card for each provider that has accounts, on this server or on a node it [manages](/docs/serve/nodes/#manage-a-node). The card lists the accounts beside the buttons that edit the provider's [definition](/docs/serve/node-settings/#node-providers).

| Control | What it sets |
| --- | --- |
| `Selection` | `Auto`, or `Pinned` with an account. You can pin a signed-in account or one the hub currently lends. |
| `How Auto chooses` | The strategy: `Use the quota that resets soonest first` is `drain`, `Keep to my order` is `ordered`, and `Spread use evenly` is `paced`. |
| `When a conversation moves` | `prefer_below` and `switch_below` in percent left, with the two handles of the slider or the two fields. Each quota bar marks both, and the marks move as you change them. |
| `Order` | The priority order. Drag an account's handle to move it. |
| The switch on a saved API key | Its `fallback` |
| `Across providers` | The [provider order](#across-providers) for new sessions, shown with two or more providers. Running sessions keep their original provider order. |

- To move an account in `Order` from the keyboard, focus the handle, press `Space`, move the account with the arrow keys, and press `Space` again. `Esc` puts it back.
- In `Order`, accounts from a hub and keys with no `providers.toml` entry stay below the others, as the TUI lists them. A [lend only](#lend-only) account keeps its place, greyed, with a note that `Auto` skips it.
- `Next new session` shows which account `Auto` would choose now and whether a new session would wait for quota. It ignores limits specific to a single model.

Save your changes together in the bar at the bottom of the page. The bar counts unsaved changes and blocks edits while saving. If accounts changed elsewhere, the page stops the save, lists the providers it already saved, and offers `Reload`.

Except for the provider order, saved changes apply at once.

- If `--account` or `CAUDRA_ACCOUNT` overrides the selection for the server process, the card shows both the override and the saved selection. Other processes without an override use the saved selection, and so does the server after you restart it without the override.
- `Rename account`, the pencil on the row of an account the machine saved or `providers.toml` lists, [renames it](#rename-and-sign-out) at once. Its pin, usage history, and lending to nodes follow. Save or discard the bar's changes first. If a hub cannot move the lending, the page says so, and you assign the account to its nodes again on the hub's `Providers` page.

## Configuration

Accounts and switching live in the global `providers.toml`, next to the provider's other settings.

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

- The entries set the priority order and hold options such as `fallback`.
- Accounts that `caudra auth login` saved need no entry, and they come after the listed ones.
- A listed account with no sign-in on this machine shows as signed out, so the same file can move between machines.
- A table such as `[anthropic]` that holds only `accounts` and `switching` changes nothing else about the built-in provider.
- Caudra upgrades the global `providers.toml` to the current format automatically. It reads older project files in the new format without writing them. Run `caudra config migrate --project` to update a project file on disk.

[Accounts in providers.toml](/docs/providers/#accounts) lists every key with its default and range.
