---
title: "Caudra Connect"
description: "Reach Caudra Serve and link nodes to it from anywhere through a relay that sees only encrypted traffic."
---

`caudra connect` gives a running [`caudra serve`](/docs/serve/) an HTTPS address of its own, such as `https://k7q2mz4xnv5r3tbw6hjd2cpgea.quiet-otter-7f3k.eu.d.caudra.net`, that works from anywhere. Browsers sign in there, and [linked nodes and TUIs](/docs/serve/nodes/) reach the server there when they are away from its network. The server opens one connection out to a relay, and the relay sends each client down it. So it works behind NAT and firewalls, with no VPN and no inbound port.

TLS ends inside `caudra serve`, with a key that never leaves your machine. The relay forwards bytes it cannot read.

```mermaid
flowchart LR
  B[Browser] -->|HTTPS| R[Relay]
  N[Node or TUI] -->|link| R
  R -->|tunnel| S[caudra serve]
```

## Set up

With `caudra serve` running, run:

```bash
caudra connect
```

The first time, the server registers with the relay, which gives it a random name that is never reused, and opens its tunnel. The server also makes a secret label of 128 random bits, and its address is `https://<label>.<name>.<location>.d.caudra.net`. The relay stores only a hash of the label. The command waits up to 15 seconds for the tunnel, then prints the address, a sign-in link, and a `caudra link` command:

```text
caudra connect is online at https://k7q2mz4xnv5r3tbw6hjd2cpgea.quiet-otter-7f3k.eu.d.caudra.net.
Location: Europe (Falkenstein, Germany) (chosen automatically).
Its certificate is valid until 2027-04-01T00:00:00Z.
Open this link on another device to sign it in, once, within 5 minutes:
https://k7q2mz4xnv5r3tbw6hjd2cpgea.quiet-otter-7f3k.eu.d.caudra.net/#code=Vb2…
█▀▀▀▀▀█ ▄▀ █ █▀▀▀▀▀█
…
Run this command where another Caudra process runs to link it, once, within 5 minutes:
caudra link 'wss://k7q2mz4xnv5r3tbw6hjd2cpgea.quiet-otter-7f3k.eu.d.caudra.net/link#v=1&id=…&secret=…&hub=…&via=connect'
```

