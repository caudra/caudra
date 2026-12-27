---
title: "Notifications"
description: "Know when a session finishes or needs your input."
---

The interactive TUI notifies you by default when a turn ends or a session needs input. These settings leave headless runs and ACP unchanged.

## Configure notifications {#configuration}

With `auto`, Caudra prefers native reporting for turns and prompts and checks the immediate terminal for OSC 7501 only without a native reporter.

```mermaid
flowchart TD
  Host{Native reporting?} -->|Herdr| H[Herdr status]
  Host -->|Orca| O[Orca status and unfocused alert]
  Host -->|None| Probe{OSC 7501 supported?}
  Probe -->|Yes| P[Persistent pane status]
  Probe -->|No| Legacy{Known OSC 9 terminal?}
  Legacy -->|Yes| Message[OSC 9 message]
  Legacy -->|No| Bell[Terminal bell]
```

Set `ui.notifications` in `~/.config/caudra/caudra.toml`:

```toml
[ui]
notifications = "auto"
```

| Value | Effect |
| --- | --- |
| `auto` (default) | Choose by terminal. Only this setting checks once for OSC 7501 and uses it when available. |
| `osc9` | Always send [OSC 9 messages](#legacy-notifications), whatever the terminal. |
| `bell` | Always send the terminal bell (BEL) without text. |
| `off` | Disable Caudra alerts. |

Native [Herdr](#herdr) and [Orca](#orca) status works with every setting, including `off`.

## Persistent pane status

With `auto` outside Herdr and Orca, a terminal that supports OSC 7501 gets one persistent status for the whole pane, without session or task trees. The first matching row wins. [Herdr](#herdr) and [Orca](#orca) read the same status.

| Priority | Status | Meaning |
| --- | --- | --- |
| 1 | `blocked` | You need to answer a permission prompt or question, approve a plan, review [held peer messages](/docs/messaging/#find-peers-and-review-messages), or finish signing in. Also when a [model provider](/docs/serve/chat/#model-provider-problems) has no quota left or has failed for two minutes. |
| 2 | `working` | Caudra has work left, including saving a permission choice or waiting for [autopilot](/docs/autopilot/) to decide. |
| 3 | `error` | A turn failed and you have not acknowledged it. |
| 4 | `done` | A turn finished and you have not acknowledged it. |
| 5 | `idle` | No work or unacknowledged outcome remains. A cancelled session returns here once its remaining work settles. |

- To acknowledge an outcome, interact with the session that produced it. Focus alone does not count.
- An open login picker reports `blocked` with kind `auth`. When autopilot leaves a decision to you, the kind is `permission` for a permission prompt or `question` for a question or plan.
- A model provider that does not answer has kind `provider`.
- Status text is fixed, except that it can name the model provider and the subagent waiting for it. It excludes prompts, responses, tool arguments, and error details. [OSC 9 previews](#legacy-notifications) can contain response text.
- The receiver decides what to display and whether to send a desktop notification. A multiplexer must support OSC 7501 itself. Caudra never forwards status to the outer terminal.

## Legacy notifications

Caudra suppresses OSC 9 messages and bells when it knows the terminal has focus.

- `auto` uses OSC 9 for Ghostty, iTerm2, Kitty, Warp, and WezTerm when it needs a legacy alert. Caudra recognises `TERM` values `xterm-ghostty` and `xterm-kitty` even when SSH drops `TERM_PROGRAM`.
- Unknown terminals get BEL. Terminal settings determine whether the bell sounds or shows a visual alert.
- Hook `notify()` calls and the end of autopilot always follow the legacy setting, even with OSC 7501, Herdr, or Orca status. They never become pane status updates.

| Event | OSC 9 message |
| --- | --- |
| Turn complete | Response preview up to 200 characters or `Agent turn complete` |
| Turn failed | `Agent stopped with an error` |
| Permission prompt | `Permission requested: <tool>` or `Permission requested` without a tool name |
| Authentication | `Authentication required` |
| Question | `Question requested` |
| Plan | `Plan ready` |
| Model provider does not answer | `<provider> has no quota left` or `<provider> keeps failing`, after `<subagent>: ` when a subagent waits. Sent once per problem. |
| [Hook](/docs/hooks/#handlers) calls `notify()` | `hook <name>: <text>` with up to 200 characters of text. The status bar flashes it too. |
| [Autopilot](/docs/autopilot/) leaves a decision to you | `Autopilot needs you: <kind>` with `permission`, `question`, or `plan`. No alert while autopilot decides. |
| Autopilot ends | `Autopilot ended: <reason>` with a reason such as `goal met` or `continuation limit reached`. Errors appear as `error`. |

Your operating system can save previews and hook notices in notification history. Caudra omits tool arguments, permission scopes, question bodies, plan content, autopilot reasoning, and error details. To keep messages out of that history, choose `bell` or `off`.

## tmux

In tmux, [legacy notifications](#legacy-notifications) need focus events and passthrough even for hidden panes.

1. Add these settings to `~/.tmux.conf`:

   ```tmux
   set -g focus-events on
   set -g allow-passthrough all
   ```

2. Reload the file or restart tmux.

With `allow-passthrough on`, tmux drops notifications when you switch windows because only visible panes have passthrough.

## Other terminal multiplexers

The multiplexer determines whether Caudra sees focus changes and how it sends [OSC 9 messages](#legacy-notifications).

| Multiplexer | Behaviour |
| --- | --- |
| GNU screen | Caudra wraps OSC 9 for screen. Alerts can appear even with focus because screen omits focus events. |
| Zellij | Caudra sends OSC 9 directly. |

## Herdr

When [native Herdr reporting](/docs/worktrees/#herdr-integration) is active, Herdr notifies you when the agent finishes or needs input.

- `auto` leaves turn and prompt alerts to Herdr and does not check for OSC 7501. Explicit `osc9` and `bell` settings still apply.
- Notices name the prompt, such as `Permission requested: shell`. Held peer messages show `Peer messages await approval`.
- Herdr shows finished and failed turns as idle. It has no separate done state.
- Over SSH without native reporting, the immediate receiver can still use [OSC 7501](#persistent-pane-status) if it supports it.

## Orca

[Orca](https://github.com/stablyai/orca) shows Caudra status through OSC 9999 and notifies you when the agent finishes or needs input.

A hidden remote tab can stay on `working` because Orca stops reading its status. Caudra sends the current status again when focus returns.

- `auto` does not check for OSC 7501 inside Orca.
- With `auto`, an unfocused turn completion or prompt also rings the bell. Orca marks the tab unread. For desktop notices, enable `Terminal Bell` in Orca's notification settings.
- Explicit `osc9` and `bell` settings still apply. `off` stops the bell.
- Starting idle or quitting deliberately does not trigger a task completion notice.

| In Orca | What you see or can do |
| --- | --- |
| Agent | State, model, and blocking prompt label such as `Permission requested: shell`. Orca has no context usage field. |
| Saved session | Orca uses the reported `sessionId` to resume with `caudra --resume <id>`. |
| Sidebar | Running subagents appear as child rows with task IDs and descriptions. Click a child to open its chat or the agent row to return to the main chat. Caudra ignores unknown tasks and unsupported requests. |
| Windows or Orca without chat switching | Clicking only focuses the terminal. |
| Tab | Orca gets the [session title](/docs/sessions/#tab-names) from the window title. Status reports omit the title, prompt and response text, tool arguments, and error details. |

Multiplexer rules for Orca status:

- tmux requires `allow-passthrough on` or `all`. GNU screen also supports the wrapped status.
- Zellij drops OSC 9999, so Caudra sends no Orca status there.
- [Herdr](#herdr) inside Orca takes precedence.

## Focus on Windows

Caudra suppresses alerts while the Windows console reports focus. Until the first focus change, Caudra treats the terminal as unfocused, so explicit `bell` and `osc9` settings work.

OSC 7501 detection requires virtual terminal input, available in Windows Terminal. In the classic console host, `auto` falls back to [legacy notifications](#legacy-notifications).
