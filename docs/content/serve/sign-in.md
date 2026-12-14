---
title: "Sign-in and devices"
description: "Sign in to Caudra Serve on this machine and from other devices, and manage the signed-in browsers."
---

When the server starts, it prints a link that signs in one browser, as [Start the server](/docs/serve/#start-the-server) shows. [Another device](#another-device) covers signing in from a phone or another computer.

The link carries a one-time sign-in code after `#code=`. A browser never sends that part of a link, so the code stays out of request lines and logs. The page trades the code for a device token, keeps the token in the browser's local storage for this address and port, and removes the code from the address bar. It does the same when you paste a link into a tab that already shows the page. Your browser's history may keep the link, but a code works once and only for five minutes. After that, run `caudra serve` again for a fresh link.

Each time a browser signs in, the server prints a line in its terminal that names the browser and the address it came from, such as `A browser signed in: Firefox on Android from 192.168.1.20:51432`. A line you did not cause means someone else used a link: open [Devices](#devices), select **Sign out every device**, and sign in again with a fresh link.

A browser stays signed in, across restarts of the server, until it goes unused for 30 days, 90 days pass since it signed in, or you [sign it out](#devices). Only requests count as use. An open page sends them, but an open chat or terminal socket or [event stream](/docs/serve/events/) alone does not, and each closes when its browser's sign-in ends. The server sets no cookie, because a browser sends the cookies of a host to every port on it, including pages that other local servers serve.

Browsers keep site data, such as a service worker, per address. On a machine that other people log in to, a page another user served at your server's address before you can still run when you open it. Clear the browser's data for that address if someone else may have served there.

Scripts send the server's secret as a bearer token instead. Every start makes a new secret. `serve.json` holds it, and only your user can read the file. On Linux and macOS, send the request over the socket:

```bash
state=~/.local/state/caudra
secret=$(jq -r .secret "$state/serve.json")
curl --unix-socket "$state/serve/socket" -H "Authorization: Bearer $secret" http://localhost/api/info
```

The port takes the same request, as `http://127.0.0.1:22837/api/info`. Send exactly one space after `Bearer`.

A request without a credential, or with a wrong one, gets `401 Unauthorized`.

## Another device

To sign in a phone or another computer, start the server on an address that device reaches, then run `caudra serve pair` on the server's machine:

```bash
caudra serve --bind 0.0.0.0
caudra serve pair
```

In a terminal, it shows a QR code, black on white, that a phone's camera opens, and the link under the interface it uses:

```text
Scan this code with the other device, or open the link there. The link signs in one device, once, within 5 minutes:
tailscale0 (100.64.0.2): http://100.64.0.2:22837/#code=Vb2…
█▀▀▀▀▀█ ▄▀ █ █▀▀▀▀▀█
…
* 1) tailscale0  100.64.0.2
  2) eth0        192.168.1.20
  3) lo          127.0.0.1
Type a number to show another interface's code, or press Enter to quit:
```

Type a number to show that interface's code in place of the first, and press Enter or type `q` to quit.

In a terminal, `caudra serve pair` waits for its code until you press Enter. When a device signs in with it, it prints `A browser signed in: Firefox on Android from 192.168.1.30:51000`, with that device's browser and address, and exits. When the code expires first, it asks the server for a new one and shows its QR code in place of the old one. When **Sign out every device** spends the code first, it says so and exits with code 1.

`--interface` shows one interface's code without asking, by name or address, such as `caudra serve pair --interface eth0`. A name or address the server has no link at fails with code 1 and lists the interfaces it has. Output to a pipe or a file gets a line for each interface, or for the `--interface` one, with no QR code and no question:

```text
Open one of these links on the other device. A link signs in one device, once, within 5 minutes:
tailscale0: http://100.64.0.2:22837/#code=Vb2…
eth0: http://192.168.1.20:22837/#code=Vb2…
lo: http://127.0.0.1:22837/#code=Vb2…
```

The first interface is the one a phone most likely reaches. Tailscale comes first, then the address the default route leaves from, then other private addresses, then the rest. Bridges of containers and virtual machines, such as `docker0`, `br-…` and `veth…`, come next, and loopback comes last. Loopback works on the server's machine, and on another one through `ssh -L`.

It asks the running server for a sign-in code, as a second `caudra serve` does, and every link carries that code. The code works once, so only the first device that opens one of the links signs in. Run `caudra serve pair` again for the next device. When no server runs, it says so and exits with code 1. When the server listens on loopback only, or has no address another device can reach, it prints the loopback link and, on standard error, why no other device reaches the server and how to restart it on another address.

A server started on an address beyond loopback prints a line for each interface but loopback when it starts, after its own link, so the first other device needs no `caudra serve pair`. Those links carry a code of their own, so signing in on the server's machine with its own link spends none of them. In a terminal, the first interface's QR code follows. A line then names `caudra serve pair` for another interface's code, and the plain HTTP warning ends the block. On loopback only, the server shows no QR code, because no other device reaches it. Output to a pipe or a file gets the block without a QR code:

```text
Caudra server ready
  Local  http://127.0.0.1:22837/#code=Hk3…
  Links for other devices. Each signs in one device, once, within 5 minutes:
    tailscale0  http://100.64.0.2:22837/#code=Vb2…
    eth0        http://192.168.1.20:22837/#code=Vb2…
  Run caudra serve pair for another interface's QR code, or for a new link once a device used one of these.
  Warning: other devices reach this server over plain HTTP, …
```

In a terminal, the server redraws this block when a device signs in with one of its links, or a link expires or **Sign out every device** spends it. The used or expired link and its QR code give way to a line that says who signed in, or that the link expired, and which command prints a new one. Once anything else prints below the block, the server prints that line under it instead. Output to a pipe or a file gets a line only for each sign-in, such as `A browser signed in: Firefox on Android from 192.168.1.30:51000`.

**Pair a device** in [Devices](#devices) asks the server for a new code each time it opens. It lists the interfaces by name and address, in the same order, and shows the chosen one's QR code and link, with a **Copy link** button and the time left until the code expires. The browser remembers the interface you choose, and starts with it the next time if the server still has a link there. When no other device can reach the server, the dialog shows the loopback link with the same reason and advice as `caudra serve pair`. When a device signs in with the code, the dialog names its browser and address, with **Pair another** for the next device and **Done** to close. When the code expires or **Sign out every device** spends it, the dialog says so and offers **New link**.

Through a TLS proxy, such as `tailscale serve`, open the proxy's address with the code from the link instead, such as `https://box.tailnet.ts.net/#code=Vb2…`, and list the proxy's name in `allowed_hosts` and its origin in `allowed_origins`, as [`[serve]`](/docs/configuration/#serve) shows.

To reach the server from outside your networks without a VPN or an open port, use [Caudra Connect](/docs/connect/).

## Devices

**Devices** in the sidebar's **Settings** menu opens a [server page](/docs/serve/web-ui/#server-pages) that lists the browsers signed in to the server, each with its browser and system, such as `Firefox on Android`, or `Caudra app on Android` for the [mobile app](/docs/mobile/), and when it was last used, to the hour. A browser or phone with an event stream or chat socket open shows how it reaches the server, best first: **Direct**, **LAN**, **Tailscale**, **This machine**, or **Relay**, with QUIC or TCP, such as `LAN · TCP, Relay · QUIC`. One with none open shows the network of its latest request, such as `Last via Relay`, until the server restarts. **Details…** in a browser's **⋯** menu adds when it signed in, when it expires, and the HTTP version of each open connection. The browser you use is marked **This device**. The **caudra connect** page beside it shows the status, setup steps, and address of [Caudra Connect](/docs/connect/#set-up). The list updates when a browser signs in, signs out, or expires. **Pair a device** signs in another device, as [Another device](#another-device) describes. **Sign out** in a browser's **⋯** menu signs it out, and **Sign out every device**, in the **⋯** menu at the top of the page, signs every browser out, including this one. A browser that is signed out gets `401 Unauthorized` on its next request, and its chat and terminal sockets and its event stream close at once. Its sessions and terminals keep running in the server. A sign-in link that a browser got from **Pair a device** stops working once that browser is signed out. Signing every browser out also spends every sign-in link not yet opened. Use it when a link reached someone it should not have.

The server keeps each browser's record in `serve/devices.json` in the [state directory](/docs/configuration/#directory-layout), across restarts. The record holds a hash of the browser's token rather than the token, so the file does not sign anyone in. Only your user may read the file. When it is a link, not a regular file of yours, or other users may read or write it, `caudra serve` exits with an error that names it. A browser that goes unused for 30 days, or signed in 90 days ago, is signed out then. The server keeps at most 64 browsers, and signing in one more signs out the one unused longest. When the server cannot write the file, a sign-in fails with an error that says so. A sign-out still takes effect at once, and its error says that the server saves it with the next sign-out or sign-in it manages to save. Until then the server removes the file, so a restart signs every browser out rather than signing that one back in. When it cannot remove the file either, the sign-out holds only until the server restarts, and the server's terminal says so. Until a save succeeds, **Devices** in every other browser lists each such browser as **Signed out, not saved**, with a warning. The warning says whether a restart would sign every browser out or sign that one back in, and asks you to check that the state directory is writable. A **Retry** button saves them all. A browser that signed itself out this way shows the sign-in page, since it is signed out all the same.

## Webhooks {#webhooks-experimental}

**Webhooks** in the sidebar's **Settings** menu manages the tokens that let programs post [agent messages](/docs/messaging/) to the server, as [Webhooks and machine senders](/docs/messaging/programs/#webhooks-and-machine-senders) describes. A new token's secret shows once, in the dialog that creates it. **Inbox** in the same menu lists the messages that wait at the server and reviews held ones, as [The inbox in the web UI](/docs/messaging/web/#the-inbox-in-the-web-ui) describes.

## Browser notifications {#browser-notifications-experimental}

Open the web UI over HTTPS, such as its [Caudra Connect](/docs/connect/) address, or on localhost. In **Settings**, select **Notifications**, then **Turn on browser notifications**, and allow notifications when the browser asks. If you previously blocked them, change the permission in the browser settings for this site.

The browser's service worker shows alerts when a session needs input, finishes, or fails, and when something new waits in the [inbox](/docs/messaging/web/#the-inbox-in-the-web-ui) for your review, even after you close the tab. It skips the alert when a Caudra tab on that origin has focus. Browsers do not receive [live progress cards](/docs/mobile/push/#live-progress-on-android). Select an alert to open its session, or **Inbox** for a review alert. To stop alerts for this browser, select **Turn off browser notifications** on the same page or sign this device out.
