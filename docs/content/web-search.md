---
title: "Web search"
description: "Choose the backends the websearch tool sends queries to, in what order, and how they share the work."
---

The `websearch` tool sends the model's queries to a search backend. With nothing configured, it uses Exa's credential-free hosted MCP service, a third-party provider with anonymous rate limits. You can configure your own SearXNG instance, a paid API, or several backends at once.

Search settings live in the `[websearch]` table of the global `caudra.toml`. A project `caudra.toml` cannot set them, because they hold credentials and decide where your queries go. A project that sets `[websearch]` fails to load with an error that says so.

## Backends

Each backend reads its settings from its own table, such as `[websearch.searxng]`.

| Backend | Name | Needs |
|---------|------|-------|
| Exa MCP | `exa-mcp` | No setup. This is the default backend. |
| SearXNG | `searxng` | `url`, and at most one of `api_key`, `bearer_token`, or `user` with `password` |
| Exa API | `exa` | `api_key` |
| Brave | `brave` | `api_key` |
| Kagi | `kagi` | `api_key` |
| SerpApi | `serpapi` | `api_key`, and `engine` set to `google` or `bing` |

When you leave out a key, Caudra reads the environment variable named in the [configuration reference](/docs/configuration/#websearch), such as `SEARXNG_URL` or `BRAVE_API_KEY`. Caudra reads those variables from its own environment or the global `.env`, never from a project `.env`, so a repository cannot redirect your searches.

Write credentials as references instead of in the file:

```toml
[websearch]
backends = ["searxng", "exa-mcp"]

[websearch.searxng]
url = "https://search.example.net"
api_key = "{env:SEARXNG_API_KEY}"
```

`{file:PATH}` reads a value from a file. See [Values from files](/docs/configuration/#values-from-files).

## Order and mode

In `[websearch]`, `backends` sets the search order and `mode` controls which backends receive each query.

- Caudra skips a backend that is not set up correctly, such as Brave without a key. Its warning names the backend and what is missing, without showing a value.
- When no listed backend is ready, `websearch` tells the model why the first one is not ready.

| Mode | What happens |
|------|--------------|
| `fallback` (default) | Try ready backends in order until one answers or all fail. Timeouts, HTTP errors, and unreadable replies count as failures. The result names the backend that answered and any that failed first. |
| `single` | Only the first ready backend answers. |
| `all` | The tool gets a `backend` argument that lists the ready backends, so the model can pick one per call. A call without it uses the fallback order. |

An empty result ends the search. Cancellation stops it immediately.

```mermaid
flowchart TD
  A[Query] --> B[Next ready backend]
  B --> C{Result}
  C -->|results| D[Answer]
  C -->|nothing found| D
  C -->|failure| F{Another ready backend?}
  F -->|yes| B
  F -->|no| G[Report failures]
  C -->|cancelled| E[Stop at once]
```

- In `single` and `fallback` modes, the model sees the first ready backend's parameters, such as SearXNG's `categories`. A fallback backend receives only parameters it supports.
- In `all` mode, the tool offers the parameters of every ready backend.

Fallback can send a query to a backend other than your first choice. When the first backend is a private SearXNG instance and the next is `exa-mcp`, a query reaches Exa whenever SearXNG fails. List only the backends you are willing to send every query to.

## Precedence

For each `websearch` setting, Caudra uses the first source that supplies a value.

| Setting | First of |
|---------|----------|
| Backends | `[websearch] backends`, `WORKCELL_WEBSEARCH_BACKEND` as a comma-separated list, `exa-mcp` |
| Mode | `[websearch] mode`, `WORKCELL_WEBSEARCH_MODE`, `fallback` |
| A backend's setting | its key in `[websearch.<backend>]`, its environment variable |

Set `backends = []` to turn off `websearch`, or use `WORKCELL_WEBSEARCH_BACKEND=disabled` if the file omits `backends`. `webfetch` keeps working.

## Pages that need JavaScript

`webfetch` reads HTML without running scripts. Set `render_fallback = true` under [`[web]`](/docs/configuration/#web) to retry pages with little readable text in the [built-in browser](/docs/serve/browser/) of a reachable `caudra serve`.

```mermaid
flowchart TD
  A[Fetch HTML] --> B{Little readable text?}
  B -->|no| K[Keep the fetched result]
  B -->|yes| C{Session reaches a running caudra serve?}
  C -->|no| K
  C -->|yes| D[Render in the project's browser]
  D -->|render fails| K
  D --> E{Which result reads better?}
  E -->|fetched| K
  E -->|rendered| R[Keep the render, rendered: true]
```

- Rendering can start the project's browser. `webfetch` extracts text again after scripts run and keeps the better result. `rendered: true` marks a browser result. If rendering fails, the original result stands.
- The render gets up to 20 seconds within the fetch's own deadline, and Caudra reads up to 5 MiB of its HTML.
- A cancelled `webfetch` returns at once.

The temporary browser session:

- shares no cookie or storage with the profile
- never shows in the tab list
- downloads nothing
- runs outside the profile's filter lists

The same `allow_private_hosts` and `allow_private_networks` settings limit connections from rendered pages and `webfetch`. These limits:

- never apply to the agent's own `browser` calls, which open any `http` or `https` URL
- check only the host name behind a [network proxy](/docs/cli/#network-proxies), because the network proxy resolves the name
- do not work with an `https://` network proxy, so render connections that would use one fail

`render_fallback` is off by default, because a script in the page could find a way past these limits.

## Edit from Caudra

`/settings` opens on the `Web` tab. It shows which backends are ready and whether each setting comes from the config, the environment, or neither.

| Key | Effect |
| --- | --- |
| `Space` | Check a backend to use it |
| `[`, `]` | Move a backend up or down in the order |
| `m`, or click a mode | Switch to that mode |
| `d` | Clear your list so the default applies again |
| `Enter` | Open a form for the backend's settings |

- Credentials stay masked, and saving one as plain text asks first, as `/env` does.
- Caudra writes the global `caudra.toml` and keeps your comments.

Below the backends, the tab lists the [`[web]`](/docs/configuration/#web) keys for `webfetch`: `user_agent` and the private targets it may reach. `Enter` edits one and `d` resets it. Requests to the backends carry the same `User-Agent` as `webfetch`.

## When changes apply

While the terminal UI runs, a saved edit to `[websearch]` applies at once, in every open session. The footer says which backends are now in use.

- An edit to the global `.env` also applies at once if it changes a value that `[websearch]` reads through an `{env:NAME}` reference, or a variable such as `SEARXNG_URL` used for a key you left out.
- A variable Caudra inherited from the shell that started it keeps its value until a restart.
- A save that changes no setting keeps searches already waiting for your approval valid. A save that changes a setting makes them fail, and the model searches again.
- `caudra prompt`, other headless runs, and ACP sessions read the settings once, at startup. Restart an ACP session for an edit to apply there. See [Hot reload](/docs/configuration/#hot-reload).

Every result passes through content screening like any other web output, whichever backend returned it. See [the decision engine](/docs/permissions/auto-mode/#decision-engine-advice).
