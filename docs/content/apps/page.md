---
title: "The Apps page"
description: "See every app's health, runs, and triggers in the web UI, and pause, roll back, or uninstall an app."
---

Open `Apps` in the sidebar to see the [apps](/docs/apps/) on this server, with or without a UI. With only `General`, look under `Workspace`.

If you have several [spaces](/docs/spaces/web/), the page lists the open space's own apps first, then apps shared with it. Choose `All spaces` for the full list at `/hub/apps`.

You can also run `Open Apps` in the command palette, choose `Manage apps` in the sidebar's [app launcher](/docs/apps/#open-an-app-ui), or choose `All apps` in the `Apps` section on [Home](/docs/serve/web-ui/#home).

Each app's card shows its [health](#health), its description, its current or last run, when its next trigger fires, and how many of its triggers are paused. `Open` shows the app's UI in a workspace tab. Click anywhere else on the card to open the app's own page at `/hub/apps/<name>`.

On Home, `Needs you` includes apps from every space. The folded `Apps` section includes apps in or shared with the open space and the spaces inside it.

## An app's page

An app's page starts with its health, its active revision, and when that revision became active. The buttons below them act on the app:

| Button | What it does |
| --- | --- |
| `Open UI` | Shows the app's UI in a workspace tab. Only an app with a UI has this button. |
| `Open in new browser tab` | Opens the app's own page at `/app/<name>`. Only an app with a UI has this button. |
| `Edit in a session` | Opens a `New session` tab whose message box starts a request to check the app out and change it. Finish the sentence and send it. |
| `Uninstall` | Removes the app, as [Uninstall an app](#uninstall-an-app) describes. |

The page updates as runs, triggers, bindings, and the app's health change, when a run passes its wall-time limit, and when a limited trigger's hour ends.

| Tab | What it shows |
|---|---|
| `Overview` | Each reason behind the app's health, with what to do about it. The connection or MCP server each role uses and whether it still works. How much of its state limit the app uses. The run in progress, the last finished run, and how the recent runs ended. |
| `Triggers` | Each trigger with its schedule in words or its webhook address, when it fires next, and when it last fired and how that ended. Its switch [pauses](#pause-triggers) it. `History` lists the trigger's occurrences, newest first, with the reason Caudra skipped, limited, or refused one. `View run` opens the run. |
| `Runs` | The [run log](/docs/apps/#run-log), newest first, 50 runs at a time, with `Load older` for the next 50. The buttons above it filter the loaded runs by status. Click a run to see who called it, how long it took, its revision, its error with the line in `app.ts`, its HTTP requests and connection calls, and its logs. |
| `Tools` | Each tool, marked `Read-only` or `Writes`, and `Destructive` when its header says its effects are hard to undo. `Run` takes an input as JSON, calls the tool, and shows its result. A tool that is not `read_only` asks you first in the same dialog as a call from the app's UI. The run log records the call as one from the web UI. |
| `Revisions` | The revisions Caudra keeps, up to 64, with when each was published and its state version. See [Revisions tab](#revisions-tab). |
| `Source` | Every file of a revision as a tree, and the file you pick, read-only, with syntax highlighting. See [Source tab](#source-tab). |

### Revisions tab

The `Revisions` tab compares each revision with another and rolls back to it:

- `Changes` lists the files a revision added, removed, or changed since the revision before it, with lines added and removed, and the diff of each.
- On a revision that is not active, `Active revision` compares it with the active one instead, which shows what rolling back would change.
- A file that the `Source` tab shows without its text has no line counts or diff. The total says how many files it did not compare.
- `Source` opens the revision on the `Source` tab.
- `Roll back` makes the revision active again, as [Roll back from the web](#roll-back-from-the-web) describes.

### Source tab

The `Source` tab shows the active revision until you pick another above the tree.

- The page address keeps the revision and file, so a reload or a link opens them again. When the address names a revision or file the app does not have, the tab says so and links to the active revision or `app.ts`.
- A file that is not text or is over 512 KiB shows without its text.
- The tab shows at most 4 MiB of text for one revision, taken in path order. A file that no longer fits shows without its text too.

## Ask the agent about app code

To ask the agent about part of an app's code, select lines on the `Source` tab, then do one of these:

- Press the `Add to` button over the selection.
- Choose `Add to session` from the right-click menu.
- Press the cite shortcut `Ctrl+Shift+L`, or `Cmd+Shift+L` on macOS.

The lines go to a session as a quote labelled with the app, the revision, the file, and the lines, such as `app standup@1a2b3c4d5e6f:app.ts:12-18`. The picker puts first the session you last chose for the app, then the sessions that ran, checked out, or published the app, the latest first. [Add to a session](/docs/serve/composer/#add-to-a-session) describes the picker. The page stays in front, and `Open chat` in the message that confirms the add opens the session.

## Health

An app shows the first health status that applies in the table below. Hover over the status for all reasons or open `Overview` for fixes.

| Health | What it means | What to do |
|---|---|---|
| `Failing` | The last finished run or the latest occurrence of a trigger failed or was refused. Unknown outcomes, dismissed runs, and `Needs setup:` refusals do not count. | Open the run to read the error, then ask the agent to fix the app. A failed run stops counting once a later run finishes without failing, and a failed occurrence once the trigger's next occurrence does. |
| `Outcome unknown` | The newest finished run sent a write that may or may not have reached the service. Or a run is still `started` more than a minute past the wall-time limit, with no final status. | Check the service before you run the tool again. Caudra never sends such a write again. For a run that never finished, `Dismiss run` on `Overview` records it as failed with an unknown outcome, and it stops counting. |
| `Needs setup` | Something the app declares is not usable. [When something an app needs goes away](#when-something-an-app-needs-goes-away) lists each reason. | Fix what the reason names, such as connecting the service again, then ask the agent to bind the role with `apps.bind`. |
| `Limited` | Within the last hour, Caudra recorded an occurrence of a trigger as limited, because the trigger had used up its [runs for the hour](/docs/apps/triggers/#runs-per-hour). | Wait for the hour to pass, or raise `trigger_runs_per_hour` under `[apps]`. |
| `Paused` | Every trigger the app declares is [paused](#pause-triggers). While some of its triggers still run, the app keeps its other health, and `Overview` lists each paused trigger. | Resume the triggers on the `Triggers` tab when you want them to run. |
| `OK` | None of the above | Nothing |

### Role status on Overview

On `Overview`, each role shows the state of its connection or MCP server:

| Status | Role | Meaning |
| --- | --- | --- |
| `Connected` | Connection | The connection works. |
| `Removed` | Connection | You deleted the connection. |
| `Signed in as someone else` | Connection | The connection now signs in as another user than the one the role was bound for. |
| `Bound for another revision` | Connection | The active revision declares the role differently. |
| `Removed` | MCP | The server is gone. |
| `Server disabled` | MCP | The server is disabled. |
| `Server changed since granted` | MCP | The server's definition changed. |
| `Unknown` | Either | The server cannot read your saved connections or your MCP config. |

## When something an app needs goes away

Caudra checks each app's bindings, saved connections, MCP servers, decision engine, and embedding endpoint. `Overview` lists each problem, even when a higher-priority [health status](#health) hides `Needs setup`.

| Reason | What to do |
|---|---|
| A role or messaging name has no binding for the active revision | Ask the agent to bind it with `apps.bind`, or to publish the app again. |
| A connection was removed from the [`Integrations`](/docs/integrations/) page, or now signs in as another user than the one the role was bound for | Connect the service again, then ask the agent to bind the role with `apps.bind`. |
| An MCP server was removed or disabled, or its definition changed since the role was granted it | Fix the server in `mcp.toml` or on the [MCP page](/docs/mcp/#manage-servers-from-the-web), then ask the agent to bind the role with `apps.bind`. |
| An MCP server needs a sign-in, refuses the account you signed in with, or did not start | Sign in, or check the server's status on the `MCP` page. |
| An MCP server no longer lists a granted tool, or now marks a tool granted as a read as one that writes | Ask the agent to bind the role again with `apps.bind`, so you can approve the tool as one that writes, or to publish again. |
| Your MCP config did not load, so Caudra cannot tell whether a server changed | Fix the error the `MCP` page shows. |
| The decision engine is not set up, has no key, or refused its key | Set up the engine or save a working key on the `Models` page. |
| The embedding endpoint is not set up, has no key, or refused its key | Set up the endpoint or save a working key on the `Models` page. |

While `caudra serve` runs, the Apps page, each app's page, and `Needs you` on [Home](/docs/serve/web-ui/#home) update as soon as an app's health or its reasons change. `apps.list()` returns the same `health` and `reasons`.

### Triggers while an app needs setup

Caudra holds a trigger back only when an [app dependency](#when-something-an-app-needs-goes-away) needs a fix from you.

```mermaid
flowchart TD
  A[Trigger ready to run] --> B{Setup requires a change?}
  B -->|no| C[Run goes ahead]
  B -->|yes, schedule| D[Occurrence refused]
  B -->|yes, webhook or commission end| E[Waits]
  E -->|cause fixed| C
  E -->|still blocked after 24 hours| D
```

- Lasting causes are a missing binding, a connection that went away, an MCP server that was removed, disabled, or changed, a granted MCP tool that is gone or now writes, and a decision engine or embedding endpoint that is not set up or has no key.
- A cause that may pass on its own, such as a server that did not start, lets the run go ahead. The run fails with that cause if it still holds.
- Caudra refuses a blocked schedule occurrence immediately. Its history entry starts with `Needs setup:`. The next occurrence checks again.
- For a webhook or [`on_commission_finished`](/docs/apps/triggers/#when-a-commissioned-turn-ends), Caudra checks again when dependencies change and at least every 5 minutes. It refuses an event still blocked 24 hours after recording it.
- An occurrence held back starts no run, does not count against the trigger's [runs for the hour](/docs/apps/triggers/#runs-per-hour), and does not make the app `Failing`.

### Health notifications

The server pushes a notice to your devices when an app turns `Failing` or `Needs setup` from any other health. The notice reaches the same devices as an app's own [notifications](/docs/apps/triggers/#notifications).

- The title is the app's name followed by `is failing` or `needs setup`. The text is the main reason.
- An app is not pushed again with the same health within 6 hours, unless it was `OK` in between.
- The server pushes nothing for what it finds when it starts, or for an app just installed.

## Pause triggers

The switch on a trigger in the `Triggers` tab pauses or resumes it. `Pause all` and `Resume all` act on every trigger of the app. A paused trigger starts no run:

| Occurrence | While paused |
| --- | --- |
| Schedule | Records nothing. When you resume it, nothing it missed runs. Caudra records the latest missed time as skipped, which stands for every earlier one, and the schedule continues from its next time. |
| Webhook delivery | Caudra checks the signature, then records the delivery as skipped. The sender gets `202 Accepted` with `"paused": true`. The same delivery sent again after you resume does not run. |
| End of a commissioned session's first turn | `on_commission_finished` does not run for it, and Caudra records the end as skipped. |
| Occurrence waiting to run when you paused | Ends as skipped. |

- A run that started before the pause runs to its end.
- A pause lasts across server restarts. It also lasts through a publish or a rollback to a revision that keeps the trigger. A revision without the trigger drops the pause.
- Sessions and the UI can still call the app's tools while its triggers are paused.

## Roll back from the web

`Roll back` on the `Revisions` tab asks you to confirm, then makes that revision active again. The app's state stays as it is.

- When the revision may reach more than the active one, such as a new web origin, a new write method, or a new connection, a second dialog shows what it gains. It also shows the connection each role would use with the methods it may send. Roll back only if you trust the revision with that access.
- If the app, its bindings, or what the dialog showed changes before you confirm, the page asks again.
- A deny rule in your global [permissions](/docs/permissions/) file that refuses rolling the app back from a session refuses it here too. An allow rule does not skip the dialogs.

The rollback fails, and the tab says why, in these cases:

- The revision expects an older state version than the app's state has.
- Caudra cannot bind one of the revision's roles to a connection.
- Another revision became active since the page read the app.

## Uninstall an app

`Uninstall` asks first, then removes the app for good. You cannot roll back to any of its revisions afterwards.

| Removed | Kept |
| --- | --- |
| Every revision, the app's state, run log, trigger history, and paused triggers | Your connections on the `Integrations` page |
| The bindings of its roles and messaging names | The sessions the app commissioned |
| Every `Always allow for this app` answer you gave its tools | |

- If the app was published again or rolled back since the page read it, the uninstall fails and the page reads the app again, so you can check it before you try again.
- An app that the agent publishes later under the same name starts with empty state.
