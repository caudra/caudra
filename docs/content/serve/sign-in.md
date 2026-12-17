---
title: "Sign-in and devices"
description: "Sign in to Caudra Serve on this machine and from other devices, and manage the signed-in browsers."
---

[Start the server](/docs/serve/#start-the-server) to get a link that signs in one browser, or pair [another device](#another-device).

```mermaid
stateDiagram-v2
  state "Sign-in link" as Link
  state "Signed in" as SignedIn
  state "Signed out" as SignedOut
  [*] --> Link : caudra serve or caudra serve pair
  Link --> SignedIn : a browser opens it within 5 minutes
  Link --> [*] : expires or is revoked
  SignedIn --> SignedOut : expiry, sign-out, or device limit
  SignedOut --> [*]
```

- The code after `#code=` works once within five minutes. Browsers omit the fragment from request URLs, so the code stays out of HTTP request lines and access logs. Browser history can still contain the link. Run `caudra serve` again for a fresh one.
- Opening the link, even in a tab already showing Caudra, exchanges the code for a device token and clears the code from the address bar. The browser keeps the token in local storage for this address and port. Caudra sets no sign-in cookie that other ports on the same host would receive.
- The browser stays signed in across server restarts until its sign-in expires or it is signed out. See [Devices](#devices) for limits and sign-out controls.

Each time a browser signs in, the server prints a line in its terminal that names the browser and the address it came from, such as `A browser signed in: Firefox on Android from 192.168.1.20:51432`. A line you did not cause means someone else used a link. Open [Devices](#devices), select `Sign out every device`, and sign in again with a fresh link.

Browsers keep site data, such as a service worker, per address. On a machine that other people log in to, a page that another user served at your server's address earlier can still run when you open it. Clear the browser's data for that address if someone else may have served there.

## Script access

Scripts send the server's secret as a bearer token instead of signing in. Every start makes a new secret. `serve.json` holds it, and only your user can read the file. On Linux and macOS, send the request over the socket:

```bash
state=~/.local/state/caudra
secret=$(jq -r .secret "$state/serve.json")
curl --unix-socket "$state/serve/socket" -H "Authorization: Bearer $secret" http://localhost/api/info
```

- The port takes the same request, as `http://127.0.0.1:22837/api/info`.
- Send exactly one space after `Bearer`.
- A request without a credential, or with a wrong one, gets `401 Unauthorized`.

## Another device

`caudra serve pair` signs in a phone or another computer. Use a [trusted network](/docs/serve/#ports-and-addresses) for plain HTTP.

1. Start the server on an address that the device reaches.
2. In another terminal on the server's machine, run `caudra serve pair`.
3. Scan the QR code with the device's camera, or open the link on the device.

```bash
caudra serve --bind 0.0.0.0
caudra serve pair
```

In a terminal, `caudra serve pair` shows a QR code, black on white, and the link under the interface it uses:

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

- Type a number to show that interface's code in place of the first. Press `Enter` or type `q` to quit.
- In a terminal, `caudra serve pair` waits for a device to sign in. It prints `A browser signed in: Firefox on Android from 192.168.1.30:51000`, with that device's browser and address, and exits.
- When the code expires first, it gets a new code and shows its QR code in place of the old one.
- When `Sign out every device` spends the code first, it says so and exits with code 1.
- Every link carries the same code, and the code works once, so only the first device that opens one of the links signs in. Run `caudra serve pair` again for the next device.
- When no server runs, it says so and exits with code 1.
- When the server listens on loopback only, or has no address that another device can reach, it prints the loopback link. On standard error, it says why no other device reaches the server and how to restart it on another address.

`--interface` shows one interface's code without asking, by name or address, such as `caudra serve pair --interface eth0`. A name or address that the server has no link at fails with code 1 and lists the interfaces it has. When output goes to a pipe or a file, `caudra serve pair` prints a line for each interface, or for the `--interface` one, with no QR code and no question:

```text
Open one of these links on the other device. A link signs in one device, once, within 5 minutes:
tailscale0: http://100.64.0.2:22837/#code=Vb2…
eth0: http://192.168.1.20:22837/#code=Vb2…
lo: http://127.0.0.1:22837/#code=Vb2…
```

### Interface order

`caudra serve pair` lists the interface a phone is most likely to reach first:

1. Tailscale
2. The address that the default route leaves from
3. Other private addresses
4. The rest
5. Bridges of containers and virtual machines, such as `docker0`, `br-…`, and `veth…`
6. Loopback, which works on the server's machine, and on another one through `ssh -L`

### Links in the startup block

A server started on an address beyond loopback prints a link for each interface except loopback when it starts, after its own link. The first other device then needs no `caudra serve pair`.

```text
Caudra server ready
  Local  http://127.0.0.1:22837/#code=Hk3…
  Links for other devices. Each signs in one device, once, within 5 minutes:
    tailscale0  http://100.64.0.2:22837/#code=Vb2…
    eth0        http://192.168.1.20:22837/#code=Vb2…
  Run caudra serve pair for another interface's QR code, or for a new link once a device used one of these.
  Warning: other devices reach this server over plain HTTP, …
```

- These links carry a code of their own, so signing in on the server's machine with its own link spends none of them.
- In a terminal, the first interface's QR code follows the links. A line then names `caudra serve pair` for another interface's code, and the plain HTTP warning ends the block. Output to a pipe or a file gets the block without a QR code, as above.
- On loopback only, the server shows no QR code, because no other device reaches it.
- In a terminal, the server redraws the block when a device signs in with one of its links, a link expires, or `Sign out every device` spends it. The used or expired link and its QR code give way to a line that says who signed in or that the link expired, and which command prints a new one. Once anything else prints below the block, the server prints that line under it instead.
- Output to a pipe or a file gets a line only for each sign-in, such as `A browser signed in: Firefox on Android from 192.168.1.30:51000`.

### Pair a device in the web UI

`Pair a device` in [Devices](#devices) gets a new code from the server each time it opens.

- It lists the interfaces by name and address, in the same order as `caudra serve pair`, and shows the chosen one's QR code and link, with a `Copy link` button and the time left until the code expires.
- The browser remembers the interface you choose, and starts with it next time if the server still has a link there.
- When no other device can reach the server, the dialog shows the loopback link with the same reason and advice as `caudra serve pair`.
- When a device signs in, the dialog names its browser and address, with `Pair another` for the next device and `Done` to close.
- When the code expires or `Sign out every device` spends it, the dialog says so and offers `New link`.

### Through a TLS proxy or Caudra Connect

Through a TLS proxy such as `tailscale serve`, open the proxy's address with the code from the link, such as `https://box.tailnet.ts.net/#code=Vb2…`. List the proxy's name in `allowed_hosts` and its origin in `allowed_origins`, as [`[serve]`](/docs/configuration/#serve) shows.

To reach the server from outside your networks without a VPN or an open port, use [Caudra Connect](/docs/connect/).

## Devices

`Devices` in the sidebar's `Settings` menu opens a [server page](/docs/serve/web-ui/#server-pages) listing signed-in browsers. The list updates on sign-in, sign-out, and expiry. The server keeps it in `serve/devices.json` in the [state directory](/docs/configuration/#directory-layout) across restarts. The file contains no usable sign-in tokens.

| Each browser shows | Details |
|---|---|
| Browser and system | Such as `Firefox on Android`, or `Caudra app on Android` for the [mobile app](/docs/mobile/) |
| Last used | To the hour |
| Connection | With an event stream or chat socket open, how it reaches the server, best first: `Direct`, `LAN`, `Tailscale`, `This machine`, or `Relay`, with QUIC or TCP, such as `LAN · TCP, Relay · QUIC`. With none open, the network of its latest request, such as `Last via Relay`, until the server restarts |
| `This device` | Marks the browser you use |
| `Details…` in its `⋯` menu | When it signed in, when it expires, and the HTTP version of each open connection |

| Action | Effect |
|---|---|
| `Pair a device` | Signs in another device, as [Another device](#another-device) describes |
| `Sign out` in a browser's `⋯` menu | Signs that browser out |
| `Sign out every device` in the `⋯` menu at the top of the page | Signs every browser out, including this one, and spends every sign-in link not yet opened. Use it when a link reached someone it should not have |

The `caudra connect` page beside `Devices` shows the status, setup steps, and address of [Caudra Connect](/docs/connect/#set-up).

What a sign-out does:

- The browser gets `401 Unauthorized` on its next request, and its chat and terminal sockets and its event stream close at once.
- Its sessions and terminals keep running in the server.
- A sign-in link that the browser got from `Pair a device` stops working.

Limits:

- Sign-in expires after 30 days without a request or 90 days after sign-in, whichever comes first. An open page sends requests. A chat socket, terminal socket, or [event stream](/docs/serve/events/) alone does not count as use.
- The server keeps at most 64 browsers. Signing in one more signs out the one unused longest.
- Only your user may read `serve/devices.json`. When it is a link, not a regular file of yours, or other users may read or write it, `caudra serve` exits with an error that names it.

When the server cannot write `serve/devices.json`:

- A sign-in fails with an error that says so.
- A sign-out takes effect at once. The error says the next successful sign-in or sign-out saves it too. Until then, the server removes the file so a restart signs everyone out. If removal fails, the sign-out lasts only until restart and the terminal says so.
- Until a save succeeds, `Devices` in every other browser lists each such browser as `Signed out, not saved`, with a warning. The warning says whether a restart would sign every browser out or sign that one back in, and asks you to check that the state directory is writable. `Retry` saves them all.
- A browser that signed itself out this way shows the sign-in page, since it is signed out all the same.

## Webhooks

`Webhooks` in the sidebar's `Settings` menu manages the tokens that let programs post [agent messages](/docs/messaging/) to the server, as [Webhooks and machine senders](/docs/messaging/programs/#webhooks-and-machine-senders) describes. A new token's secret shows once, in the dialog that creates it. `Inbox` in the same menu lists the messages that wait at the server and reviews held ones, as [The inbox in the web UI](/docs/messaging/web/#the-inbox-in-the-web-ui) describes.

## Browser notifications

A browser can show alerts from the server, even after you close the tab. To turn them on:

1. Open the web UI over HTTPS, such as its [Caudra Connect](/docs/connect/) address, or on localhost.
2. In `Settings`, select `Notifications`, then `Turn on browser notifications`.
3. Allow notifications when the browser asks. If you blocked them before, change the permission in the browser's settings for this site.

| Alert | Selecting it opens |
|---|---|
| A session needs input, finishes, or fails | The session |
| Something new waits in the [inbox](/docs/messaging/web/#the-inbox-in-the-web-ui) for your review | `Inbox` |

- The browser skips the alert when a Caudra tab on that origin has focus.
- Browsers do not receive [live progress cards](/docs/mobile/push/#live-progress-on-android).
- To stop alerts for this browser, select `Turn off browser notifications` on the same page, or sign this device out.
