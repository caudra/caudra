---
title: "Web search"
description: "Choose the backends the websearch tool sends queries to, in what order, and how they share the work."
---

The `websearch` tool sends the model's queries to a search backend. With nothing configured, it uses Exa's credential-free hosted MCP service, a third-party provider with anonymous rate limits. You can configure it to use your own SearXNG instance, a paid API, or several backends at once.

Search settings live in the `[websearch]` table of the global `caudra.toml`. A project `caudra.toml` cannot set them, because they hold credentials and decide where your queries go. A project that sets `[websearch]` fails to load with an error that says so.

## Backends

| Backend | Name | Needs |
|---------|------|-------|
| Exa MCP | `exa-mcp` | No setup required. This is the default backend. |
| SearXNG | `searxng` | `url`, and at most one of `api_key`, `bearer_token`, or `user` with `password` |
| Exa API | `exa` | `api_key` |
| Brave | `brave` | `api_key` |
| Kagi | `kagi` | `api_key` |
| SerpApi | `serpapi` | `api_key`, and `engine` set to `google` or `bing` |

Each backend reads its settings from its own table, such as `[websearch.searxng]`. When you leave out a key, Caudra reads the environment variable named in the [configuration reference](/docs/configuration/#websearch), such as `SEARXNG_URL` or `BRAVE_API_KEY`. Caudra reads those from its own environment or the global `.env`, never from a project `.env`, so a repository cannot redirect your searches.

Write credentials as references rather than in the file:

```toml
[websearch]
backends = ["searxng", "exa-mcp"]

[websearch.searxng]
url = "https://search.example.net"
api_key = "{env:SEARXNG_API_KEY}"
```

`{file:PATH}` reads a value from a file. See [Values from files](/docs/configuration/#values-from-files).

## Order and mode

`backends` lists the backends in the order you prefer them. Caudra skips a backend that is not set up correctly, such as Brave without a key. Its warning names the backend and what is missing, without showing a value. When no listed backend is ready, `websearch` tells the model why the first one is not ready.

`mode` decides how the ready backends share the one `websearch` tool:

| Mode | What happens |
|------|--------------|
| `fallback` (default) | The first backend answers. When its request fails, such as a timeout, an HTTP error, or a reply that does not parse, the next one takes over. The result names the backend that answered and those that failed before it. |
| `single` | Only the first ready backend answers. |
| `all` | The tool gets a `backend` argument that lists the ready backends, so the model can pick one per call. A call without it uses the fallback order. |

A search that finds nothing is an answer, so it never falls back. A cancelled search stops at once. The model sees the parameters of the first backend, such as SearXNG's `categories`, and a fallback backend receives only the parameters it supports. In `all` mode the tool offers the parameters of every ready backend.

Fallback can send a query to a backend other than your first choice. When the first backend is a private SearXNG instance and the next is `exa-mcp`, a query reaches Exa whenever SearXNG fails. List only the backends you are willing to send every query to.

## Precedence

| Setting | First of |
|---------|----------|
| Backends | `[websearch] backends`, `WORKCELL_WEBSEARCH_BACKEND` as a comma-separated list, `exa-mcp` |
| Mode | `[websearch] mode`, `WORKCELL_WEBSEARCH_MODE`, `fallback` |
| A backend's setting | its key in `[websearch.<backend>]`, its environment variable |

`backends = []` turns `websearch` off, and so does `WORKCELL_WEBSEARCH_BACKEND=disabled`. `webfetch` keeps working either way.

## Pages that need JavaScript

`webfetch` reads a page's HTML without running its scripts. With [`[web]`](/docs/configuration/#web) `render_fallback = true`, when its extraction finds little readable text and the session can reach the [built-in browser](/docs/serve/#built-in-browser-experimental) of a running `caudra serve`, `webfetch` loads the page there again and runs the same extraction on the HTML that the scripts left. This may start the project's browser. The render gets up to 20 seconds within the fetch's own deadline, and up to 5 MiB of its HTML is read. `webfetch` keeps whichever result reads better, and its output says `rendered: true` when it kept the render. A render that fails leaves the fetched result as it was. A cancelled `webfetch` returns at once, and the server goes on rendering until the render's deadline.

The render runs in a throwaway browser context of the project's browser. It shares no cookie or storage with the profile, never shows in the tab list, downloads nothing, and runs outside the profile's filter lists. These settings never limit the agent's own `browser` calls, which open any `http` or `https` URL.

Every TCP connection the context opens goes through a proxy that the server starts for the render. This covers documents, frames, workers, WebSockets, prefetches, and preconnects. The proxy applies the same private-network checks as `webfetch`, so `allow_private_hosts` and `allow_private_networks` decide what the page may reach. It resolves each name itself, checks every address, and connects only to an address that it checked. Behind a [network proxy](/docs/cli/#network-proxies), it sends each connection through that proxy by `CONNECT`. The network proxy then resolves the name, so the render checks only the name. An `https://` network proxy is not supported here, and connections that would use one fail.

WebRTC sends UDP from the browser itself, outside any proxy. So the render removes `RTCPeerConnection`, `SharedWorker`, and service worker registration from every document before its scripts run. Documents and workers also lose WebSocket and WebTransport. This removal is a script in the page, and another script in the page could find a way past it. That gap is why `render_fallback` is off by default.

## Edit from Caudra

`/settings` opens on the Web tab. It lists every backend with whether it is ready and where its settings come from: the config, the environment, or nowhere. Check a backend with `Space` to use it, move it up or down with `[` and `]` to change its place in the order, and click a mode or press `m` to switch to it. `d` clears your list so the default applies again. Opening a backend with `Enter` shows a form for its settings. Credentials stay masked, and saving one as plain text asks first, as `/env` does. Caudra writes the global `caudra.toml` and keeps your comments.

Below the backends, the tab lists the [`[web]`](/docs/configuration/#web) keys for `webfetch`: `user_agent` and the private targets it may reach. `Enter` edits one and `d` resets it. Requests to the backends carry the same `User-Agent` as `webfetch`.

When Caudra runs its tools on a remote Workcell, the backends and the mode are read-only, since web tools run there.

## When changes apply

While the terminal UI runs, a saved edit to `[websearch]` applies at once, in every open session. An edit to the global `.env` also applies at once if it changes a value `[websearch]` reads through an `{env:NAME}` reference or a variable such as `SEARXNG_URL` used for a key you left out. A variable Caudra inherited from the shell that started it keeps its value until a restart. The footer says which backends are now in use. A save that changes no setting keeps searches already waiting for your approval valid. One that changes a setting makes them fail, and the model searches again.

`caudra prompt` and other headless runs, and ACP sessions, read the settings once, at startup. Restart an ACP session for an edit to apply there. See [Hot reload](/docs/configuration/#hot-reload).

These settings drive the Workcell embedded in Caudra. A [remote workspace](/docs/remote-workspaces/) or [sandbox](/docs/sandboxes/) runs its own Workcell, which reads `WORKCELL_WEBSEARCH_BACKEND` and the other variables from its own environment.

Every result passes through content screening like any other web output, whichever backend returned it. See [the decision engine](/docs/permissions/#decision-engine-advice).
