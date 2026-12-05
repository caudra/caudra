---
title: "Apps"
description: "TypeScript tools with durable state that the agent writes, publishes, and calls (experimental)."
---

An app is a small set of tools that the agent writes in TypeScript and publishes. Once published, every session can call them through the [`code`](/docs/code/) tool, like this:

```js
const { count } = await standup.add_note({ text: "ship the release" });
```

Each tool takes one input object and returns JSON. An app keeps its own state, which lasts across sessions and across new versions of the app. It can also call the web services its header names, with secrets that Caudra adds for it.

Use an app when a rule must hold every time: a checklist with limits, a tracker that refuses duplicates, or a wrapper around an API that always sends the right headers. The code enforces the rule, so the model cannot skip it. For a one-off calculation, a plain `code` snippet is enough.

Apps are experimental and off by default.

## Turn them on

Set `apps = true` under `[experimental]` in the global `caudra.toml`, then restart Caudra:

```toml
[experimental]
apps = true
```

While the switch is off, the `code` tool's `apps` module throws an error that says how to turn it on, and no app namespace exists. Turning the switch off keeps every published app and its state.

While apps are on, Caudra installs the builtin `caudra-app-dev` skill. It teaches the agent the app format, the `ctx` API, and the test files, so you can ask for an app in plain words.

## How an app is made

You describe what you want, and the agent does the rest in a `code` snippet:

1. It writes a draft: a directory with `app.ts` and, optionally, test cases in `tests/*.json`. To change a published app, `apps.checkout(name)` copies the active version into a scratch directory and returns the directory and the revision it copied.
2. `apps.validate(dir)` type-checks the draft and reports each problem with its file, line, and column.
3. `apps.test(dir)` runs the test cases offline, with a fixed clock and scripted HTTP answers.
4. `apps.try(dir, tool, input)` runs one read-only tool of the draft for real and records nothing. It reads the installed app's state only when the draft has the installed app's name and could be published under it. Otherwise it starts from an empty state. It never gets secret values, so a request that needs one fails.
5. `apps.publish(dir, { expected: revision })` makes the draft the active version, if `revision` is still the active one.

Publishing asks you first. The prompt shows the app's name, the version it replaces, a diff of `app.ts`, and anything the new version may reach that the old one could not: a new web origin, secret, or tool, or a tool that may now write or delete. When the new version may reach more, Caudra asks even if your [permission rules](/docs/permissions/) allow the call. Rolling back to a version that may reach more asks the same way.

Each published version is a revision, named by a digest of its files. Publishing fails when another revision became active since the agent read the app, so two sessions cannot overwrite each other. `apps.rollback(name, revision)` makes an earlier revision active again. It fails when another revision became active after you answered, or when the earlier revision expects an older state version than the app's state has.

## Call an app

Each published app is a namespace in the `code` tool, named after the app. Its tools are async methods with TypeScript types generated from their input schemas, so the agent sees what each tool accepts.

The management namespace `apps` has these calls:

| Call | What it does |
|---|---|
| `apps.list()` | The installed apps, with their revisions, tools, and what they may reach |
| `apps.checkout(name, revision?)` | Copies a revision into a scratch directory to edit |
| `apps.validate(dir)` | Type-checks a draft |
| `apps.test(dir)` | Runs a draft's test cases offline |
| `apps.try(dir, tool, input?)` | Runs a read-only tool of a draft once, recording nothing |
| `apps.publish(dir, { expected? })` | Makes a draft the active revision |
| `apps.rollback(name, revision)` | Makes an earlier revision active again |
| `apps.logs(name, { limit?, before? })` | The app's runs, newest first |
| `apps.call(name, tool, input?)` | Calls a tool by name |

An app cannot take a name that a builtin module or a connected [MCP server](/docs/mcp/) already uses. Publishing refuses such a name. If an MCP server with that name connects later, the server keeps the name, `apps.list()` marks the app as shadowed, and `apps.call` still reaches it.

## Permissions

Each tool call asks permission under the `code` tool, scoped to `app:<app>.<tool>`, for example `app:standup.add_note`. Your answer and your [permission rules](/docs/permissions/) apply to that scope.

A tool marked `read_only` in its header never writes state and sends only GET and HEAD requests. The engine enforces both. Plan mode and read-only sessions run only these app tools. They refuse publishing, rolling back, and every other app tool.

A snippet calls each app at the revision it saw when it started, and the prompt names that revision. If the app is published again or rolled back while the snippet runs, or before a resumed snippet continues, the call fails without running. A snippet never runs against code it was not written for.

## Secrets and the network

An app reaches only the origins its header lists under `uses.http`. An origin must use HTTPS. Plain HTTP is allowed only for `localhost`, names under `.localhost`, and loopback or private IP addresses. Requests to loopback and private addresses, `localhost` included, fail unless you set `allow_private_network = true` under `[apps]`. A URL with a user name or password in it always fails.

An app can send a secret it declares under `uses.secrets` in a request header, but it can never read the value. Caudra looks for the value in the session's [secrets](/docs/secrets/) first, then in `[agent.shell_env] set`, then in the environment Caudra started in. `apps.try` never sends secrets.

Caudra replaces each secret value a call sent with `[secret:NAME]` in that call's result, error, logs, and run log entry, and in the response headers and bodies the app reads. It also catches the value written as a JSON string. It matches the exact value only, so an app that encodes or transforms a secret can still reveal it.

## Limits

Each tool call runs in a fresh sandbox with its own limits. By default, a call may run for 30 seconds, use 64 MiB of memory, and make 1000 `ctx` calls, and an app may keep 16 MiB of state. Change them in the global [`[apps]`](/docs/configuration/#apps) table:

```toml
[apps]
wall_time_secs = 60
state_mb = 64
```

`[apps]` is global only. A project `.caudra/caudra.toml` that sets it fails to load, so a repository cannot raise the limits or open your private network.

A call that passes a limit fails with an error that names the limit, and none of its state writes apply.

## Run log

Caudra records every tool call in the app's run log: the tool, the revision, who called it, the outcome, and the HTTP requests it made. Ask the agent to read it with `apps.logs(name)`. A run still marked `started` is either still running or stopped before it finished. Its state writes did not apply, but the HTTP requests it sent may already have changed something upstream. Check the upstream service before you call the tool again.

## Storage

Published revisions live under `apps/` in the [state directory](/docs/configuration/#directory-layout). App state and run logs live in `caudra.db` in the same directory. Every session and project on the machine shares them.
