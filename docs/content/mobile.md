---
title: "Mobile app"
description: "Follow and steer sessions from your phone, and get a notification when a session needs you (experimental)."
---

The Caudra app signs in to a running [`caudra serve`](/docs/serve/) like a browser does. It lists the server's sessions, streams chats, answers permission requests and questions, and opens files, changes, and terminals. With push turned on, the server sends the phone a notification when a session asks for permission, waits for an answer, finishes its turn, or stops with an error.

The app is experimental. The Android app is in testing and not yet in an app store. The iOS app comes later.

## Pair a server

The app reaches the server at an address it can open, as another device would. Start the server on such an address, or turn on [Connect](/docs/connect/), then make a sign-in link on the server's machine:

```bash
caudra serve --bind 0.0.0.0
caudra serve pair
```

The app opens on **Pair a server** until it has a server. Tap **Scan QR code** and point the camera at the code that `caudra serve pair` or **Pair a device** shows, or paste the link into the field and tap **Sign in**. A link signs in one device, once, within 5 minutes, as [Another device](/docs/serve/#another-device) describes.

The app keeps its sign-in in the phone's encrypted storage. [Devices](/docs/serve/#devices) lists it as `Caudra app on Android`. **Sign out** in the app's settings signs the phone out and forgets the server. Signing the phone out in **Devices** works too, and the app then asks for a new link.

**Add server** pairs another server. A bar above the sessions switches between them.

## Addresses

After it signs in, the app asks the server for every address that reaches it: its addresses on local networks, its Tailscale addresses, and its connect address while connect is on. The server never lists loopback addresses. The app asks again each time it reaches the server.

When it starts, or after it lost the server, the app first tries the address that worked last. Then it tries the local and Tailscale addresses, waiting up to 3 seconds for each, and then the connect address, waiting up to 10 seconds. A phone paired at home therefore reaches the server through the relay when you leave, and reaches it directly again once it loses the relay. Linked nodes pick addresses the same way, as [Address fallback](/docs/connect/#address-fallback) describes.

## Use the app

- **Sessions.** The list updates as sessions start, work, and finish. Tap one to open its chat.
- **Chat.** Replies, reasoning, and tool cards stream as they run. Permission requests and questions open as sheets. While a turn runs, **Stop** ends it, and the composer queues a follow-up or guides the running turn.
- **Changes, Terminal.** The chat's header opens the files each turn changed, as diffs, and a terminal in the session's directory. A file in a tool card or in **Changes** opens in an editor.

## Push notifications (experimental)

Push is off by default, and a server on Windows cannot send it. Set `push` under `[experimental]` in the server's global `caudra.toml`, then restart `caudra serve`:

```toml
[experimental]
serve = true
push = true
```

When you pair a server that has push on, the app asks **Get session notifications?**. **Continue** subscribes the phone for that server, and **Not now** leaves it off. **Notifications** in the app's settings turns it on or off for each server later.

The server sends a notification when a session it runs, or a session of a [linked process](/docs/serve/#linked-processes-experimental):

- Asks for permission
- Waits for your answer
- Finishes its turn
- Stops with an error

When a turn ends while subagents or shell commands still run in the background, the finished notification waits until the last of them ends. If a new turn starts first, that turn's own end sends it.

The notification's title is the session's title. Tapping it opens that session's chat. The server sends none to a phone while the app is open and connected to it.

A device gets at most 6 notifications a minute, and the server drops the rest. When the push service answers that it is busy or failing, the server tries up to 4 times, waiting 5, 10, and then 20 seconds between tries, or as long as the push service asks, up to 1 hour. The push service keeps an undelivered notification for 1 day. A newer notification for the same session replaces one the phone has not received yet.

**Devices** shows which push service a phone uses, such as `Notifications through ntfy.sh`. Signing a phone out deletes its subscription. When the push service answers that the subscription is gone, the server deletes it too.

### Push services on Android

The Android app receives notifications through [UnifiedPush](https://unifiedpush.org/). It uses the UnifiedPush distributor installed on the phone, such as [ntfy](https://ntfy.sh/), Sunup, or NextPush. On a phone with Google Play services and no distributor, it uses its built-in distributor, which delivers through Firebase Cloud Messaging. On a phone with neither, the app says that notifications are unavailable.

With more than one distributor, **Change push service** in the app's settings picks another. **Send test notification** shows a notification on the phone without the server, to check that Android allows the app's notifications. Some distributors, ntfy among them, keep a connection open and need Android's battery optimization turned off to deliver while the phone sleeps.

### What the push service sees

The server sends each notification as [Web Push](https://www.rfc-editor.org/rfc/rfc8030), encrypted for the phone with a key that only the app holds ([RFC 8291](https://www.rfc-editor.org/rfc/rfc8291)). The title, the text, and the link to the session travel inside the encrypted part. The push service and the distributor see:

- The phone's subscription address, which identifies the app on that phone
- When each notification is sent, and its size
- A hash of the session ID, as the topic that lets a newer notification replace an older one
- The server's public signing key and `https://caudra.ai` as the contact, which [VAPID](https://www.rfc-editor.org/rfc/rfc8292) requires

The signing key lives in `serve/push/vapid.pk8` in the [state directory](/docs/configuration/#directory-layout), readable only by your user.

### Self-hosted push services

The server sends notifications only over HTTPS, and only to public addresses, so a signed-in device cannot point the server at a machine on your network. To use a ntfy server on your LAN or tailnet, allow private addresses in the global `caudra.toml`:

```toml
[push]
allow_private_endpoints = true
```

Loopback and link-local addresses stay refused. Only the global `caudra.toml` may set `[push]`, and a project file that sets it fails to load with an error that says so.
