---
title: "Push notifications"
description: "Get a notification on your phone when a session needs you, and control what it shows and when."
---

`caudra serve` uses your phone's push service to notify you when a session needs you.

```mermaid
flowchart LR
  Server[caudra serve] -->|encrypted Web Push| Service[Push service<br/>Google or a UnifiedPush distributor]
  Service -->|notification| Phone[Caudra app]
  Phone -->|fetch missed alerts and send answers over HTTPS| Server
```

The push service cannot read [the alert's contents](#what-the-push-service-sees). The Android app fetches missed alerts and sends answers straight to the server.

## Turn notifications on

When you pair a server that can send push notifications, the app asks `Get session notifications?`. `Continue` subscribes the phone for that server, and `Not now` leaves notifications off. `Notifications` in the app's settings turns them on or off for each server later.

## What sends a notification

Session alerts cover the server and its [linked processes](/docs/serve/nodes/). The alert names the session and says one of these:

- `Asks for permission`
- `Asks for a secret`, such as an API token
- `Waits for your answer`
- `Plan ready for review`
- `Waits for you in the browser`, from the [built-in browser](/docs/serve/browser/#co-drive-a-run)
- `Waits for you on a computer`, from a [computer](/docs/computers/#agents) run or handoff on the server's own machine
- `Finished its turn`
- `Stopped with an error`

`Waits for your review` means the hub's [inbox](/docs/messaging/web/#the-inbox-in-the-web-ui) has a new item, such as a held message, a commission to approve, or group work that content screening paused. The alert names the agent or group, or counts the items, without showing the text. Tap it to open the app's [inbox](/docs/mobile/#inbox).

- When a turn ends while subagents or shell commands still run in the background, the finished notification waits until the last of them ends. If a new turn starts first, that turn's own end sends it.
- If a linked session goes offline while the notification waits, the server keeps it for up to 15 minutes.
- The server skips session alerts while the app is connected, except when a session you follow finishes or fails. You can receive that alert as soon as you put the app in the background.
- Tap a session alert to open the chat.

The public Android lock screen alert shows the session title, or `Caudra session` if there is none, and a generic message. A summary shows only counts. After you unlock, the app can use the first line of the prompt to name an untitled session. Expand the alert to see the command or question.

## Answer from a notification

On Android, you can answer a permission request or a question from its notification. This needs Android 11 or later, a screen lock, and a verified HTTPS address for the paired server.

- Deny a call.
- Allow a call once, if the full operation and target fit.
- Pick from up to three answers to a question.

Android asks for your screen lock before sending. A notification shows one line, so it never allows a call whose command or input holds a line break or a tab. Tap the alert to open the chat for more choices, for longer calls, or for sessions on linked machines, and [approve the call](/docs/mobile/#approve-a-call) there.

## Delivery limits

The server limits alerts per device and retries when the push service is busy or fails. The per-minute limits are separate, so finished turns never hold back a request.

| Limit | Value |
| --- | --- |
| Permission and secret requests, questions, plans, inbox reviews, and browser waits | At most 6 a minute |
| Finished turns, errors, app alerts, and summaries | At most 4 a minute |
| How long the push service keeps an undelivered alert | 1 day |

A newer alert for the same session replaces one the phone has not received yet. The Android app [fetches the alerts it missed](#missed-alerts-on-android) from the server.

`Devices` shows which push service a phone uses, such as `Notifications through ntfy.sh`. Signing a phone out deletes its subscription. When the push service answers that the subscription is gone, the server deletes it too.

## Missed alerts on Android

A phone that is offline for hours can miss alerts, for example when the push service drops them or a newer alert replaces them before they arrive. The server keeps the last 64 alerts it sent each phone for 1 day. Restarting `caudra serve` clears them.

When online, the app checks for missed alerts after a notification arrives and periodically in the background for each server with notifications on and a verified HTTPS address. On HTTP alone, open the app to see waiting sessions on the home screen.

- The app shows missed alerts once, oldest first. It skips answered permission requests and questions and closes their alerts.
- Opening the app marks the server's alerts as seen without showing them.

The notification shade keeps alerts per session:

| Alert | In the notification shade |
| --- | --- |
| Permission request, question, or plan | One alert per session, for the latest. A newer one replaces it, and a finished turn or error closes it |
| Finished turn or error | Stacks, up to the 3 newest per session |
| An alert that arrives twice | Dropped. The app never shows an older request in place of a newer one |

To see what reached the phone, run `adb logcat -s CaudraPush`. The app logs each alert with its number, its age in seconds, and whether it showed it, and each catch-up with how many alerts it found.

## Snooze, mute, and quiet hours

Snooze and mute silence one session, and quiet hours and `Finished turns` set what reaches the phone from every session of a server.

```mermaid
flowchart TD
  Alert[Session alert] --> Held{Session snoozed or muted?}
  Held -->|yes| Drop[Not sent]
  Held -->|no| Ask{Needs you?}
  Ask -->|yes| Sent[Sent]
  Ask -->|no| Quiet{Quiet hours?}
  Quiet -->|yes| Later[One summary when quiet hours end]
  Quiet -->|no| Error{An error?}
  Error -->|yes| Sent
  Error -->|no, a finished turn| Pick{Finished turns}
  Pick -->|With sound| Sent
  Pick -->|Silently| Silent[Sent without sound]
  Pick -->|In one summary| Digest[One summary 15 minutes after the first]
```

Permission and secret requests, questions, plans ready for review, and waits in the built-in browser come through at any hour unless you snooze or mute the session.

To silence one session, tap `Controls` in its chat's header, then `Notifications`. Each change offers `Undo`.

| Choice | Lasts |
| --- | --- |
| `Snooze for 1 hour` | 1 hour |
| `Snooze until tomorrow morning` | Until 08:00 the next morning |
| `Mute` | Until you choose `Turn notifications back on` |

A snoozed or muted session sends no alerts, including permission requests and questions, and stays on the home screen with a muted bell icon. Alerts held back are not sent when the snooze or mute ends, but a session that waits for you still shows under `Needs you`.

To set `Quiet hours`, such as 22:00 to 07:00, open `Settings`, tap the server, then choose `Quiet hours and finished turns`. Finished turns and errors wait during quiet hours, and arrive as one summary alert when quiet hours end. Quiet hours follow the phone's time zone. When you travel, the app moves them to the new zone the next time it connects.

`Finished turns` picks how the phone shows a session that finishes its turn:

| Choice | What the phone shows |
| --- | --- |
| `With sound` | An alert like any other notification |
| `Silently` | An alert in the notification shade without sound or a banner (Android only, `Quiet session updates` channel) |
| `In one summary` | One alert for turns finishing within 15 minutes of the first, such as `3 sessions finished`. Tap for the home screen |

- Outside quiet hours, an error alerts with sound whichever you pick.
- The server skips a summary while the app is open, and forgets the turns it collected for one when it restarts.
- Each device keeps its own settings on the server, and signing the phone out deletes them at once.

## Live progress on Android

With notifications on, a turn you start on the phone gets a progress card that updates even after you close the app.

- The card shows the session state, running subagent and shell counts, and the todo list as steps when the agent keeps one, such as `Step 2 of 5` with that step's text.
- On Android 16, a list of up to 10 todos gets one bar segment per step.
- Sessions open in a terminal show the same progress.
- Tap `Follow` in another session's header to show its card.
- `Unpin` in the header or on the card stops updates, as does swiping the card away. Otherwise the card closes when the turn and its background work finish.

On Android 16, Android can promote the card to a Live Update with a status bar chip. Earlier versions show an ongoing notification. `Live progress` under `Settings` > `Notifications` holds these controls:

| Control | What it does |
| --- | --- |
| `Show progress of messages sent from this phone` | Turn it off to follow only the sessions you choose |
| `Counts only` | Hides todo text on the card |
| `Open live update settings` | Allows promotion to a Live Update when Android blocks it |

## Push services on Android

The Android app receives notifications through Google or through a [UnifiedPush](https://unifiedpush.org/) distributor installed on the phone, such as [ntfy](https://ntfy.sh/), Sunup, or NextPush. Google push delivers through Firebase Cloud Messaging. The app offers Google only when Google Play services is installed and enabled. A build made without Google push offers only distributors.

`Push service` in the app's settings lists the services this phone offers. When the app registers, it uses:

1. The service you chose, while the phone still offers it.
2. Otherwise the only installed distributor.
3. With several distributors, the one you pick when the app asks.
4. Google, when no distributor is installed.

- On a phone with none of these, the app says that notifications are unavailable.
- Choosing another service registers the phone again with each server that has notifications on.
- When the chosen distributor is uninstalled, the app picks again in the same order.
- Some distributors, ntfy among them, need Android's battery optimization turned off to deliver while the phone sleeps.

## Check notifications

On Android, tap `Check notifications` under a paired server. The check tests each step between the server and the phone, then sends a test notification and waits up to 60 seconds for it to arrive:

| Step | Passes when |
|---|---|
| Notification permission | Caudra may post notifications. |
| Session alerts | The `Sessions` notification category is on. |
| Push service | A service is selected and installed. For Google, Google Play services is enabled. |
| Background delivery | Android lets the distributor run in the background. This step only warns, and Google skips it. |
| Phone registration | The phone holds a subscription from the push service. |
| Server subscription | The server holds that same subscription. |
| Test notification | The test arrives, and the step shows how long it took. |
| Missed alerts | The server keeps missed alerts and the app can fetch them in the background. Missing HTTPS only triggers a warning. |

- A failed step offers a fix, such as `Open notification settings` or `Register again`, and the check skips the steps after it. `Run again` repeats the check.
- The test also shows as an alert in the notification shade.
- With Google, `Phone registration` fails while Google Play services has not answered. When Google Play services refuses to register the phone, the step shows its error code, such as `PHONE_REGISTRATION_ERROR`.
- An older `caudra serve` cannot report the subscription it holds, mark its test, or keep missed alerts. The check skips those steps and only sends the test.

On iOS, tap `Send test notification` under a paired server. `Last accepted` shows when the push service accepted the test, and the alert follows on the phone.

## What the push service sees

The server sends each notification as [Web Push](https://www.rfc-editor.org/rfc/rfc8030), encrypted for the phone with a key that only the app holds ([RFC 8291](https://www.rfc-editor.org/rfc/rfc8291)).

Only the app can read the session name, alert text, and link. Depending on the alert, the encrypted content also includes the command (up to 180 characters) and target, the question and options, the first reply line and change counts, or the session state and todo text.

| Visible to the push service and distributor | What it reveals |
| --- | --- |
| Subscription address | The app on a specific phone |
| Delivery details | Time and size of each notification |
| `Topic` | Which undelivered alert a newer one replaces. Live progress has a separate topic for the same session |
| `Urgency` and `TTL` | Priority and how long the service can keep the message |
| [VAPID](https://www.rfc-editor.org/rfc/rfc8292) | The server's public signing key and `https://caudra.ai` as the required contact |

Frequent live updates reveal when work happens. `Counts only` changes what the phone displays, not what the push service sees.

Only your user can read the private signing key.

## Self-hosted push services

The server sends notifications only over HTTPS, and only to public addresses, so a signed-in device cannot point the server at a machine on your network. To use a ntfy server on your LAN or tailnet, allow private addresses in the global `caudra.toml`:

```toml
[push]
allow_private_endpoints = true
```

Loopback and link-local addresses stay refused. Only the global `caudra.toml` may set `[push]`, and a project file that sets it fails to load with an error that says so.
