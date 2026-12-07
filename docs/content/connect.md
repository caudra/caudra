---
title: "Connect"
description: "Reach your Caudra web server and link nodes to it from anywhere through a relay that sees only encrypted traffic (experimental)."
---

`caudra connect` gives a running [`caudra serve`](/docs/serve/) an HTTPS address of its own, such as `https://k7q2mz4xnv5r3tbw6hjd2cpgea.quiet-otter-7f3k.eu.d.caudra.net`, that works from anywhere. Browsers sign in there, and [linked nodes and TUIs](/docs/serve/#linked-processes-experimental) reach the server there when they are away from its network. The server opens one connection out to a relay, and the relay sends each client down it. So it works behind NAT and firewalls, with no VPN and no inbound port.

TLS ends inside `caudra serve`, with a key that never leaves your machine. The relay forwards bytes it cannot read.

```mermaid
flowchart LR
  B[Browser] -->|HTTPS| R[Relay]
  N[Node or TUI] -->|link| R
  R -->|tunnel| S[caudra serve]
```

Connect is experimental and off by default.

## Turn it on

Set both `serve` and `connect` under `[experimental]` in the global `caudra.toml`:

```toml
[experimental]
serve = true
connect = true
```

`caudra connect` refuses to run until both are on. Restart `caudra serve` after you turn on `connect`, because a running server keeps the switches it started with and answers that connect is off. See [Experimental features](/docs/configuration/#experimental-features).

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

In the web UI, the **caudra connect** [server page](/docs/serve/#server-pages), beside **Devices**, shows a card. Its badge shows whether connect is off, registering, connecting, waiting for its certificate, online, failing, or suspended. While connect comes up, a row of icons marks each step: registering with the relay, opening the tunnel, getting the address, getting the certificate, and becoming reachable. The page then checks the status every 1.5 seconds instead of every 5. Once browsers can open the address, it is a link that opens in a new tab, with a button that copies it. Until then, the address is plain text with a line that says what it waits for. Errors and warnings stay on the card. **Details** opens a dialog with each step and what it waits on, the location, what carries the tunnel, when the certificate expires, the last Certificate Transparency check, and the **Disable**, **Rotate address**, and **Forget** buttons.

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

Moving to another location checks that the destination answers and keeps the old device, with its name, secret label, and certificate, in owner-only files under `connect-kept/` in the state directory. The first move to a location registers a new device there with a new random name. Moving back asks the relay whether it still knows the kept device. If it does, the server returns to that address and certificate without a new registration or certificate order, and bookmarks and QR codes for that address work again. If the kept certificate expired while the server was away, the server renews it under the same name. If the relay no longer knows the kept device, for example after 90 days without contact, Caudra queues it for revocation and registers a new device. A kept device has no tunnel, so its address does not answer while the server is at the other location. The [certificate watch](#trust-model) covers only the active device. [Rotating the address](#rotate-the-address) and `caudra connect forget` revoke the kept devices.

The CLI and Devices panel ask for confirmation first, including plain `caudra connect` when enabling would move the device. The CLI shows the old address and the destination address, or the destination address pattern when the new name is assigned at registration. For scripts, pass `--yes`. If another client changes the device before confirmation is applied, refresh its status and confirm again.

Editing `location` by hand moves a non-fitting device at the next server start without asking.

Nodes that still reach this server over LAN or a tailnet learn the new address automatically. A node that reaches it only through connect needs a new invitation. Existing bookmarks and QR codes stop working, and browsers must sign in at the new address.

An EU device's tunnel, traffic, DNS answers, and relay copy stay in the EU. Each relay holds only its own region's devices. One issuer in the EU stores every device's name, public key, certificates, and registration network, including US devices. Device names are public in Certificate Transparency logs, and secret labels are not.

For a self-hosted relay, set `relay` instead. `location` does not apply and must be unset or `auto`.

`device_zone` applies only to self-hosted relays. Hosted locations always use `d.caudra.net` and ignore this setting.

## Browsers

Open the sign-in link that `caudra connect` prints, or scan its QR code. While the certificate is valid, `caudra serve pair` and **Pair a device** list **caudra connect** first, with the same one-time code as the other interfaces. Before that, they say that the address waits for its certificate and list the other interfaces. [Signing in](/docs/serve/#signing-in) works as it does at any other address. A browser keeps one sign-in per address, so a browser signed in on your LAN signs in once more at the connect address.

While connect is on, the server answers requests for its connect address over HTTPS without an `allowed_hosts` entry.

When the relay takes QUIC, browsers also reach the server over HTTP/3. Responses on HTTP/2 and HTTP/1.1 then carry an `Alt-Svc` header that names HTTP/3, so a browser switches on a later request. A connection keeps working when the tunnel reconnects or the browser changes networks. To keep browsers on HTTP/2 and HTTP/1.1, set `http3 = false` under [`[connect]`](/docs/configuration/#connect) and restart `caudra serve`. The server then refuses HTTP/3 connections, so a browser that remembered HTTP/3 goes back to HTTP/2 at once. `caudra connect status` and the web UI show whether HTTP/3 is on, and why not.

While HTTP/3 is on, a browser with WebTransport opens the page's sockets for chats, terminals, the workbench, and the browser viewer over WebTransport. When a session fails to open, that socket opens as a WebSocket instead. When a session does not open within 3 seconds, or the browser cannot start one, the page's later sockets open as WebSockets too, until you reload it. Once a session has opened, a failure closes its socket without a WebSocket attempt, as a dropped WebSocket closes.

On Android, the [mobile app](/docs/mobile/#addresses) also opens its sockets to a hosted connect address over HTTP/3.

The server dials its tunnel to the relay over QUIC. When QUIC does not reach the relay within 3 seconds, the tunnel runs over a WebSocket instead, and HTTP/3 still works through it. The server tries QUIC again after 30 seconds, then waits twice as long after each failure, at most 10 minutes. A QUIC tunnel that ends within 30 seconds counts as a failure. When an HTTP proxy carries the server's traffic to the relay, the tunnel always runs over a WebSocket and the server never tries QUIC. Moving the tunnel to QUIC closes the HTTP/2 and HTTP/1.1 connections that the WebSocket tunnel carried, and browsers open them again. HTTP/3 connections stay open. `caudra connect status` shows which one carries the tunnel.

## Linked nodes

Run the `caudra link` command that `caudra connect` printed to pair a node or a TUI through the relay. Nodes skip the TLS certificate check on a connect address. The Noise handshake inside TLS proves the hub's key, which the node pinned when it paired, and the invitation's secret never crosses the network. So a node links as soon as the server registers, on the self-signed certificate the server presents until its real one arrives, and it keeps linking if the certificate authority is slow.

A node dials a connect address over QUIC, as a WebSocket over HTTP/3, and over TCP 250 milliseconds later, or at once if QUIC fails sooner. The first connection to open carries the link. When QUIC opens but the Noise handshake over it fails or stalls, and a new TCP connection then links, TCP gets the 250 millisecond head start at that address for 5 minutes, twice as long after each further such failure, at most 6 hours. Outside that time, a link over TCP makes the next dial to that address start both at once. After a dial that links over neither, the next dial uses QUIC alone and the one after it TCP alone. The node keeps this in memory until it exits. Links to direct and Tailscale addresses, and links through an HTTP proxy, always use TCP. With `http3 = false`, the server refuses QUIC, so nodes link over TCP. The Noise handshake is the same over both. The `/link` modal in a TUI shows whether QUIC or TCP carries each link to a connect address.

### Address fallback

A hub tells remote nodes its direct addresses except loopback, its Tailscale addresses, and its connect address while connect is on. It sends the list each time a node links, and again when the list changes, such as when you turn connect on or off. The node keeps the list in `link/hubs.json` and replaces it each time.

To link, a node first dials the address that worked last time. Then it tries the direct and Tailscale addresses, waiting up to 3 seconds for each, and then the connect address. A laptop paired on your LAN therefore reaches the hub through the relay when you take it elsewhere.

While a node is linked through the relay, it tries the hub's direct and Tailscale addresses again in the background: 5 seconds after the link opens, then after 30 seconds, waiting twice as long after each try that fails, at most 10 minutes. A new list of addresses from the hub starts the waits over. It skips addresses that a proxy would carry. When one address completes the Noise handshake, the node opens a link there, and the hub closes the link through the relay once the new one works. The node's sessions stay online during the move. Sockets that a page opened to the node through the old link close, and the page opens them again over the new one. The address becomes the one that worked last.

When the hub has [direct connections](#direct-connections) on, a node linked over TCP to one of the hub's LAN or Tailscale IP addresses also tries QUIC at the hub's direct port on that same IP, on the same schedule. It dials under the connect address's name and moves the link the same way when QUIC works. When QUIC fails, the link stays on TCP. A node that dialed a host name, such as `studio.local`, stays on TCP.

The `/link` modal in a TUI shows the network each hub's link crosses: **LAN**, **Direct**, **Tailscale**, **Relay**, or **This machine**, such as `connected over Relay · QUIC`. **Nodes** in the web UI shows the same for each node, as [Nodes](/docs/serve/#linked-processes-experimental) describes.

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

Signed-in devices also get the addresses from `GET /api/addresses`, in a `direct` list beside the host name to dial them under. Browsers never use them. The Android app dials them for chat and terminal sockets, as [Addresses](/docs/mobile/#addresses) describes.

`caudra connect status` shows whether direct connections are on and at which addresses, and how many linked nodes and devices reach the server directly or through the relay. When it offers no public address or no IPv6 address, it says why: the tunnel runs over a WebSocket, the relay did not report the server's public address, or the machine has no global IPv6 address. A relay that reports no address needs an update. **Details** on the **caudra connect** page's card shows the same under **Direct connections**. **Devices** and **Nodes** show a direct connection as `Direct · IPv6`, `Direct · Public address`, or `Direct · Hole-punched`. A QUIC connection over Tailscale or the local network shows as **Tailscale** or **LAN**, with QUIC as its transport.

## What the relay sees

The relay sees:

- the server name each client asks for in its TLS handshake, secret label included
- each client's IP address, and every address a QUIC connection moves to
- the connection IDs of QUIC packets, which start with a route the relay gives each server so that it knows where to send each packet
- when connections open and close, and how many bytes they carry

Over QUIC, a client's first packets carry its TLS handshake under keys that anyone can derive from the packet, so the relay reads the server name there as it does over TCP. Over TCP and QUIC alike, the client and your server encrypt everything after the first messages of the handshake with keys that only they hold.

A link between a node and its hub stays private even from a relay operator who turns malicious. The Noise keys both sides pinned when they paired authenticate the link, and the link does not rely on TLS. Its handshake adds ML-KEM-768 to X25519 on its own, so link traffic a relay records stays private from a future quantum computer, whatever key exchange the TLS around it used. See [Linked processes](/docs/serve/#linked-processes-experimental).

Browsers rely on TLS and the public certificate authorities. The default relay keeps the account that orders certificates and the DNS token for the device names on a separate issuer host, which the internet cannot reach. That issuer binds each name to the key of the server that registered it, checks every request signature itself, and never moves a name to another key. Someone who takes over the relay host can therefore see traffic metadata and turn servers away, but cannot get a certificate for your server's name. Whoever runs the issuer can get one, as the [trust model](#trust-model) explains.

Certificate Transparency logs publish every certificate, so anyone can learn your server's name. The name is random and says nothing about you. The certificate names only `*.<name>.<location>.d.caudra.net`, so the logs never show the secret label. The relay closes every connection whose server name lacks the right label before it reaches your server or counts against the [client network limit](#abuse-and-limits). A scanner that reads the logs finds the name but cannot reach your sign-in page.

The label is not a password. Each TLS handshake and DNS lookup sends it unencrypted, and browser history, bookmarks, sign-in links, QR codes, and `caudra link` commands all hold it. Anyone who has the address can reach the sign-in page, and signing in still needs a one-time code. Share the address as you would a private link.

A server that registered before secret labels makes one at its next start and orders a new certificate. Its address changes to the labelled form, and the address without the label stops working. Nodes that also reach this server over LAN or a tailnet learn the new address the next time they link. A node that reaches it only through connect needs a new invitation. Browsers must open the new address and sign in again. A relay that predates secret labels cannot store one. `caudra connect status` then says that its operator must upgrade it, and the server has no connect address until then. A relay with secret labels refuses to register a new server from a Caudra version without them.

A server changes its label when you [rotate the address](#rotate-the-address), or when it lost the saved one. The relay takes 4 label changes per server in 24 hours. Past that, the relay keeps the label it has and the server sends the new label again later. A server that lost its label shows no connect address until the relay accepts the new one, and gives none to browsers or linked nodes. `caudra connect status` and the caudra connect section of the web UI say that it is waiting for the relay to accept a new address.

## Trust model

Whoever runs the issuer can obtain a certificate for your server's name without your server asking for it. The issuer holds the DNS credentials for the device names and the only certificate authority account that their CAA records allow. With such a certificate, they could read and change browser traffic to your server, as with other hosted tunnels. Linked nodes are safe from this, because the Noise keys they pinned authenticate the link.

Browsers accept a certificate only if public Certificate Transparency logs signed a promise to publish it. So every certificate a browser would trust for your name becomes public, but a log can take hours to publish one. Only your server knows which TLS keys it made, so it watches the logs while connect is on:

- It searches [crt.sh](https://crt.sh) for `*.<name>.<location>.d.caudra.net`, every name below it, and `<name>.<location>.d.caudra.net` itself. The search never includes the secret label.
- It checks when connect starts, then about every 6 hours. After a failed check, it tries again after 10 minutes, and doubles the wait after each further failure, up to 6 hours.
- crt.sh indexes the logs and can lag behind them by weeks or miss entries. A check counts as clean only once crt.sh lists your server's current certificate. If crt.sh still does not list it a day after its start of validity, the status says that the state is unknown. That usually means crt.sh lags behind, so the server checks again at the usual interval rather than after 10 minutes. During that first day, and while the server has no certificate from the issuer, a check can be clean without it. A clean check means only that crt.sh listed no foreign certificate at that time.
- It compares the public key of each logged certificate with every TLS key it made for its own orders. It records each key before it sends the order, so a certificate for an order whose answer never arrived still counts as its own. It reads each log entry once, and tries an entry that does not load or parse again at the next check.

A logged certificate with any other key is foreign. `caudra connect status` and Devices then warn about it and show its serial number, issuer, validity, and a link to its log entry. While the warning shows, Devices shows the address as plain text, without its link or copy button. The server also logs the warning once. The warning stays until 30 days after that certificate expires. The status lists the 100 foreign certificates that stay valid longest, and counts the others. Someone other than your server obtained that certificate, most likely whoever runs the issuer, or someone with access to its DNS or its certificate authority account. Stop opening the connect address in browsers, and reach the server in one of the ways below.

When the log is out of reach, one of its entries does not load or parse, or the server cannot read its own certificate or its record of the keys it made, the status says that the state is unknown and when the last full check succeeded. A foreign certificate may go unseen until a check succeeds again.

If the server could not save its record of TLS keys before it replaced a certificate or dropped an order, or that record does not load, it may have lost track of keys of its own. It then holds back the warning for a logged certificate with a key it does not know, if that certificate states a start of validity at or before the loss. While it holds one back, even one crt.sh no longer lists, the status says that the state is unknown, until that certificate has been expired for 30 days. A certificate with a key the server does not know and a later start of validity gets a warning at once.

When crt.sh lists more than 500 certificates for your server's names, each check reads only the newest 500. A foreign certificate among the older entries would go unseen, so the status warns that someone may be flooding the log for the name. Treat that warning like a foreign certificate.

To avoid trusting a relay operator with your browser traffic, [run your own relay](#run-your-own-relay) with its issuer inside it (`--issuer local`, the default), so the DNS credentials and the certificate authority account are yours. A tailnet or a direct link reaches the server without any relay.

## Rotate the address

Rotate the address when it reached someone who should not have it, such as through a shared screenshot or a forwarded link. The server keeps its name and certificate and makes a new secret label, so only the label part of the address changes. It also revokes the devices it kept at other hosted locations, so their addresses stop working for good, and a later move there registers a new name. Run:

```bash
caudra connect rotate
```

The command shows the current address and asks for confirmation. Without a terminal, pass `--yes`. In the web UI, open Devices, choose **Details** on the caudra connect card, then **Rotate address**. Connect must be on, and the relay must hold the server's current label. Otherwise the command says why and changes nothing. While connect is busy with another change, such as turning off, the command says so. Try again in a moment.

The server sends the hash of the new label to the relay and keeps the current label until the relay accepts it. Once the relay accepts it, the old address stops working. The relay refuses new connections to it, and the server refuses new requests for it on connections that are already open. Sockets that are already open, such as a signed-in browser's live updates or a terminal, stay open until they close. The tunnel stays open. Bookmarks, sign-in links, and QR codes for the old address stop working. A browser that rotated through the old address and is still signed in when the relay accepts opens the new address and signs in there. Other browsers sign in again at the new address. Linked nodes keep their link and get the new address over it, including nodes that reach the server only through connect, so they need no new invitation. A node that reaches the server only through connect and was not linked during the rotation needs a new invitation. The [mobile app](/docs/mobile/#addresses) learns the new address the next time it reaches the server at a local or Tailscale address. A phone that reaches the server only through connect must pair again.

Rotations count against the relay's limit of 4 label changes per server in 24 hours. Past that limit, the current address keeps working, and `caudra connect status` and the web UI say that the rotation is waiting and why. The server sends the new label again at least once an hour until the relay accepts it. A server that stops before the relay answers keeps the new label pending. At its next start, it moves to the new label at once if it saved that the relay accepted it. Otherwise it keeps the current label and sends the new one again. From just before the server sends the new label until the relay answers for certain, the server also answers at the new address, after a restart as well, so a relay that took the new label before its answer was lost never leaves the server unreachable. A relay that predates labels, or that calls the request malformed, ends the rotation, unless the relay may already hold the new label from an earlier attempt. The current address keeps working, and `caudra connect status` and the web UI say that the relay refused the new address until you rotate again or forget the device. While it is unclear whether the relay took the new label, such as after a network failure, the server tries again after 2 seconds, then waits longer after each failure, at most a minute. After any other refusal, it tries again at its next device check. While connect is off, `caudra connect status` and the web UI say nothing of a pending rotation, and it resumes at the next start. When a browser on the current address starts a rotation that waits, the caudra connect section warns that this browser loses the address once the relay accepts the new one. A browser on the current address whose rotation finishes without a sign-in link for the new address gets a warning that it can no longer reach the server at the old address. When the rotation fails and the server then no longer answers at the old address, the warning says that the address may have changed. Either way, it then needs a sign-in link from another signed-in device or from `caudra serve pair`.

Rotation protects the address, not credentials. It signs no browser out and unpairs no node. Anyone with the new address still needs to sign in. For a lost or compromised device, [sign it out](/docs/serve/#devices) in Devices, [revoke](/docs/serve/#linked-processes-experimental) any linked node it held, and then rotate the address.

## Sign-ins from the internet

Anyone who knows the connect address can open it and reach the sign-in page. A sign-in code is 256 random bits, works once, and expires after 5 minutes, which makes it too long to guess. After 10 failed sign-ins in a minute from one network, an IPv4 address or an IPv6 /64, the tunnel answers further attempts from that network with `429 Too Many Requests`. Successful sign-ins do not use this budget. There is no shared sign-in limit that one network can exhaust for everyone else.

Each sign-in prints a line in the server's terminal with the browser and the address it came from. If you did not cause a line, someone else used a link. Open [Devices](/docs/serve/#devices) and sign every device out.

## Certificates

From the moment it registers, the server presents a self-signed certificate, which linked nodes accept and browsers refuse. It then makes a TLS key and sends the relay a certificate request, and the relay orders a wildcard certificate for every name below the server's name, such as `*.quiet-otter-7f3k.eu.d.caudra.net`. The relay never receives the TLS key. The server keeps the certificate across restarts and renews it with a fresh key inside the window the certificate authority sets.

Before the server presents a certificate and shows its browser link, it checks that the certificate holds its own TLS key and names the wildcard below its own name and nothing else. When the relay hands it any other certificate, the server waits an hour before it asks again. The server asks the relay about its certificate every hour. When the relay reports it revoked, the server orders a new one with a fresh key at once, and keeps presenting the old one until the new one arrives.

The default relay orders from Let's Encrypt, which limits how many new certificates one domain gets each week. Renewals do not count. In a week when many new servers register, a new name may wait for its certificate. `caudra connect status` says so, and linked nodes work meanwhile. While the relay cannot reach the certificate authority, it turns orders away without counting them, and the server tries again later.

## Abuse and limits

Connect is for reaching your own server, not for serving the public. The relay counts the distinct client networks that connect to each device in a rolling 24-hour window. One IPv4 address or one IPv6 /48 counts as a network. Connections without the device's secret label close before they count, so scanners that read public certificate logs do not use up this limit. A device that reaches 32 networks is flagged for review. Beyond 32 networks, the relay refuses new networks until one of the counted networks has not connected for 24 hours. Networks already counted keep working. `caudra connect status` and Devices show when new networks can connect again.

Registration requires proof of work. Your server solves it locally, which takes a few seconds once per new device. Status stays at Registering while it works. A relay can also ban a network from registering devices or close a location to new registrations. Existing devices keep working when registration is closed. Caudra shows the refusal and retries with backoff.

If the relay suspends a device, connect turns off, its address stops working, and the relay revokes its certificate. Caudra keeps the device files and the suspension record on disk. Restarting or enabling connect does not register another device. Run `caudra connect forget`, then `caudra connect`, to start over. Contact [abuse@caudra.ai](mailto:abuse@caudra.ai) to appeal a suspension.

Hosted relays log one line per connection with the device, its name and location, the client address, transport, time, duration, bytes transferred, and how the connection ended. Over QUIC, one line covers the traffic between one client address and port and one server, until that address sends nothing for a minute. They never log content or the server name the client asked for, so a secret label never reaches the logs. These logs are kept for 30 days.

Automatic abuse checks count a reported address against a server only when the address carries a secret label that the server holds or held in the last year, so changing the label does not hide an address the server already served. A report of the name alone, or of the name with a label the server never held, suspends no server. The issuer stores only hashes of labels, so Google Web Risk lookups ask about the name without its label. They match a listing of that name or a zone above it, never a labelled address. Labelled addresses reach the checks through abuse feeds and urlscan.io.

Report abuse to [abuse@caudra.ai](mailto:abuse@caudra.ai) or through [the abuse report page](https://caudra.ai/connect-abuse/).

## Limits

`caudra-relay` enforces these limits by default. A relay you run sets its own with the flag beside each. With a [separate issuer](#run-the-issuer-on-a-host-of-its-own), the issuer enforces new servers, certificate orders, and retired names, and takes those flags instead of the relay. New servers, registration attempts, API requests, connections, QUIC flows, and QUIC handshakes count one IPv4 address or one IPv6 /64 as a network. Each IPv6 /48 also gets four times that limit, shared by all the /64s inside it. Network bans and the client networks of a server count one IPv4 address or a whole IPv6 /48 as a network.

| Limit | Default | Flag |
|---|---|---|
| New servers from one IPv4 address or IPv6 /64 | 10 a day, and 40 from one IPv6 /48 | `--registrations-per-ip` |
| New servers from all networks together | 1000 a day | `--registrations-per-day` |
| Registration attempts from one network, refused ones included | 30 an hour | `--registration-attempts-per-ip` |
| API requests from one network | 120 a minute | `--api-requests-per-ip` |
| Certificate orders per server, renewals excluded | 3 a week | `--orders-per-week` |
| New certificates across all servers, renewals excluded | 40 a week | `--new-certificates-per-week` |
| Connections open at once per server | 32, the most allowed | `--streams-per-device` |
| Connections open at once from one network to one server | 16 | `--streams-per-client` |
| Connections to the relay from one network | 256 | `--connections-per-ip` |
| Connections to the relay in total | 16384 | `--max-connections` |
| QUIC flows open at once per server | 256 | `--flows-per-device` |
| QUIC flows open at once from one network, to all servers together | 16 | `--flows-per-ip` |
| QUIC flows open at once in total | 16384 | `--max-flows` |
| QUIC handshakes and moves to a new address from one network | 120 a minute | `--quic-initials-per-ip` |
| Client networks of one server at which the relay flags it for review, counted as in [Abuse and limits](#abuse-and-limits) | 32 a day | `--client-networks-review-at` |
| Client networks of one server before the relay refuses new ones | 32 a day | `--client-networks-per-device` |
| Bandwidth per server, both directions together | 2 MiB a second | `--bandwidth-per-device`, in bytes |
| Time a TCP connection may carry nothing before it closes | 10 minutes | `--idle-secs` |
| Time without contact before the relay retires a server's name | 90 days | `--inactive-days` |

A server whose name the relay retired cannot connect, and `caudra connect status` shows the relay's error. Run `caudra connect forget`, then `caudra connect`, to register a new name.

The connection limits count TCP connections, and the two limits on connections to the relay also count servers' tunnels over QUIC. The relay counts clients' QUIC traffic in flows. A flow is all the QUIC traffic between one client IP address and UDP port and one server, and it ends once that address and port have sent nothing for a minute. A connection that moves to a new address starts a new flow, and the old flow stays until its minute runs out.

A browser that speaks HTTP/2 uses one connection to a server for its pages, requests and live updates. Other browsers hold one connection for each request and each open socket, so many open tabs can use up the server's 32. A browser with WebTransport opens one QUIC connection for pages and requests and one for each open socket, and connections that share an address and port share a flow. When a network reaches its flow limit, the relay refuses a QUIC handshake that would need another flow. A socket refused this way opens as a WebSocket, which counts toward the connection limits. If the refusal does not reach the browser within 3 seconds, the page's later sockets open as WebSockets too. Each node that reaches a hub through the relay also holds one connection or flow. The relay refuses further connections and flows until some finish.

The server compresses the web UI and large API responses, so the bandwidth limit goes further.

Traffic between a linked node and the server skips these limits once it takes a [direct connection](#direct-connections). Browser traffic always passes through the relay.

## Run your own relay

The relay is the `caudra-relay` program, and you can run it on a domain of your own. It needs a host with a public IP address and port 443 free, and a domain whose DNS Cloudflare or Porkbun serves. The issuer answers the certificate authority's DNS challenges for server names through that DNS host's API.

### DNS records

In the zone, point two names at the host with A and AAAA records. [`caudra-relay dns`](#manage-the-zone) can write them, along with every other record the zone needs:

| Name | Serves |
|---|---|
| `relay.example.net` | the relay's API and the servers' tunnels |
| `*.d.example.net` | each server, at `<label>.<name>.d.example.net` |

At Cloudflare, set both to **DNS only**. Cloudflare's proxy would end TLS itself, and the relay must receive it untouched.

The issuer changes two kinds of records under the device zone. It writes a server's `_acme-challenge.<name>.d.example.net` TXT record, and while that record exists it also points `*.<name>.d.example.net` at `_relay.d.example.net` with a CNAME, which it creates before the TXT record. Without the CNAME, the challenge record would hide the server's addresses from the zone's wildcard, and they would stop resolving during each order. The wildcard answers `_relay.d.example.net` with the relay's addresses. The CNAME does not point at `relay.example.net`, because the certificate authority follows it when it looks up CAA records, and the relay's name allows only TLS-ALPN-01. Publish no records at `_relay.d.example.net`, so that its CAA lookup comes back empty and the device zone's CAA records apply. The issuer warns at start when it finds CAA records there. The issuer removes the CNAME with the last challenge record for that name. If creating the challenge record fails, the issuer tries to remove the new CNAME at once. At each start, it tries to remove every such CNAME that no challenge record needs, and every CNAME at a bare server name that older issuers wrote.

At Porkbun, every record has a TTL of at least 600 seconds, and the issuer waits up to 5 minutes for a challenge record to reach public resolvers, rather than 2 minutes at Cloudflare.

The relay orders its own certificate for `relay.example.net` with the TLS-ALPN-01 challenge on port 443, whether the issuer runs in the relay or on a host of its own. It orders the certificate when it first starts and renews it. Until it has that certificate, port 443 answers only the certificate authority's challenge, and `/healthz` answers `503`. A relay that already holds a certificate keeps serving it while the certificate authority is unreachable, and replaces it only once the new one is issued.

### Redirect the domain itself

The relay can also answer for the domain itself, such as `example.net`, and redirect every HTTPS request there to a site of your choice. Start it with `--apex-host example.net --apex-redirect https://example.com/`, and publish the relay's addresses at the domain with [`caudra-relay dns --apex-redirect`](#manage-the-zone). The relay answers with `301` and the given URL as `Location`, without the request's path. It also sends `Strict-Transport-Security: max-age=63072000; includeSubDomains; preload`, so the domain can join the browsers' HSTS preload list. That header covers every name under the domain. The relay's name and the servers answer only HTTPS.

The relay orders a separate certificate for the domain, with TLS-ALPN-01 as well. Until it has that certificate, connections to the domain close, and the relay's own name and the servers are not affected. A certificate authority that refuses the domain never delays the relay's own certificate.

Give whatever answers the challenges credentials for that alone:

| DNS host | Credentials |
|---|---|
| Cloudflare | An API token with Zone, DNS, Edit on this one zone only |
| Porkbun | An API key with the `dns` permission only, never `domains`, restricted to this domain and to the address of the host that uses it |

Both let the issuer write the challenge TXT records and the CNAME records at server names. Keep separate credentials for `caudra-relay dns` on your own machine.

### Start the relay

No release ships `caudra-relay` yet. Build its container image from a checkout of the [source](https://github.com/caudra/caudra):

```bash
docker build -f caudra-relay/Dockerfile -t caudra-relay .
```

Then run it, with the token in `CAUDRA_RELAY_CLOUDFLARE_TOKEN` in your shell:

```bash
docker run --detach --restart unless-stopped --publish 443:443 --publish 443:443/udp \
  --volume /srv/caudra-relay:/data \
  --env CAUDRA_RELAY_HOST=relay.example.net \
  --env CAUDRA_RELAY_DEVICE_ZONE=d.example.net \
  --env CAUDRA_RELAY_DB=/data/registry.db \
  --env CAUDRA_RELAY_ACME_ACCOUNT=/data/acme-account.pem \
  --env CAUDRA_RELAY_ACME_CONTACT=admin@example.net \
  --env CAUDRA_RELAY_CLOUDFLARE_TOKEN \
  --env CAUDRA_RELAY_CLOUDFLARE_ZONE_ID=<zone id> \
  caudra-relay
```

The container runs as UID 10001, which must own `/srv/caudra-relay`. Browsers reach servers over HTTP/3 on UDP port 443, so the host's firewall must allow UDP 443 as well as TCP 443. The relay counts its quotas by client address, and each server counts sign-ins by the address the relay reports. Put nothing in front of the relay that replaces client addresses with its own.

Each flag also reads the variable beside it:

| Flag | Variable | Default | Meaning |
|---|---|---|---|
| `--relay-host` | `CAUDRA_RELAY_HOST` | `relay.caudra.net` | The relay's own name, which serves the API and the tunnels |
| `--device-zone` | `CAUDRA_RELAY_DEVICE_ZONE` | `d.caudra.net` | The zone under which each server gets `<label>.<name>.<zone>`. The relay refuses to start when it equals the relay's name or either lies below the other |
| `--db` | `CAUDRA_RELAY_DB` | required | The SQLite registry of servers, retired names, and certificates |
| `--acme-account` | `CAUDRA_RELAY_ACME_ACCOUNT` | required | The ACME account key, PEM, created on first start |
| `--acme-directory` | `CAUDRA_RELAY_ACME_DIRECTORY` | Let's Encrypt | The certificate authority's ACME directory URL |
| `--acme-contact` | `CAUDRA_RELAY_ACME_CONTACT` | none | The email address of the ACME account |
| `--dns-provider` | `CAUDRA_RELAY_DNS_PROVIDER` | `cloudflare` | The DNS host of the zone, `cloudflare` or `porkbun`. Only a local issuer reads it, and a relay with a separate issuer refuses to start with any DNS credentials |
| `--cloudflare-token` | `CAUDRA_RELAY_CLOUDFLARE_TOKEN` | required with a local issuer at Cloudflare | A Cloudflare API token that may edit DNS in the zone |
| `--cloudflare-zone-id` | `CAUDRA_RELAY_CLOUDFLARE_ZONE_ID` | required with a local issuer at Cloudflare | The Cloudflare zone that holds the relay's name and the device zone |
| `--porkbun-api-key` | `CAUDRA_RELAY_PORKBUN_API_KEY` | required with a local issuer at Porkbun | A Porkbun API key with the `dns` permission on the domain |
| `--porkbun-secret-api-key` | `CAUDRA_RELAY_PORKBUN_SECRET_API_KEY` | required with a local issuer at Porkbun | The secret of that key |
| `--dns-zone` | `CAUDRA_RELAY_DNS_ZONE` | `caudra.net` | The domain that holds the device zone, which Porkbun addresses records by. At Porkbun, the device zone must lie below it |
| `--apex-host` | `CAUDRA_RELAY_APEX_HOST` | none | A name, usually the domain itself, that [redirects](#redirect-the-domain-itself) every HTTPS request. Give it with `--apex-redirect`. It must not be the relay's name or the device zone, nor lie below either |
| `--apex-redirect` | `CAUDRA_RELAY_APEX_REDIRECT` | none | The absolute `https://` URL that the apex host redirects to with `301` |
| `--issuer` | `CAUDRA_RELAY_ISSUER_URL` | `local` | `local` runs the issuer in the relay. An `https://` URL with no path sends server registrations and certificate orders to a [separate issuer](#run-the-issuer-on-a-host-of-its-own) |
| `--issuer-cert-sha256` | `CAUDRA_RELAY_ISSUER_CERT_SHA256` | required with a separate issuer | The SHA-256 of the issuer's certificate, 64 hexadecimal characters |
| `--identity` | `CAUDRA_RELAY_IDENTITY` | required with a separate issuer | The relay's certificate and key toward the issuer, one PEM file, created on first start |
| `--listen` | - | `0.0.0.0:443` and `[::]:443` | An address to accept clients on. Give it once per address. On a host without IPv6, pass `--listen 0.0.0.0:443` |
| `--udp` | `CAUDRA_RELAY_UDP` | `true` | Whether to take QUIC on UDP, for HTTP/3 clients and servers' QUIC tunnels |
| `--udp-listen` | `CAUDRA_RELAY_UDP_LISTEN` | the `--listen` addresses | UDP addresses to take QUIC on, separated by commas. On a host with more than one public address, such as a floating IP beside its own, name each address clients reach. A UDP socket on `0.0.0.0` may answer from another address than the one the client wrote to, and QUIC clients drop those answers |
| `--metrics` | - | `127.0.0.1:9090` | The address of Prometheus `/metrics` and `/healthz` |
| `--drain-secs` | `CAUDRA_RELAY_DRAIN_SECS` | `80`, at most `90` | How long `SIGTERM` waits for open connections |

[Limits](#limits) lists the quota flags. The relay logs JSON to standard output, one event per connection or QUIC flow without its content, and `RUST_LOG` sets the level, `info` by default. `caudra-relay` and `caudra-relay relay` both run the relay.

### Run the issuer on a host of its own

The issuer holds what can obtain a certificate for a server's name: the ACME account, the DNS credentials, and the registry that binds each name to its server's key. Run it as `caudra-relay issuer` on a second host that only the relay can reach, such as over a private network, so that someone who takes over the relay host cannot obtain a certificate for an existing name.

The relay passes each server's signed request on unchanged with the client address it saw, and the issuer checks the signature itself. The relay keeps a copy of its own servers' names, keys, label hashes, and revoked flags to admit tunnels and clients. It asks the issuer for changes every minute, and at once when an answer shows its copy is out of date, and fetches the whole list of its own servers every hour. A server the issuer revokes loses its tunnel within a minute. While the issuer does not answer, the relay answers registrations and orders with `503`, and the issuer counts nothing against any quota.

The issuer trusts the client address the relay reports and the servers the relay says it saw. Someone who takes over the relay host can therefore report false addresses, which spends other networks' registration quota, and report idle servers as seen, which keeps their names from being retired. Neither gets them a certificate. The daily limit on new servers from all networks together caps how many names such a relay can register.

The two hosts prove themselves to each other with self-signed certificates, each pinned by its SHA-256. Each host creates its certificate on first start, then logs its SHA-256 as `pin`. The same value comes from `openssl x509 -in identity.pem -outform DER | sha256sum`. A pin of 64 zeros lets a host start and log its own pin while it admits no peer. Start both hosts that way, copy each pin to the other host, and restart them.

With a separate issuer, the relay holds no DNS credentials. It gets its own certificate with TLS-ALPN-01 under an ACME account of its own, as a relay with a local issuer does. The issuer answers DNS challenges for the device zone only, and its credentials need no access to the relay's name.

Run the issuer with these flags, each of which also reads the variable beside it:

| Flag | Variable | Default | Meaning |
|---|---|---|---|
| `--listen` | `CAUDRA_ISSUER_LISTEN` | required | The address the relay reaches the issuer at |
| `--relays` | `CAUDRA_ISSUER_RELAYS` | required | One bare SHA-256 pin, or location-labeled pins such as `eu=<sha256>,us=<sha256>`. Each pin is 64 hexadecimal characters |
| `--identity` | `CAUDRA_ISSUER_IDENTITY` | required | The issuer's certificate and key toward the relay, one PEM file, created on first start |
| `--db` | `CAUDRA_ISSUER_DB` | required | The SQLite registry of servers, retired names, certificates, and quotas |
| `--device-zone` | `CAUDRA_ISSUER_DEVICE_ZONE` | `d.caudra.net` | The base device zone. Servers get `<label>.<name>.<zone>` with a bare relay pin, or `<label>.<name>.<location>.<zone>` with labeled pins |
| `--acme-account` | `CAUDRA_ISSUER_ACME_ACCOUNT` | required | The ACME account key that orders server certificates, created on first start |
| `--acme-directory` | `CAUDRA_ISSUER_ACME_DIRECTORY` | Let's Encrypt | The certificate authority's ACME directory URL |
| `--acme-contact` | `CAUDRA_ISSUER_ACME_CONTACT` | none | The email address of the ACME account |
| `--dns-provider` | `CAUDRA_ISSUER_DNS_PROVIDER` | `cloudflare` | The DNS host of the zone, `cloudflare` or `porkbun` |
| `--cloudflare-token` | `CAUDRA_ISSUER_CLOUDFLARE_TOKEN` | required at Cloudflare | A Cloudflare API token that may edit DNS in the zone |
| `--cloudflare-zone-id` | `CAUDRA_ISSUER_CLOUDFLARE_ZONE_ID` | required at Cloudflare | The Cloudflare zone that holds the device zone |
| `--porkbun-api-key` | `CAUDRA_ISSUER_PORKBUN_API_KEY` | required at Porkbun | A Porkbun API key with the `dns` permission on the domain |
| `--porkbun-secret-api-key` | `CAUDRA_ISSUER_PORKBUN_SECRET_API_KEY` | required at Porkbun | The secret of that key |
| `--dns-zone` | `CAUDRA_ISSUER_DNS_ZONE` | `caudra.net` | The domain that holds the device zone, which Porkbun addresses records by. At Porkbun, the device zone must lie below it |
| `--metrics` | - | `127.0.0.1:9091` | The address of Prometheus `/metrics` and `/healthz`, which answer as soon as the issuer listens |
| `--drain-secs` | `CAUDRA_ISSUER_DRAIN_SECS` | `80`, at most `90` | How long `SIGTERM` waits for requests and orders in flight |
| `--inactive-days` | `CAUDRA_ISSUER_INACTIVE_DAYS` | `90` | Days without contact before the issuer retires a server's name |
| `--registrations-per-ip` | `CAUDRA_ISSUER_REGISTRATIONS_PER_IP` | `10` | New servers from one IPv4 address or IPv6 /64 a day, by the address the relay saw. An IPv6 /48 gets four times as many |
| `--registrations-per-day` | `CAUDRA_ISSUER_REGISTRATIONS_PER_DAY` | `1000` | New servers from all networks together a day |
| `--orders-per-week` | `CAUDRA_ISSUER_ORDERS_PER_WEEK` | `3` | Certificate orders per server a week, renewals excluded |
| `--new-certificates-per-week` | `CAUDRA_ISSUER_NEW_CERTIFICATES_PER_WEEK` | `40` | New certificates across all servers a week, renewals excluded |

CAA records limit which certificate authority, account, and challenge may issue for each name. For Let's Encrypt, give the device zone `0 issue "letsencrypt.org; accounturi=<issuer account URL>; validationmethods=dns-01"` and `0 issuewild "letsencrypt.org; accounturi=<issuer account URL>; validationmethods=dns-01"`, since each server's certificate is a wildcard. Give the relay's name `0 issue "letsencrypt.org; validationmethods=tls-alpn-01"`. Give the domain itself the same record and `0 issuewild ";"`, since the relay validates the domain with TLS-ALPN-01 too. A certificate authority uses the CAA records closest to a name, so the relay's name and the device zone follow their own records and never the domain's. Without the device zone's record, someone who takes over the relay host could answer the TLS-ALPN-01 challenge for a server's name under an account of their own. The issuer looks up the device zone's CAA records when its account opens, and logs a warning when they let another account or challenge issue. It logs a separate warning when no `issuewild` record lets that account issue, because every server certificate order then fails.

With a bare pin, the issuer serves one relay with no location label. With `--relays eu=<sha256>,us=<sha256>`, it assigns each relay's devices to that relay's location and shares only that location's records with the relay. Each relay must set `CAUDRA_RELAY_DEVICE_ZONE` to `<location>.<issuer device zone>`, for example `eu.d.example.net`. The issuer keeps the base zone, `d.example.net`.

### Manage the zone

`caudra-relay dns plan` prints the changes that would bring the whole zone to what the relay needs, and a digest of those changes, and changes nothing. Review the changes, then pass the digest to `caudra-relay dns apply --plan <digest>`. Apply plans again, and refuses and prints the new plan if the zone changed since. Otherwise it makes the changes, lists the zone again, and fails unless the zone matches. Run both from your own machine. The relay and the issuer never need these credentials. Before planning, the command checks that every record the DNS host lists lies in `--zone`, and stops otherwise, so a Cloudflare zone id for another domain changes nothing. At Cloudflare, give the token DNS Edit on the zone and SSL and Certificates Read, so that the plan can warn while Universal SSL is on. Cloudflare then serves CAA records for its own certificate authorities beside yours.

The command owns every record in the zone. It writes the A, AAAA, and CAA records above, the domain's CAA records included, at a TTL of 300 seconds or the DNS host's minimum. Beside the A and AAAA records of `*.d.example.net`, or `*.<location>.d.example.net` with locations, it writes the HTTPS record `1 . alpn="h3,h2"`, so a browser can use HTTP/3 on its first visit to a server's address. The relay's name and the domain get no HTTPS record. The zone takes no mail. The domain and the device names get a null MX record, the domain gets `v=spf1 -all`, `_dmarc` rejects all mail, and `*._domainkey` holds an empty DKIM key. The device names get no wildcard TXT record, because it would answer for a server's `_acme-challenge` name until the challenge record spreads, and resolvers would keep that answer past the issuer's deadline. The DMARC record already covers mail from device names.

The command deletes every other record, except NS and SOA records and the issuer's `_acme-challenge` records. It also leaves every CNAME from `*.<name>.d.example.net` or a bare server name to `_relay.d.example.net` alone, even one without a challenge record beside it, because the issuer may be about to create that record. Only the issuer removes these CNAMEs. It changes a record in place when one of the same name and type exists, so that no name stops resolving. A name that holds a CNAME, or Porkbun's ALIAS, can hold no other record, so the command changes that record's type in place instead. Apply changes records in place first, then creates records, then deletes them. It stops at the first change that fails, prints which changes it made and which it did not, and exits with an error, so it never deletes a record before the records that replace it exist. Plan lines start with `+` for a record to create, `~` for one to change, and `-` for one to delete:

```bash
caudra-relay dns plan --dns-provider porkbun --zone example.net --device-zone d.example.net \
  --relay-ipv4 192.0.2.1 --relay-ipv6 2001:db8::1 \
  --acme-account-url https://acme-v02.api.letsencrypt.org/acme/acct/<id>
caudra-relay dns apply --plan <digest> --dns-provider porkbun --zone example.net \
  --device-zone d.example.net --relay-ipv4 192.0.2.1 --relay-ipv6 2001:db8::1 \
  --acme-account-url https://acme-v02.api.letsencrypt.org/acme/acct/<id>
```

For multiple locations, replace `--relay-ipv4` and `--relay-ipv6` with one `--location <id>=<ipv4>,<ipv6>` per location. The single-relay and location flags cannot be combined. For example, `--location eu=192.0.2.1,2001:db8::1 --location us=192.0.2.2,2001:db8::2` publishes regional relay names and device zones. In `CAUDRA_DNS_LOCATIONS`, separate the entries with spaces. If the domain itself redirects, also pass `--apex-redirect --apex-location eu` to choose the relay that serves it.

When you remove a location, delete its leftover `_acme-challenge` TXT records and `*.<name>.<location>.d` and `<name>.<location>.d` aliases by hand.

Each flag also reads the variable beside it:

| Flag | Variable | Default | Meaning |
|---|---|---|---|
| `--dns-provider` | `CAUDRA_DNS_PROVIDER` | `cloudflare` | The DNS host of the zone, `cloudflare` or `porkbun` |
| `--cloudflare-token` | `CAUDRA_DNS_CLOUDFLARE_TOKEN` | required at Cloudflare | A Cloudflare API token with DNS Edit on the zone |
| `--cloudflare-zone-id` | `CAUDRA_DNS_CLOUDFLARE_ZONE_ID` | required at Cloudflare | The Cloudflare zone id |
| `--porkbun-api-key` | `CAUDRA_DNS_PORKBUN_API_KEY` | required at Porkbun | A Porkbun API key with the `dns` permission on the domain |
| `--porkbun-secret-api-key` | `CAUDRA_DNS_PORKBUN_SECRET_API_KEY` | required at Porkbun | The secret of that key |
| `--zone` | `CAUDRA_DNS_ZONE` | `caudra.net` | The domain |
| `--device-zone` | `CAUDRA_DNS_DEVICE_ZONE` | `d.caudra.net` | The zone under which each server gets `<label>.<name>.<zone>` |
| `--relay-host` | `CAUDRA_DNS_RELAY_HOST` | `relay.<zone>` | The relay's own name |
| `--relay-ipv4` | `CAUDRA_DNS_RELAY_IPV4` | required without locations | The single relay's IPv4 address. Cannot be combined with `--location` |
| `--relay-ipv6` | `CAUDRA_DNS_RELAY_IPV6` | required without locations | The single relay's IPv6 address. Cannot be combined with `--location` |
| `--location` | `CAUDRA_DNS_LOCATIONS` | none | A location as `<id>=<ipv4>,<ipv6>`. Repeat the flag per location, or separate entries with spaces in the variable |
| `--acme-account-url` | `CAUDRA_DNS_ACME_ACCOUNT_URL` | required | The issuer's production Let's Encrypt account URL, which the device zone's CAA record names |
| `--apex-redirect` | `CAUDRA_DNS_APEX_REDIRECT` | off | Publish the relay's A and AAAA records at the domain itself too, for a relay started with `--apex-host` and `--apex-redirect`. It only adds these records. The redirect URL is a flag of the relay |
| `--apex-location` | `CAUDRA_DNS_APEX_LOCATION` | required with locations and apex redirect | The location whose relay serves the domain's redirect. Cannot be used with the single-relay address flags |
| `--plan` | `CAUDRA_DNS_PLAN` | required by `apply` | The digest that `dns plan` printed for the changes you reviewed |

### Revoke a server

`caudra-relay issuer revoke <id or name>` marks a server's current certificate revoked in the registry, then asks the certificate authority to revoke it. Within the hour, the server sees it revoked and orders a new certificate with a fresh key under the same name. Add `--device` to revoke the server itself. Its orders in flight fail, every certificate it holds is revoked, its name is never given out again, and the relay drops its tunnel within a minute.

The registry keeps each certificate it marked revoked until the certificate authority confirms the revocation or the certificate expires. When the certificate authority does not confirm one, the command fails and says so. Run the same command again. It finishes the certificates the certificate authority has not confirmed and marks nothing new. The issuer also retries them every 5 minutes. The command opens the ACME account before it changes anything, so a missing or unreadable account key leaves the registry as it was.

The command reads `--db`, `--acme-account`, and `--acme-directory` from the same variables as the issuer, and runs beside a running issuer. For a relay with the issuer built in, pass the relay's `--db` and `--acme-account` instead.

### Point Caudra at it

Set `relay` and `device_zone` under [`[connect]`](/docs/configuration/#connect) in the global `caudra.toml`, then restart `caudra serve`:

```toml
[connect]
relay = "https://relay.example.net"
device_zone = "d.example.net"
```

The relay URL must use `https`. Leave `location` unset or `auto`. A server that registered with another relay checks that the new relay answers, queues the old device for background revocation, and registers under a new name when it starts. It does not wait for the old relay to answer.