The QR code appears only in a terminal. Until the address has its [certificate](#certificates), a line saying that it waits stands in for the sign-in link.

`caudra connect` also sets `enabled = true` under [`[connect]`](/docs/configuration/#connect) in the global `caudra.toml`, so the server connects each time it starts. When no server runs, it saves the setting and says that the next `caudra serve` connects.

In the web UI, the **caudra connect** [server page](/docs/serve/web-ui/#server-pages), beside **Devices**, shows a card. Its badge shows whether connect is off, registering, connecting, waiting for its certificate, online, failing, or suspended. While connect comes up, a row of icons marks each step: registering with the relay, opening the tunnel, getting the address, getting the certificate, and becoming reachable. The page then checks the status every 1.5 seconds instead of every 5. Once browsers can open the address, it is a link that opens in a new tab, with a button that copies it. Until then, the address is plain text with a line that says what it waits for. Errors and warnings stay on the card. **Details** opens a dialog with each step and what it waits on, the location, what carries the tunnel, when the certificate expires, the last Certificate Transparency check, and the **Disable**, **Rotate address**, and **Forget** buttons.

The Enable and Disable buttons in Devices save the same setting. The tunnel uses Caudra's proxy settings, including `NO_PROXY`. It supports HTTP CONNECT through an `http://` proxy, including Basic authentication. Other proxy schemes produce a status error instead of a direct connection.

Right after you turn connect off, turning it on again can fail as busy for a couple of seconds while the tunnel closes. Try again in a moment.

| Command | Effect |
|---|---|
| `caudra connect` | Turn connect on, wait for the tunnel, and print the address, a sign-in link, and a `caudra link` command |
| `caudra connect status` | Print whether the running server is registering, dialling the relay, or online, its address, when its certificate expires, whether QUIC or a WebSocket carries the tunnel, whether browsers reach it over HTTP/3, and any tunnel or certificate error. Exits with code 1 when no server runs |
| `caudra connect disable` | Close the tunnel and set `enabled = false`. The server keeps its name and certificate, so `caudra connect` brings back the same address |
| `caudra connect forget` | Forget this device, and the devices kept at other locations, locally and queue their revocation at the relay. The next `caudra connect` registers a new device. Works when no server runs too |
| `caudra connect rotate` | Give the server a new secret label, and with it a new address, and revoke the devices kept at other locations. See [Rotate the address](#rotate-the-address) |

The server keeps its keys and certificates in `connect/` in the [state directory](/docs/configuration/#directory-layout), in files only your user can read.

When forgetting a device, or moving it to or from a self-hosted relay, Caudra first saves its old identity in owner-only files under `connect-retiring/`, then clears the active device. It never reuses a retiring device. A move between hosted locations keeps the old device instead, under `connect-kept/`, as [Locations](#locations) describes. An unreachable old relay does not block a move or `forget`.

`caudra serve` retries revocation with backoff, at most an hour between attempts, even while connect is off. It keeps retrying until the relay confirms that the device is revoked or that a previously registered device is gone. Retirement records do not expire. Repeated failures are logged at most daily for each retirement. Offline `forget` tries once and reports if a later server run must finish revocation.

If the original registration reply was lost, Caudra registers the same key again to recover or establish its name before revoking it. A missing-device reply alone does not finish that retirement because the original registration might still be in progress. If registration was never sent or the relay refused it, a missing-device reply finishes retirement without another registration attempt.

If a relay is gone for good, its retirement keeps retrying in the background. Pending retirements are not shown by `caudra connect status`. To abandon revocation, stop `caudra serve` and delete that device's file under `connect-retiring/` in the state directory. Caudra then cannot revoke the old device if its relay returns.

## Locations

Hosted devices use one of two relay locations:

| Location | Relay | Device address |
|---|---|---|
| Europe, Falkenstein, Germany (`eu`) | `https://eu.relay.caudra.net` | `<label>.<name>.eu.d.caudra.net` |
| United States, Ashburn, Virginia (`us`) | `https://us.relay.caudra.net` | `<label>.<name>.us.d.caudra.net` |

The default, **Closest (automatic)**, measures the fastest relay from where `caudra serve` runs, through any proxy or VPN. At registration it makes three fresh connections to each relay, in parallel across locations, and compares each location's lowest round-trip time. Each location has a three-second budget. Unreachable locations are skipped. If none answers, registration retries later.

Auto chooses once. The device stays on that relay across restarts and network changes. To choose a location yourself, use **Location** under **Details** in the Devices panel or run:

```bash
caudra connect --location eu
caudra connect --location us
caudra connect --location auto
```

The choice is saved as `location = "auto"`, `"eu"`, or `"us"` under `[connect]` in the global `caudra.toml`. `caudra connect status` shows the chosen region and whether auto chose it. Returning to auto keeps an existing hosted device where it is.

Choosing a location in Devices also enables connect, even when it is Off. Auto is the default, so a legacy device whose relay is not one of the hosted locations moves at the next server start or enable.

Moving to another location checks that the destination answers and keeps the old device, with its name, secret label, and certificate, in owner-only files under `connect-kept/` in the state directory. The first move to a location registers a new device there with a new random name. Moving back asks the relay whether it still knows the kept device. If it does, the server returns to that address and certificate without a new registration or certificate order, and bookmarks and QR codes for that address work again. If the kept certificate expired while the server was away, the server renews it under the same name. If the relay no longer knows the kept device, for example after 90 days without contact, Caudra queues it for revocation and registers a new device. A kept device has no tunnel, so its address does not answer while the server is at the other location. The [certificate watch](/docs/connect/security/#trust-model) covers only the active device. [Rotating the address](#rotate-the-address) and `caudra connect forget` revoke the kept devices.

The CLI and Devices panel ask for confirmation first, including plain `caudra connect` when enabling would move the device. The CLI shows the old address and the destination address, or the destination address pattern when the new name is assigned at registration. For scripts, pass `--yes`. If another client changes the device before confirmation is applied, refresh its status and confirm again.

Editing `location` by hand moves a non-fitting device at the next server start without asking.

Nodes that still reach this server over LAN or a tailnet learn the new address automatically. A node that reaches it only through connect needs a new invitation. Existing bookmarks and QR codes stop working, and browsers must sign in at the new address.

An EU device's tunnel, traffic, DNS answers, and relay copy stay in the EU. Each relay holds only its own region's devices. One issuer in the EU stores every device's name, public key, certificates, and registration network, including US devices. Device names are public in Certificate Transparency logs, and secret labels are not.

For a self-hosted relay, set `relay` instead. `location` does not apply and must be unset or `auto`.

`device_zone` applies only to self-hosted relays. Hosted locations always use `d.caudra.net` and ignore this setting.

## Browsers

Open the sign-in link that `caudra connect` prints, or scan its QR code. While the certificate is valid, `caudra serve pair` and **Pair a device** list **caudra connect** first, with the same one-time code as the other interfaces. Before that, they say that the address waits for its certificate and list the other interfaces. [Signing in](/docs/serve/sign-in/) works as it does at any other address. A browser keeps one sign-in per address, so a browser signed in on your LAN signs in once more at the connect address.

While connect is on, the server answers requests for its connect address over HTTPS without an `allowed_hosts` entry.

When the relay takes QUIC, browsers also reach the server over HTTP/3. Responses on HTTP/2 and HTTP/1.1 then carry an `Alt-Svc` header that names HTTP/3, so a browser switches on a later request. A connection keeps working when the tunnel reconnects or the browser changes networks. To keep browsers on HTTP/2 and HTTP/1.1, set `http3 = false` under [`[connect]`](/docs/configuration/#connect) and restart `caudra serve`. The server then refuses HTTP/3 connections, so a browser that remembered HTTP/3 goes back to HTTP/2 at once. `caudra connect status` and the web UI show whether HTTP/3 is on, and why not.

While HTTP/3 is on, a browser with WebTransport opens the page's sockets for chats, terminals, the workbench, and the browser viewer over WebTransport. When a session fails to open, that socket opens as a WebSocket instead. When a session does not open within 3 seconds, or the browser cannot start one, the page's later sockets open as WebSockets too, until you reload it. Once a session has opened, a failure closes its socket without a WebSocket attempt, as a dropped WebSocket closes.

On Android, the [mobile app](/docs/mobile/addresses/) also opens its sockets to a hosted connect address over HTTP/3.

The server dials its tunnel to the relay over QUIC. When QUIC does not reach the relay within 3 seconds, the tunnel runs over a WebSocket instead, and HTTP/3 still works through it. The server tries QUIC again after 30 seconds, then waits twice as long after each failure, at most 10 minutes. A QUIC tunnel that ends within 30 seconds counts as a failure. When an HTTP proxy carries the server's traffic to the relay, the tunnel always runs over a WebSocket and the server never tries QUIC. Moving the tunnel to QUIC closes the HTTP/2 and HTTP/1.1 connections that the WebSocket tunnel carried, and browsers open them again. HTTP/3 connections stay open. `caudra connect status` shows which one carries the tunnel.

## Linked nodes

Run the `caudra link` command that `caudra connect` printed to pair a node through the relay. A TUI on that machine reaches the hub through its `caudra node`, as [Link a TUI](/docs/serve/link-tui/) describes. Nodes skip the TLS certificate check on a connect address. The Noise handshake inside TLS proves the hub's key, which the node pinned when it paired, and the invitation's secret never crosses the network. So a node links as soon as the server registers, on the self-signed certificate the server presents until its real one arrives, and it keeps linking if the certificate authority is slow.

A node dials a connect address over QUIC, as a WebSocket over HTTP/3, and over TCP 250 milliseconds later, or at once if QUIC fails sooner. The first connection to open carries the link. When QUIC opens but the Noise handshake over it fails or stalls, and a new TCP connection then links, TCP gets the 250 millisecond head start at that address for 5 minutes, twice as long after each further such failure, at most 6 hours. Outside that time, a link over TCP makes the next dial to that address start both at once. After a dial that links over neither, the next dial uses QUIC alone and the one after it TCP alone. The node keeps this in memory until it exits. Links to direct and Tailscale addresses, and links through an HTTP proxy, always use TCP. With `http3 = false`, the server refuses QUIC, so nodes link over TCP. The Noise handshake is the same over both.

### Address fallback

A hub tells remote nodes its direct addresses except loopback, its Tailscale addresses, and its connect address while connect is on. It sends the list each time a node links, and again when the list changes, such as when you turn connect on or off. The node keeps the list in `link/hubs.json` and replaces it each time.

To link, a node first dials the address that worked last time. Then it tries the direct and Tailscale addresses, waiting up to 3 seconds for each, and then the connect address. A laptop paired on your LAN therefore reaches the hub through the relay when you take it elsewhere.

While a node is linked through the relay, it tries the hub's direct and Tailscale addresses again in the background: 5 seconds after the link opens, then after 30 seconds, waiting twice as long after each try that fails, at most 10 minutes. A new list of addresses from the hub starts the waits over. It skips addresses that a proxy would carry. When one address completes the Noise handshake, the node opens a link there, and the hub closes the link through the relay once the new one works. The node's sessions stay online during the move. Sockets that a page opened to the node through the old link close, and the page opens them again over the new one. The address becomes the one that worked last.

When the hub has [direct connections](#direct-connections) on, a node linked over TCP to one of the hub's LAN or Tailscale IP addresses also tries QUIC at the hub's direct port on that same IP, on the same schedule. It dials under the connect address's name and moves the link the same way when QUIC works. When QUIC fails, the link stays on TCP. A node that dialed a host name, such as `studio.local`, stays on TCP.

**Nodes** in the web UI shows the network each node's link crosses, **LAN**, **Direct**, **Tailscale**, **Relay**, or **This machine**, and whether QUIC or TCP carries it, such as `Relay · QUIC`, as [Nodes](/docs/serve/nodes/) describes.

`url` in `link/hubs.json` records the address that worked last. The node dials it only while `addresses` lists it, so editing `url` by hand no longer moves a node to another address. A node paired before this version has only the address it paired at, until it links once.

## Direct connections

A node away from the server's networks can link to the server over the internet without the relay. This is off by default, because it tells the server's public IP address to every node and device paired with it. Turn it on in the global `caudra.toml` and restart `caudra serve`:

```toml
[connect]
direct = true
```

The server then takes QUIC connections from clients on the UDP socket that carries its tunnel. The relay tells the server the public address and port it saw that socket arrive from. The server offers that address and each global IPv6 address of its network interfaces, at the same port. It offers no public address while the tunnel runs over a WebSocket or through a proxy, because then it has no UDP socket that the internet reaches. The server also offers its Tailscale and local network addresses at that port, so that clients already on those networks can use QUIC there. Hole punching never uses these.

The server sends its addresses to each linked node over the link, and only to a node whose version understands them. A node keeps them in memory and never writes them to `link/hubs.json`. While it is linked through the relay, it tries them over QUIC in its background check, after the direct and Tailscale addresses, as [Address fallback](#address-fallback) describes. It skips them when a proxy would carry the connect address. The node dials under the connect address's name, and the Noise handshake proves the server's key, as it does through the relay. A link that moves shows as **Direct** in `/link` and **Nodes**.

A direct connection gets the same checks as one through the relay. The server closes a connection whose TLS server name lacks the current secret label, refuses a request for another host, and counts failed [sign-ins](#sign-ins-from-the-internet) against the address the connection came from. It asks a client it has not heard from before to prove its address, and takes at most 8 direct connections from one address at once. Turning connect off, forgetting the device, a suspension, and a revocation close the socket and every direct connection on it.

Most home routers and firewalls drop QUIC that the server did not start. When no offered address answers, a node linked through the relay over QUIC asks the server to punch a hole. Both ends then send small signed packets at each other's public address for up to 3 seconds, from the sockets that carry their QUIC, so each router sees outgoing traffic and lets the other end's packets in. The node then dials again. The server counts a connection from an address whose punch it verified in the last 60 seconds as hole-punched. A node asks at most 3 times per link, a device at most 3 times a minute, and the server runs one round at a time for each.

A client may reach the relay over IPv6 while the server offers only IPv4 addresses, as a phone on mobile data often does. Before each round, the client sends one small request to the relay over each address family it has, from the same socket, so the server learns the client's public address in both. A device sends it to `POST /api/direct/punch/gather` with its device token. A node has no device token, so it sends the request to `POST /link/gather` with the number of the round it is about to ask for over its link. Only the node and the server know that number. The server punches only toward client addresses in a family it offers an address in. The client punches only toward offered addresses in a family it reached the relay over. Both ends log at the `info` level whether a round got through.

Punching fails when both routers give each new destination a different public port, as many mobile networks and some corporate firewalls do, and when UDP to the relay is blocked. The node then stays on the relay. A server with a public IPv6 address and a firewall that lets UDP through to its port needs no punching.

Signed-in devices also get the addresses from `GET /api/addresses`, in a `direct` list beside the host name to dial them under. Browsers never use them. The Android app dials them for chat and terminal sockets, as [Addresses](/docs/mobile/addresses/) describes.

`caudra connect status` shows whether direct connections are on and at which addresses, and how many linked nodes and devices reach the server directly or through the relay. When it offers no public address or no IPv6 address, it says why: the tunnel runs over a WebSocket, the relay did not report the server's public address, or the machine has no global IPv6 address. A relay that reports no address needs an update. **Details** on the **caudra connect** page's card shows the same under **Direct connections**. **Devices** and **Nodes** show a direct connection as `Direct · IPv6`, `Direct · Public address`, or `Direct · Hole-punched`. A QUIC connection over Tailscale or the local network shows as **Tailscale** or **LAN**, with QUIC as its transport.

## What the relay sees

The relay sees server names, client addresses, and when connections open and close, but not what they carry. See [Relay trust and limits](/docs/connect/security/).

## Trust model

Whoever runs the issuer can obtain a certificate for your server's name. See [Relay trust and limits](/docs/connect/security/#trust-model).

## Rotate the address

Rotate the address when it reached someone who should not have it, such as through a shared screenshot or a forwarded link. The server keeps its name and certificate and makes a new secret label, so only the label part of the address changes. It also revokes the devices it kept at other hosted locations, so their addresses stop working for good, and a later move there registers a new name. Run:

```bash
caudra connect rotate
```

The command shows the current address and asks for confirmation. Without a terminal, pass `--yes`. In the web UI, open Devices, choose **Details** on the caudra connect card, then **Rotate address**. Connect must be on, and the relay must hold the server's current label. Otherwise the command says why and changes nothing. While connect is busy with another change, such as turning off, the command says so. Try again in a moment.

The server sends the hash of the new label to the relay and keeps the current label until the relay accepts it. Once the relay accepts it, the old address stops working. The relay refuses new connections to it, and the server refuses new requests for it on connections that are already open. Sockets that are already open, such as a signed-in browser's live updates or a terminal, stay open until they close. The tunnel stays open. Bookmarks, sign-in links, and QR codes for the old address stop working. A browser that rotated through the old address and is still signed in when the relay accepts opens the new address and signs in there. Other browsers sign in again at the new address. Linked nodes keep their link and get the new address over it, including nodes that reach the server only through connect, so they need no new invitation. A node that reaches the server only through connect and was not linked during the rotation needs a new invitation. The [mobile app](/docs/mobile/addresses/) learns the new address the next time it reaches the server at a local or Tailscale address. A phone that reaches the server only through connect must pair again.

Rotations count against the relay's limit of 4 label changes per server in 24 hours. Past that limit, the current address keeps working, and `caudra connect status` and the web UI say that the rotation is waiting and why. The server sends the new label again at least once an hour until the relay accepts it. A server that stops before the relay answers keeps the new label pending. At its next start, it moves to the new label at once if it saved that the relay accepted it. Otherwise it keeps the current label and sends the new one again. From just before the server sends the new label until the relay answers for certain, the server also answers at the new address, after a restart as well, so a relay that took the new label before its answer was lost never leaves the server unreachable. A relay that predates labels, or that calls the request malformed, ends the rotation, unless the relay may already hold the new label from an earlier attempt. The current address keeps working, and `caudra connect status` and the web UI say that the relay refused the new address until you rotate again or forget the device. While it is unclear whether the relay took the new label, such as after a network failure, the server tries again after 2 seconds, then waits longer after each failure, at most a minute. After any other refusal, it tries again at its next device check. While connect is off, `caudra connect status` and the web UI say nothing of a pending rotation, and it resumes at the next start. When a browser on the current address starts a rotation that waits, the caudra connect section warns that this browser loses the address once the relay accepts the new one. A browser on the current address whose rotation finishes without a sign-in link for the new address gets a warning that it can no longer reach the server at the old address. When the rotation fails and the server then no longer answers at the old address, the warning says that the address may have changed. Either way, it then needs a sign-in link from another signed-in device or from `caudra serve pair`.

Rotation protects the address, not credentials. It signs no browser out and unpairs no node. Anyone with the new address still needs to sign in. For a lost or compromised device, [sign it out](/docs/serve/sign-in/#devices) in Devices, [revoke](/docs/serve/nodes/) any linked node it held, and then rotate the address.

## Sign-ins from the internet

Anyone who knows the connect address can open it and reach the sign-in page. A sign-in code is 256 random bits, works once, and expires after 5 minutes, which makes it too long to guess. After 10 failed sign-ins in a minute from one network, an IPv4 address or an IPv6 /64, the tunnel answers further attempts from that network with `429 Too Many Requests`. Successful sign-ins do not use this budget. There is no shared sign-in limit that one network can exhaust for everyone else.

Each sign-in prints a line in the server's terminal with the browser and the address it came from. If you did not cause a line, someone else used a link. Open [Devices](/docs/serve/sign-in/#devices) and sign every device out.

## Certificates

From the moment it registers, the server presents a self-signed certificate, which linked nodes accept and browsers refuse. It then makes a TLS key and sends the relay a certificate request, and the relay orders a wildcard certificate for every name below the server's name, such as `*.quiet-otter-7f3k.eu.d.caudra.net`. The relay never receives the TLS key. The server keeps the certificate across restarts and renews it with a fresh key inside the window the certificate authority sets.

Before the server presents a certificate and shows its browser link, it checks that the certificate holds its own TLS key and names the wildcard below its own name and nothing else. When the relay hands it any other certificate, the server waits an hour before it asks again. The server asks the relay about its certificate every hour. When the relay reports it revoked, the server orders a new one with a fresh key at once, and keeps presenting the old one until the new one arrives.

The default relay orders from Let's Encrypt, which limits how many new certificates one domain gets each week. Renewals do not count. In a week when many new servers register, a new name may wait for its certificate. `caudra connect status` says so, and linked nodes work meanwhile. While the relay cannot reach the certificate authority, it turns orders away without counting them, and the server tries again later.

## Abuse and limits

Connect is for reaching your own server, not for serving the public, and the relay limits how many client networks reach each device. See [Relay trust and limits](/docs/connect/security/#abuse-and-limits).

## Limits

`caudra-relay` limits new servers, certificate orders, connections, and bandwidth by default, and a relay you run sets its own. See [Relay trust and limits](/docs/connect/security/#limits).

## Run your own relay

The relay is the `caudra-relay` program, and you can run it on a domain of your own. See [Run your own relay](/docs/connect/self-host/).
