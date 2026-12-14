---
title: "Push notifications (experimental)"
description: "Get a notification on your phone when a session needs you, and control what it shows and when."
---

When you pair a server that can send push notifications, the app asks **Get session notifications?**. **Continue** subscribes the phone for that server, and **Not now** leaves it off. **Notifications** in the app's settings turns it on or off for each server later.

The server sends a notification when a session it runs, or a session of a [linked process](/docs/serve/nodes/):

- Asks for permission
- Asks for a secret, such as an API token
- Waits for your answer
- Has a plan ready for review
- Waits for you in the [built-in browser](/docs/serve/browser/#co-drive-a-run)
- Finishes its turn
- Stops with an error

The server also sends one when something new waits for your review in the hub's [inbox](/docs/messaging/web/#the-inbox-in-the-web-ui), such as a held message, a commission to approve, or group work that content screening paused. It names the agent or group, or how many items wait, and never the text. Tapping it opens the app's [inbox](/docs/mobile/#inbox).

When a turn ends while subagents or shell commands still run in the background, the finished notification waits until the last of them ends. If a new turn starts first, that turn's own end sends it. If a linked session goes offline while the notification waits, the server keeps it for up to 15 minutes.

Tap a session alert to open the chat. The server skips session alerts while the app is connected, except when a session you follow finishes or fails. You can receive that alert as soon as you put the app in the background.

The public Android lock screen alert shows the session title, or **Caudra session** if there is none, and a generic message. A summary shows only counts. After you unlock, the app can use the first line of the prompt to name an untitled session. Expand the alert to see the command or question.

On Android 11 and later, with a screen lock and a verified HTTPS address for the paired server, you can deny a call, allow it once if the full operation and target fit, or pick from up to three answers. Android asks for your screen lock before sending. A notification shows one line, so it never allows a call whose command or input holds a line break or a tab. Tap the alert to open the chat for more choices, longer calls or sessions on linked machines, and [approve the call](/docs/mobile/#approve-a-call) there.

A device gets at most 6 permission requests, questions, and plans a minute, and at most 4 finished turns, errors, and summaries. The two counts are separate, so finished turns never hold back a request. When the push service answers that it is busy or failing, the server tries up to 4 times, waiting 5, 10, and then 20 seconds between tries, or as long as the push service asks, up to 1 hour. The push service keeps an undelivered alert for 1 day. A newer alert for the same session replaces one the phone has not received yet. The Android app [fetches the alerts it missed](#missed-alerts-on-android) from the server.

**Devices** shows which push service a phone uses, such as `Notifications through ntfy.sh`. Signing a phone out deletes its subscription. When the push service answers that the subscription is gone, the server deletes it too.

## Missed alerts on Android

A phone that is offline for hours can miss alerts, for example when the push service drops them or a newer alert replaces them before they arrive. The server keeps the last 64 alerts it sent each phone for 1 day. It keeps them in memory, so restarting `caudra serve` clears them.

The Android app asks each server with notifications on for the alerts it missed:

- 5 seconds after any notification arrives
- Every 15 minutes while the phone has a network connection

It shows each missed alert once, oldest first. It skips a permission request or question that was answered in the meantime, and closes its alert if the shade still shows it. Opening the app marks the server's alerts as seen without showing them, because the home screen lists every session that waits for you.

The app asks in the background only with a verified HTTPS address for the server, the same address the answer buttons on notifications need. For a server that the app reaches only over HTTP, missed alerts stay missed, and the home screen shows the sessions that wait for you when you open the app.

In the notification shade, each session has one alert for its latest permission request, question, or plan. A newer one replaces it, and a finished turn or error closes it. Finished turns and errors stack, up to the 3 newest per session. The app drops an alert that arrives twice, and never shows an older request in place of a newer one.

To see what reached the phone, run `adb logcat -s CaudraPush`. The app logs each alert with its number, its age in seconds, and whether it showed it, and each catch-up with how many alerts it found.

## Snooze, mute, and quiet hours

To silence one session, tap **Controls** in its chat's header, then **Notifications**. Snooze its alerts for 1 hour or until 8:00 the next morning, or mute them until you turn them back on. Each change offers **Undo**. A snoozed or muted session sends no alerts, including permission requests and questions. It stays on the home screen with a muted bell icon. Alerts held back during a snooze or mute are not sent when it ends, but a session that waits for you still shows under **Needs you**.

In **Settings**, choose **Quiet hours and finished turns** in a server's **⋮** menu to set **Quiet hours**, such as 22:00 to 07:00. During quiet hours, only permission requests, questions, and plans ready for review come through. Finished turns and errors wait, and arrive as one summary alert when quiet hours end. Quiet hours follow the phone's time zone. When you travel, the app moves them to the new zone the next time it connects.

**Finished turns** picks how the phone shows a session that finishes its turn:

- **With sound** alerts like any other notification.
- **Silently** puts the alert in the notification shade without sound or a banner. On Android, it uses the **Quiet session updates** channel. The iOS app does not offer it yet.
- **In one summary** collects every turn that finishes in the 15 minutes after the first, then sends one alert such as **3 sessions finished**. Tap it to open the home screen.

Outside quiet hours, an error alerts with sound whichever you pick. The server skips a summary while the app is open, and forgets the turns it collected for one when it restarts. Each device keeps its own settings on the server, and signing the phone out deletes them at once.

## Live progress on Android

With notifications on, a turn you start on the phone gets a progress card that updates even after you close the app. It shows the session state, running subagent and shell counts, and the todo list as steps when the agent keeps one, such as **Step 2 of 5** with that step's text. On Android 16, a list of up to 10 todos gets one bar segment per step. Sessions open in a terminal show the same progress. Tap **Follow** in another session's header to show its card. **Unpin** in the header or on the card stops updates, as does swiping the card away. Otherwise the card closes when the turn and its background work finish.

In **Settings**, under **Live progress**, turn off **Show progress of messages sent from this phone** to follow only the sessions you choose. **Counts only** hides todo text on the card. On Android 16, Android can promote the card to a Live Update with a status bar chip. If promotion is blocked, tap **Open live update settings** to allow it. Earlier versions show an ongoing notification.

## Push services on Android

The Android app receives notifications through Google or through a [UnifiedPush](https://unifiedpush.org/) distributor installed on the phone, such as [ntfy](https://ntfy.sh/), Sunup, or NextPush. Google push delivers through Firebase Cloud Messaging, and the app offers it only when Google Play services is installed and enabled. A build made without Google push offers only distributors.

**Push service** in the app's settings lists the services this phone offers. When the app registers, it uses:

1. The service you chose, while the phone still offers it.
2. Otherwise the only installed distributor.
3. With several distributors, the one you pick when the app asks.
4. Google, when no distributor is installed.

On a phone with none of these, the app says that notifications are unavailable. Choosing another service registers the phone again with each server that has notifications on. When the chosen distributor is uninstalled, the app picks again in the same order. Some distributors, ntfy among them, need Android's battery optimization turned off to deliver while the phone sleeps.

## Check notifications

On Android, tap **Check notifications** under a paired server. The check tests each step between the server and the phone, then sends a test notification and waits up to 60 seconds for it to arrive:

| Step | Passes when |
|---|---|
| Notification permission | Caudra may post notifications. |
| Session alerts | The **Sessions** notification category is on. |
| Push service | A service is selected and installed. For Google, Google Play services is enabled. |
| Background delivery | Android lets the distributor run in the background. This step only warns, and Google skips it. |
| Phone registration | The phone holds a subscription from the push service. |
| Server subscription | The server holds that same subscription. |
| Test notification | The test arrives, and the step shows how long it took. |
| Missed alerts | The server keeps the alerts this phone misses, and the app can fetch them in the background. Without an HTTPS address for the server, this step only warns. |

An older `caudra serve` cannot report the subscription it holds, mark its test, or keep missed alerts. The check skips those steps and only sends the test.

With Google, **Phone registration** fails while Google Play services has not answered. When Google Play services refuses to register the phone, the step shows its error code, such as `PHONE_REGISTRATION_ERROR`.

A failed step offers a fix, such as **Open notification settings** or **Register again**, and the check skips the steps after it. **Run again** repeats the check. The test also shows as an alert in the notification shade.

On iOS, tap **Send test notification** under a paired server. **Last accepted** shows when the push service accepted the test, and the phone should show the alert shortly.

## What the push service sees

The server sends each notification as [Web Push](https://www.rfc-editor.org/rfc/rfc8030), encrypted for the phone with a key that only the app holds ([RFC 8291](https://www.rfc-editor.org/rfc/rfc8291)). The session name, alert text, and link travel inside the encrypted part. Depending on the alert, it can also contain the command (up to 180 characters) and its target, the question and its options, or the first line of the reply and change counts. The push service and the distributor see:

- The phone's subscription address, which identifies the app on that phone
- When each notification is sent, and its size
- The `Topic` header, a hash that lets a newer push replace an undelivered one. Live progress uses a different topic from alerts for the same session
- Delivery headers such as `Urgency` and `TTL`, which says how long the service can keep the message
- The server's public signing key and `https://caudra.ai` as the contact, which [VAPID](https://www.rfc-editor.org/rfc/rfc8292) requires

Frequent live updates reveal when work happens, even though the service sees only ciphertext for the session state and todo text. **Counts only** changes what the phone displays, not what the push service sees.

The signing key lives in `serve/push/vapid.pk8` in the [state directory](/docs/configuration/#directory-layout), readable only by your user.

## Self-hosted push services

The server sends notifications only over HTTPS, and only to public addresses, so a signed-in device cannot point the server at a machine on your network. To use a ntfy server on your LAN or tailnet, allow private addresses in the global `caudra.toml`:

```toml
[push]
allow_private_endpoints = true
```

Loopback and link-local addresses stay refused. Only the global `caudra.toml` may set `[push]`, and a project file that sets it fails to load with an error that says so.
