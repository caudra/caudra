---
title: "Accounts"
description: "Sign in to one provider with several subscriptions and API keys, and let Caudra move between them."
---

An account is one credential for one provider: a subscription login, an API key that `caudra auth login` saved, or a key read from an environment variable. A provider can have several, each with a name such as `personal` or `work`. A conversation uses one account at a time. While the provider's selection is Auto, Caudra moves a conversation to another account before its account runs out.

While no provider has more than one account, the status bar shows no account and the transcript records no switches. Both appear once a provider has a second account.

## Add an account

```bash
caudra auth login anthropic                       # a first Claude subscription
caudra auth login anthropic --name work           # a second one
caudra auth login anthropic --method api-key --name api
caudra auth status
```

Each login adds an account. Signing in again as an account Caudra already has refreshes its credential and adds nothing. Caudra recognizes the account by the identity the provider reports, or by the key itself.

A new account is named after who it signs in as: the part of its email address before the `@`, or its organization. Without either, it is `default`, then `account-2`, `account-3`, and so on. When the provider already has accounts, Caudra asks you to confirm the name at a terminal. `--name` sets it, and a name that already exists has its credential replaced. At a terminal, `caudra auth login` on a provider that has accounts first asks whether to add one or sign in again to a stored or signed-out one, as `/login` does. A login without `--name` that adds an account fills the first account that [`providers.toml`](#configuration) lists as signed out.

Claude subscription sign-in is experimental. Anthropic's terms limit Pro and Max subscriptions to official clients. See [Anthropic](/docs/providers/#anthropic).

`/login` in the TUI offers the same choices. For a provider that already has accounts, it asks first whether to add an account or to sign in again as one of them.

Caudra renews the OAuth token of every signed-in subscription in the background every five minutes, not only the one serving requests. Processes share one renewal through a lock on each credential, so a rotated refresh token is never used twice.

`caudra auth status` lists every provider with its selection and strategy, then each account with its kind, its email or plan, the quota left in each window, and whether it is blocked or signed out. `--refresh` asks each subscription for its quota first.

Each credential is a file of its own under the state directory, `auth/accounts/<provider>/<name>.json`, readable only by you. A credential that an earlier version of Caudra saved becomes the provider's `default` account the first time this version starts. MCP, decision endpoint, [embedding endpoint](/docs/providers/#embedding-endpoints), [image backend](/docs/providers/#image-endpoints), and Workcell credentials stay where they are.

### Keys from the environment

A provider's key variable, such as `ANTHROPIC_API_KEY`, gives an account named `env`. A variable that holds several keys separated by commas gives `env-1`, `env-2`, and so on, one account per key. Auto treats them like any other accounts. A key that `caudra auth login` saved is tried before the variable.

To give a variable's key a name of its own, list it with `api_key_env`:

```toml
[[anthropic.accounts]]
name = "ci"
api_key_env = "ANTHROPIC_API_KEY"
```

An entry that reads the variable replaces the `env` account.

### Rename and sign out

```bash
caudra auth rename anthropic default personal
caudra auth logout anthropic work
caudra auth logout anthropic --all
```

Sessions using a renamed account stay on it and keep its prompt cache, including sessions in other Caudra windows.

`logout` deletes the credential and its quota readings. An entry in `providers.toml` stays, listed as signed out, so the next login fills it. The name can be left out when the provider has one signed-in account. Signing out of the pinned account turns Auto back on. To remove an account read from the environment, unset its variable.

## Choose the account

Each provider has one selection, saved for every session: `auto`, or one account pinned by name.

```bash
caudra auth use anthropic work     # every conversation uses work
caudra auth use anthropic auto     # let Caudra choose
```

A provider with no saved selection is on Auto. A pinned account is used whatever its quota. When it runs out, the TUI asks what to do, as [In the TUI](#in-the-tui) describes, and `--print` and SDK runs wait for it to refill.

`--account PROVIDER:NAME` or `--account PROVIDER:auto` chooses for one run and saves nothing. Repeat it for more providers. `CAUDRA_ACCOUNT` takes the same values separated by commas, and the flag wins for a provider that both name. Both work in the TUI, `--print`, SDK mode, and `caudra acp`.

## How Auto switches

Providers cache a conversation's prompt per account. The first request on another account sends the whole prompt again at the full input price. Auto therefore keeps a conversation on its account, and moves it only where the move loses little or where staying would fail.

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

`drain`, the default, uses the account whose quota resets soonest, so quota that would expire unused goes first. It compares the latest reset among each account's windows, the moment all of them have refilled. For a Claude or ChatGPT subscription, that is the weekly reset. Once that account resets, its next reset is a week away, and conversations move to the account that now resets soonest at their next cold point. An account without a reported reset comes last, and between equal accounts the priority order decides. With the default thresholds, a conversation leaves an account at a cold point once it has less than 20% left and another account has more, so up to 20% of it can go unused. [Drain completely](#drain-completely) uses the rest.

`ordered` uses the first usable account in priority order: the order of the `providers.toml` entries, then accounts that no entry lists, oldest first, then the provider key and the environment key. Once the first account's quota resets, conversations go back to it at their next cold point.

`paced` compares, in each window, how much time has passed with how much quota is used, and picks the account furthest ahead of its schedule. At a cold point, a conversation moves only to an account at least 10 points further ahead. Between equal accounts, the earlier reset wins, then the order.

### Drain completely

To use each account until the provider refuses it, set `switch_below` to 0 and `prefer_below` to 1, with `t` in `/accounts` or in `providers.toml`:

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

Claude and ChatGPT subscriptions report their quota with every response, so the readings stay current without extra requests. Other providers have a reading when they report usage, as `/usage` shows it. When a reading is older than 10 minutes, Caudra asks for a new one in the background, and no request waits for it. An account without a reading counts as Healthy. Running Caudra processes share readings and rate limits, so a second process skips an account the first found spent.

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

A node linked to a [`caudra serve` hub](/docs/serve/#hub-accounts) that manages it can borrow accounts that the hub keeps, so you sign in once on the hub instead of on every machine (experimental). A hub lends a GitHub Copilot account only when its own GitHub sign-in got the token. The hub reads where a token came from in its account file, and trusts whoever can edit that file. Sign in on the hub's **Accounts** page, and choose what each node may borrow on that node's **Accounts** tab. A borrowed account shows on the node as the hub's name followed by `(hub)`, such as `work (hub)`, and Auto chooses among it and the node's own accounts.

The node keeps no credential of a borrowed account on disk. It asks the hub over the link, holds what the hub lends in memory, and asks again over the next link after one ends. Only the hub renews a subscription, so its refresh token never leaves the hub. While the hub is unreachable, `/accounts` and `caudra auth status` show the account as `hub unreachable`, and Auto uses the node's own accounts.

### Lend only

A hub can keep an account for its nodes alone. On the hub's **Accounts** page, open **Manage nodes…** on the account and clear **This hub**, or set `lend_only = true` on the account's entry in the hub's `providers.toml`. The hub still stores the account, renews its token, reads its quota, and lends it to the nodes it is assigned to. Its own sessions never use it: Auto skips it, **Next new session** never names it, image generation and model discovery pass it over, and a conversation that uses it moves to another account with its next request. The hub refuses to pin a lend only account, and refuses to make the pinned account lend only until you choose another selection. When every account of a provider is lend only, the hub's sessions on that provider stop with an error that says so.

Only an account that `caudra auth login` saved can be lend only. `/accounts` and `caudra auth status` mark it `lend only`, but neither can change it.

## In the TUI

`/accounts` or `Ctrl+X i` lists the accounts of every provider you signed in to, the current model's provider first, with the quota left in each window, such as the 5-hour and weekly windows of a subscription, and when each one resets. Opening it asks every subscription whose reading is more than a minute old for a new one, and the list updates when they answer.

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

With two or more accounts, the status bar shows the account the conversation uses and the quota it has left in its tightest window, as `[auto·personal 41% wk]`, beside the spend. `auto·` means Auto is selected, and a short name such as `5h` or `wk` names the window. A narrow terminal shortens the chip to the quota alone, as `[41% wk]`, and drops it before the spend. The chip takes the warning color below `prefer_below` and the error color below `switch_below`. Click it to open `/accounts`.

Every switch adds a row to the transcript with its cause and its cost:

```text
Switched Anthropic account personal → work: personal weekly 96% used. Prompt cache rebuilds (~84K tokens).
```

When the pinned account is spent, or every account is spent on Auto, a card asks what to do:

- Switch to one of up to three other subscriptions, each shown with the quota it has left.
- Switch and turn on Auto, when an account was pinned.
- Use an API key for this run only, whether or not it sets `fallback`.
- Wait until the account refills, at the reset time the provider reported.
- Choose another account from the full list.
- Use another model, which opens the model list for the chat that waits. See [Switch models while work runs](/docs/commands/#switch-models-while-work-runs).

`Esc` puts the card away, and the request keeps waiting until the account refills.

`/usage` lists every account of the provider with its quota, the current one first. Press `g` for lifetime spend, which has a **Per account** section.

## In the web UI

A machine's **Accounts** tab under **Nodes** in [`caudra serve`](/docs/serve/#nodes-in-the-web-ui) shows a card for each provider, on this server or on a node it [manages](/docs/serve/#manage-a-node). The card makes the same changes as `/accounts` in the TUI:

- **Selection** chooses **Auto**, or **Pinned** and the account to pin. A pin can name an account that is signed in, or a hub's account while its hub lends it.
- **How Auto chooses** sets the strategy. **Use the quota that resets soonest first** is `drain`, **Keep to my order** is `ordered`, and **Spread use evenly** is `paced`.
- **When a conversation moves** sets `prefer_below` and `switch_below` in percent left, with the two handles of the slider or the two fields. Each quota bar marks both, and the marks move as you change them.
- **Order** moves an account when you drag its handle. From the keyboard, focus the handle, press `Space`, move the account with the arrow keys, and press `Space` again. `Esc` puts it back. Accounts from a hub and keys with no `providers.toml` entry stay below the others, as the TUI lists them. A [lend only](#lend-only) account keeps its place, greyed, with a note that Auto skips it.
- A switch on each saved API key sets its `fallback`.

**Next new session** names the account Auto gives a new session now, and says when that account is out of quota and the session waits for its reset. It ignores limits that apply to one model only. With two or more providers, **Across providers** sets the [order across providers](#across-providers). A bar at the bottom of the page counts the unsaved changes and saves them together, and nothing can be edited while it saves. When the accounts changed elsewhere since the page read them, it saves nothing more, names the providers it already saved, and offers **Reload**. When the server runs with `--account` or `CAUDRA_ACCOUNT`, the card shows the account that process uses and the saved selection, which every other Caudra process on the node uses. The saved selection reaches the server once it runs without them. A new order across providers applies to new sessions, and a running session keeps the one it started with. Every other change applies at once.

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

The entries set the priority order and hold what a credential cannot, such as `fallback`. Accounts that `caudra auth login` saved need no entry, and they come after the listed ones. A listed account without a credential shows as signed out, so the same file can move between machines. A table such as `[anthropic]` that holds only `accounts` and `switching` changes nothing else about the built-in provider.

[Accounts in providers.toml](/docs/providers/#accounts) lists every key with its default and range.
