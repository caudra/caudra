---
title: "The Apps page"
description: "See every app's health, runs, and triggers in the web UI, and pause, roll back, or uninstall an app."
---

**Apps** in the **Settings** menu, the command palette, or the list of [server pages](/docs/serve/web-ui/#server-pages) of the web UI opens `/hub/apps`, which lists every app on the server, with or without a UI. **All apps** on [Home](/docs/serve/web-ui/#home) opens it too. Each app shows its [health](#health), its description, its current or last run, when its next trigger fires, and how many of its triggers are paused. **Open** shows the app's UI in a workspace tab. Click anywhere on an app's card to open its own page at `/hub/apps/<name>`.

An app's page starts with its health, its active revision, and when that revision became active. The buttons below them act on the app:

- **Open UI** shows the UI in a workspace tab, and **Open in new browser tab** opens the app's own page at `/app/<name>`. Only an app with a UI has these two.
- **Edit in a session** opens a **New session** tab. Its message box starts a request to check the app out and change it. Finish the sentence and send it.
- **Uninstall** removes the app, as [Uninstall an app](#uninstall-an-app) describes.

The page updates as runs, triggers, bindings, and the app's [health](#health) change, and when a run passes its wall-time limit or a limited trigger's hour ends. Its tabs:

| Tab | What it shows |
|---|---|
| **Overview** | Each reason behind the app's health, with what to do about it. The connection or MCP server each role uses and whether it still works. How much of its state limit the app uses. The run in progress, the last finished run, and how the recent runs ended |
| **Triggers** | Each trigger with its schedule in words or its webhook address, when it fires next, and when it last fired and how that ended. Its switch [pauses](#pause-triggers) it. **History** lists the trigger's occurrences, newest first, with the reason Caudra skipped, limited, or refused one, and **View run** opens the run |
| **Runs** | The [run log](/docs/apps/#run-log), newest first, 50 runs at a time, with **Load older** for the next 50. The buttons above it filter the loaded runs by status. Click a run to see who called it, how long it took, its revision, its error with the line in `app.ts`, its HTTP requests and connection calls, and its logs |
| **Tools** | Each tool, marked **Read-only** or **Writes**, and **Destructive** when its header says its effects are hard to undo. **Run** takes an input as JSON, calls the tool, and shows its result. A tool that is not `read_only` asks you first in the same dialog as a call from the app's UI. The run log records the call as one from the web UI |
| **Revisions** | The revisions Caudra keeps, up to 64, with when each was published and its state version. **Changes** lists the files a revision added, removed, or changed since the revision before it, with lines added and removed, and the diff of each. A file the **Source** tab shows without its text has no line counts or diff, and the total says how many files it did not compare. On a revision that is not active, **Active revision** compares it with the active one instead, which shows what rolling back would change. **Source** opens the revision on the **Source** tab. **Roll back** makes one active again, as [Roll back from the web](#roll-back-from-the-web) describes |
| **Source** | Every file of a revision as a tree, and the file you pick, read-only, with syntax highlighting. It shows the active revision until you pick another above the tree. The page address keeps the revision and file, so a reload or a link opens them again. When the address names a revision or file the app does not have, the tab says so and links to the active revision or `app.ts`. A file that is not text or is over 512 KiB shows without its text. The tab shows at most 4 MiB of text for one revision, taken in path order, and a file that no longer fits shows without its text too |

To ask the agent about part of an app's code, select lines on the **Source** tab, then press the **Add to** button over the selection, choose **Add to session** from the right-click menu, or press the cite shortcut <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>L</kbd> (<kbd>Cmd</kbd>+<kbd>Shift</kbd>+<kbd>L</kbd> on macOS). The lines go to a session as a quote labelled with the app, the revision, the file, and the lines, such as `app standup@1a2b3c4d5e6f:app.ts:12-18`. After the session you chose for the app last, the sessions that ran, checked out, or published the app come first, the latest first. [Add to a session](/docs/serve/composer/#add-to-a-session) describes the picker. The page stays in front, and **Open chat** in the message that confirms the add opens the session.

Apps also show on [Home](/docs/serve/web-ui/#home). An app that needs you joins **Needs you**, and a folded **Apps** section lists every app.

## Health

An app's health is the first state in this list that any of its reasons gives it. Rest the pointer on the health to list every reason. **Overview** lists them with what to do.

| Health | What it means | What to do |
|---|---|---|
| **Failing** | The app's newest finished run failed or was refused, or the newest occurrence of a trigger failed or was refused | Open the run to read the error, then ask the agent to fix the app. A failed run stops counting once a later run finishes without failing, and a failed occurrence once the trigger's next occurrence does |
| **Outcome unknown** | The newest finished run sent a write that may or may not have reached the service. Or a run is still `started` more than a minute past the wall-time limit, because the process that ran it stopped before it recorded the end | Check the service before you run the tool again. Caudra never sends such a write again. For a run that never finished, **Dismiss run** on **Overview** records it as failed with an unknown outcome, and it stops counting |
| **Needs setup** | Something the app declares is not usable: a role or messaging name without a binding for the active revision, a connection or MCP server that changed or went away, or a decision engine that cannot answer. [When something an app needs goes away](#when-something-an-app-needs-goes-away) lists each reason | Fix what the reason names, such as connecting the service again, then ask the agent to bind the role with `apps.bind` |
| **Limited** | Within the last hour, Caudra recorded an occurrence of a trigger as limited, because the trigger had used up its [runs for the hour](/docs/apps/triggers/#schedules) | Wait for the hour to pass, or raise `trigger_runs_per_hour` under `[apps]` |
| **Paused** | Every trigger the app declares is [paused](#pause-triggers). While some of its triggers still run, the app keeps its other health, and **Overview** lists each paused trigger | Resume them on the **Triggers** tab when you want them to run |
| **OK** | None of the above | Nothing |

On **Overview**, each role shows its connection as **Connected**, **Removed** when you deleted the connection, **Signed in as someone else** when the connection now signs in as another user than the one the role was bound for, or **Bound for another revision** when the active revision declares the role differently. An MCP role shows **Removed** when its server is gone, **Server disabled**, or **Server changed since granted** when the server's definition changed. A role shows **Unknown** while the server cannot read your saved connections or your MCP config.

## When something an app needs goes away

Caudra checks what each app depends on: the bindings of its roles and messaging names, your saved connections, your MCP servers, and the decision engine. When one no longer holds, the app's health turns **Needs setup**, and **Overview** names the reason:

| Reason | What to do |
|---|---|
| A role or messaging name has no binding for the active revision | Ask the agent to bind it with `apps.bind`, or to publish the app again |
| A connection was removed from the [Integrations](/docs/integrations/) page, or now signs in as another user than the one the role was bound for | Connect the service again, then ask the agent to bind the role with `apps.bind` |
| An MCP server was removed or disabled, or its definition changed since the role was granted it | Fix the server in `mcp.toml` or on the [MCP page](/docs/mcp/#manage-servers-from-the-web), then ask the agent to bind the role with `apps.bind` |
| An MCP server needs a sign-in, refuses the account you signed in with, or did not start | Sign in, or check the server's status on the MCP page |
| An MCP server no longer lists a granted tool, or now marks a tool granted as a read as one that writes | Ask the agent to bind the role again with `apps.bind`, so you can approve the tool as one that writes, or to publish again |
| Your MCP config did not load, so Caudra cannot tell whether a server changed | Fix the error the MCP page shows |
| The decision engine is not set up, has no key, or refused its key | Set up the engine or save a working key on the Models page |

Before a trigger runs, Caudra checks the same things. It holds the run back only for a cause that lasts until you change something: a missing binding, a connection that went away, an MCP server that was removed, disabled, or changed, a granted MCP tool that is gone or now writes, or a decision engine with no endpoint or no key. A cause that may pass on its own, such as a server that did not start, lets the run go ahead, and the run fails with that cause if it still holds.

- A schedule occurrence that Caudra holds back ends as refused, with a history entry that starts with `Needs setup:`. The next occurrence checks again.
- A webhook delivery, or the end of a session that `on_commission_finished` would hear about, waits instead, because nothing sends it again. Caudra tries it again when something apps depend on changes, and at least every 5 minutes. A delivery still waiting 24 hours after Caudra recorded it ends as refused.

An occurrence held back starts no run, does not count against the trigger's [runs for the hour](/docs/apps/triggers/#schedules), and does not make the app **Failing**.

While `caudra serve` runs, the Apps page, each app's page, and **Needs you** on [Home](/docs/serve/web-ui/#home) update as soon as an app's health or its reasons change, such as when you remove a connection or set up the decision engine. `apps.list()` returns the same `health` and `reasons`.

The server pushes a notice to your devices when an app turns **Failing** or **Needs setup** from any other health. Its title is the app's name followed by `is failing` or `needs setup`, and its text is the main reason. An app is not pushed again with the same health within 6 hours, unless it was **OK** in between. The server pushes nothing for what it finds when it starts or for an app just installed. The notice reaches the same devices as an app's own [notifications](/docs/apps/triggers/#notifications).

## Pause triggers

The switch on a trigger in the **Triggers** tab pauses or resumes it. **Pause all** and **Resume all** act on every trigger of the app. A paused trigger starts no run:

- A paused schedule records nothing. When you resume it, nothing it missed runs. Caudra records the latest missed time as skipped, which stands for every earlier one, and the schedule continues from its next time.
- Caudra still checks the signature of a webhook delivery to a paused trigger, then records the delivery as skipped. The sender gets `202 Accepted` with `"paused": true`. Caudra keeps the delivery's key, so the same delivery sent again after you resume does not run.
- When a session that the paused trigger commissioned ends its first turn, `on_commission_finished` does not run for it. Caudra records the end as skipped.
- An occurrence that was waiting to run when you paused the trigger ends as skipped.

A run that started before the pause runs to its end. A pause lasts across server restarts. It also lasts through a publish or a rollback to a revision that keeps the trigger, and a revision without the trigger drops it. Sessions and the UI can still call the app's tools while its triggers are paused.

## Roll back from the web

**Roll back** on the **Revisions** tab asks you to confirm, then makes that revision active again. The app's state stays as it is. When the revision may reach more than the active one, such as a new web origin, a new write method, or a new connection, a second dialog shows what it gains and the connection each role would use with the methods it may send. Roll back only if you trust the revision with that access. If the app, its bindings, or what the dialog showed changes before you confirm, the page asks again.

A deny rule in your global [permissions](/docs/permissions/) file that refuses rolling the app back from a session refuses it here too. An allow rule does not skip the dialogs. The rollback also fails, and the tab says why, when the revision expects an older state version than the app's state has, when Caudra cannot bind one of its roles to a connection, or when another revision became active since the page read the app.

## Uninstall an app

**Uninstall** asks first, then removes the app for good. Caudra forgets every revision of the app, so you cannot roll back to one. It deletes the app's state, run log, trigger history, and paused triggers, the bindings of its roles and messaging names, and every **Always allow for this app** answer you gave its tools. Your connections on the Integrations page stay, and so do the sessions the app commissioned. If the app was published again or rolled back since the page read it, the uninstall fails and the page reads the app again, so you can check it before you try again. An app the agent publishes later under the same name starts with empty state.
