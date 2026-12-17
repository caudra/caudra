---
title: "Caudra Connect"
description: "Reach Caudra Serve from anywhere through an encrypted tunnel, without a VPN or an inbound port."
---

`caudra connect` gives [`caudra serve`](/docs/serve/) an HTTPS address that browsers, [linked nodes, and TUIs](/docs/serve/nodes/) can reach through a relay.

```mermaid
flowchart LR
  B[Browser] -->|HTTPS| R[Relay]
  T[TUI] --> N[caudra node]
  N -->|link| R
  R -->|tunnel| S[caudra serve]
```

The server opens one outbound tunnel, so Connect works behind NAT and firewalls without a VPN or an inbound port. TLS ends at `caudra serve`. The private key stays on your machine, so the relay forwards encrypted traffic it cannot read.

## Set up

`caudra connect` turns on Connect and saves `enabled = true` under [`[connect]`](/docs/configuration/#connect) in the global `caudra.toml` for future starts.

1. Start `caudra serve`. Without a running server, `caudra connect` saves the setting and prints `caudra connect is on. No Caudra server runs; caudra serve connects when it starts.`
2. Run `caudra connect`. The command waits up to 15 seconds for the tunnel.
3. Use the sign-in link on another device or run the `caudra link` command on another machine. Each works once within 5 minutes.

On first registration, the relay assigns a random name it never reuses. The server generates a secret label of 128 random bits. The hosted address is `https://<label>.<name>.<location>.d.caudra.net`. The relay stores only a hash of the label.

Example output, shortened:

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

Only a terminal shows the QR code. Until the [certificate](#certificates) arrives, the output includes `Browsers wait for its certificate. Linked nodes reach it meanwhile.` instead of a sign-in link.

| Command | Effect |
| --- | --- |
| `caudra connect status` | Shows registration and connection status, address, certificate expiry, tunnel transport, HTTP/3 availability, and tunnel or certificate errors. Exits with code 1 if no server runs |
| `caudra connect disable` | Closes the tunnel and sets `enabled = false`. The server keeps its name and certificate. Run `caudra connect` to restore the address |
| `caudra connect forget` | Removes the active and kept devices locally and queues [revocation](#device-revocation), even without a running server. The next `caudra connect` registers a new device |
| `caudra connect rotate` | [Changes the secret label](#rotate-the-address) and revokes devices kept at other locations |

Right after you turn Connect off, enabling it again can fail with `caudra connect is busy with another change. Try again in a moment.` for a couple of seconds while the tunnel closes.

### Connect in the web UI

Open `Settings` > `Manage` > `caudra connect` to see the address and setup progress on the [server page](/docs/serve/web-ui/#server-pages).

- The badge reads `Off`, `Registering`, `Connecting`, `Waiting for address`, `Waiting for certificate`, `Online`, `Error`, or `Suspended`.
- During setup, icons mark `Register with the relay`, `Open the tunnel`, `Get a public address`, `Get an HTTPS certificate`, and `Reachable from anywhere`.
- The card shows the address as text with the reason for the wait. Once browsers can reach it, the link opens in a new tab and a button copies it. Errors and warnings stay on the card.
- `Details` shows what each step awaits, the location, tunnel transport, certificate expiry, and last Certificate Transparency check. It includes `Rotate address` and `Forget`. `Enable` and `Disable` save the same setting as the CLI.

### Device revocation

`caudra connect forget` and moves to or from a self-hosted relay retire the old device even if its relay is unreachable.

| Owner-only files in the [state directory](/docs/configuration/#directory-layout) | What the server keeps |
| --- | --- |
| `connect/` | Active keys and certificates |
| `connect-kept/` | Devices available for a [move back to a hosted location](#locations) |
| `connect-retiring/` | Old identities saved before removal from active use. Caudra never reuses them |

- Offline `forget` tries revocation once and reports if `caudra serve` must finish it later.
- Even with Connect off, `caudra serve` keeps retrying until the relay confirms revocation or confirms a registered device is gone.
- Pending retirements never expire and do not appear in `caudra connect status`. The server logs repeated failures.

To abandon revocation for a relay that is gone permanently, stop `caudra serve` and delete the device's file under `connect-retiring/`. Caudra then cannot revoke that device if the relay returns.

## Locations

Hosted devices use one of two relay locations.

| Location | Relay | Device address |
| --- | --- | --- |
| Europe, Falkenstein, Germany (`eu`) | `https://eu.relay.caudra.net` | `<label>.<name>.eu.d.caudra.net` |
| United States, Ashburn, Virginia (`us`) | `https://us.relay.caudra.net` | `<label>.<name>.us.d.caudra.net` |

`Closest (automatic)` chooses the fastest reachable relay at registration, as measured from `caudra serve` through any proxy or VPN. If neither answers, registration retries later. Restarts, network changes, and switching back to automatic selection keep an existing hosted device in place.

Choose `Location` under `Details` on the `caudra connect` page or run one of these commands. Choosing a location also enables Connect.

| Command | Global `caudra.toml` under `[connect]` |
| --- | --- |
| `caudra connect --location auto` | `location = "auto"` (default) |
| `caudra connect --location eu` | `location = "eu"` |
| `caudra connect --location us` | `location = "us"` |

- `caudra connect status` shows the region and whether Connect chose it automatically.
- With the default setting, a legacy device outside the hosted locations moves on the next server start or enable.
- For a [self-hosted relay](/docs/connect/self-host/), set `relay` and leave `location` unset or `"auto"`. Only self-hosted relays use `device_zone`. Hosted addresses always use `d.caudra.net`.

### Move between hosted locations

A move gives the server a different address and keeps the previous device for a return trip.

```mermaid
flowchart TD
  A[Move to a reachable location] --> B{Kept device there?}
  B -->|no| C[Register a new random name]
  B -->|yes| D{Relay still knows it?}
  D -->|no| E[Queue revocation]
  E --> C
  D -->|yes| F{Certificate expired?}
  F -->|yes| G[Renew under the same name]
  F -->|no| H[Reuse the address and certificate]
```

1. Confirm the move in the web UI or CLI, even for plain `caudra connect` if enabling moves the device. The CLI shows the old address and the destination address or its pattern if registration assigns the name. For scripts, pass `--yes`.
2. If another client changes the device before confirmation takes effect, refresh the status and confirm again.
3. Sign in at the new address. Nodes with LAN or tailnet access learn it automatically. Nodes with only Connect access need new invitations.

Editing `location` by hand moves a device outside that location at the next server start without confirmation.

- Caudra checks that the destination answers before moving. It keeps the old name, label, and certificate in `connect-kept/`. The old tunnel closes, so its address, bookmarks, and QR codes stop working. The [certificate watch](/docs/connect/security/#trust-model) covers only the active device.
- Returning to a kept device restores its address, bookmarks, and QR codes. The relay forgets devices after 90 days without contact.
- [Rotating the address](#rotate-the-address) or running `caudra connect forget` revokes kept devices.

### Hosted data locations

Each hosted relay holds only its region's devices. An EU device's tunnel, traffic, DNS answers, and relay copy stay in the EU.

One EU issuer stores every device's name, public key, certificates, and registration network, including those of US devices. Certificate Transparency logs publish device names and omit secret labels.

## Browsers

Open the sign-in link from `caudra connect` or scan its QR code. [Sign-in](/docs/serve/sign-in/) applies to one address, so a browser signed in on your LAN signs in again at the Connect address.

- With a valid certificate, `caudra serve pair` and `Pair a device` list `caudra connect` first. All interfaces share the one-time code. While the certificate is pending, they say that the address waits for it and list the other interfaces.
- While Connect is on, the server accepts HTTPS for its Connect address without an `allowed_hosts` entry.
- When the relay accepts QUIC, HTTP/2 and HTTP/1.1 responses advertise HTTP/3 in `Alt-Svc`. Browsers can switch on a later request. HTTP/3 connections survive tunnel reconnects and browser network changes.
- To keep browsers on HTTP/2 and HTTP/1.1, set `http3 = false` under [`[connect]`](/docs/configuration/#connect) and restart `caudra serve`. The server refuses HTTP/3, so even browsers that remember it fall back to HTTP/2 immediately. `caudra connect status` and the web UI show whether HTTP/3 is on and why it is off.

### Browser sockets

With HTTP/3 on, browsers that support WebTransport use it for chats, terminals, the workbench, and the browser viewer.

| WebTransport result | Socket behavior |
| --- | --- |
| Session fails to open | That socket opens as a WebSocket |
| Browser cannot start a session or it takes longer than 3 seconds to open | This and later sockets use WebSockets until the page reloads |
| Session fails after opening | The socket closes without a WebSocket retry |

The [Android app](/docs/mobile/addresses/) also opens sockets to hosted Connect addresses over HTTP/3.

### Tunnel transport and proxies

`caudra connect status` shows whether QUIC or a WebSocket carries the server's tunnel. HTTP/3 works over either tunnel.

- If QUIC cannot reach the relay, the server uses a WebSocket and tries QUIC again later.
- Switching to QUIC closes HTTP/2 and HTTP/1.1 connections on the WebSocket tunnel. Browsers reopen them. HTTP/3 connections stay open.
- The tunnel follows Caudra's proxy settings, including `NO_PROXY`. Through an `http://` proxy it uses HTTP `CONNECT` with optional Basic authentication and always uses a WebSocket. Other proxy schemes produce a status error instead of a direct connection.

## Linked nodes

Run the `caudra link` command from `caudra connect` to pair a node through the relay. A [TUI on that machine](/docs/serve/link-tui/) reaches the hub through `caudra node`.

Nodes can link as soon as the server registers, even while it presents a self-signed certificate. At a Connect address, nodes skip TLS certificate verification. Inside TLS, the Noise handshake verifies the hub key pinned at pairing over either transport. The invitation secret never crosses the network.

At a Connect address, a node tries a WebSocket over HTTP/3 on QUIC and TCP, and the first connection to open carries the link. These links use TCP only:

- links to direct and Tailscale addresses
- links through an HTTP proxy
- links to a server with `http3 = false`, which refuses QUIC at its Connect address

### Address fallback

A linked node can follow its hub off the local network and return without pairing again. To link, the node tries addresses in this order:

1. The last working address, recorded as `url` in `link/hubs.json`, while the hub still lists it.
2. The hub's direct and Tailscale addresses, waiting up to 3 seconds for each.
3. The Connect address, if the hub lists it.

- The hub sends its direct addresses except loopback, its Tailscale addresses, and its Connect address when enabled. The node replaces `addresses` in `link/hubs.json` on each link and each change. An older pairing has only its original address until it links once.
- Editing `url` alone cannot direct the node to an unlisted address.
- On a relay link, the node checks the direct and Tailscale addresses again in the background. Checks skip addresses that require a proxy.
- With [direct connections](#direct-connections) on, a TCP link to a LAN or Tailscale IP also tries QUIC on that IP at the hub's direct port, under the Connect host name, in the same background checks. A failed attempt leaves TCP in place. Links made by host name, such as `studio.local`, stay on TCP.
- After the Noise handshake succeeds, the node opens the new link before the hub closes the old one. Sessions stay online. The page reopens affected sockets over the new link, and the node records the new address as last working.

[`Nodes`](/docs/serve/nodes/) shows the route (`LAN`, `Direct`, `Tailscale`, `Relay`, or `This machine`) and transport (`QUIC` or `TCP`), for example `Relay · QUIC`.

## Direct connections

Direct connections let remote nodes bypass the relay over the internet. They default to off because they disclose the server's public IP address to paired nodes and devices.

To enable direct connections, set this in the global `caudra.toml` and restart `caudra serve`:

```toml
[connect]
direct = true
```

The server accepts QUIC on the UDP port it uses for its tunnel.

| Address | Availability |
| --- | --- |
| Public address and port reported by the relay, plus each global IPv6 address at that port | No public offer with a WebSocket tunnel or a proxy |
| LAN and Tailscale addresses at the same port | For QUIC on those networks only. Hole punching skips them |

- Compatible nodes receive the addresses over their link without saving them to `link/hubs.json`. During [background checks](#address-fallback) on a relay link, nodes try public addresses after direct and Tailscale addresses. They skip public addresses if the Connect address requires a proxy.
- The node uses the Connect host name and verifies the server key with Noise. `/link` and `Nodes` mark a public link `Direct`.
- Signed-in devices get the `direct` list and host name from `GET /api/addresses`. [Android](/docs/mobile/addresses/) uses them for chat and terminal sockets. Browsers never use them.

Direct connections require the current secret label in the TLS server name. The server closes connections without it, rejects requests for other hosts, and counts failed [sign-ins](#sign-ins-from-the-internet) against the source address.

- New clients must prove their address. The limit is 8 simultaneous direct connections per address.
- Disabling Connect, forgetting the device, suspension, or revocation closes the socket and all its connections.

### Hole punching

Hole punching lets a client and server behind routers or firewalls try a direct QUIC connection when unsolicited UDP traffic cannot get through.

When no offered public address answers, a node linked through the relay over QUIC asks the server to punch a hole. Both ends send packets to each other's public address, and the node dials again. If that fails, the node stays on the relay.

- A server with public IPv6 and an open UDP port needs no punching.
- Punching fails if UDP to the relay is blocked or both routers assign a different public port per destination, as on many mobile and some corporate networks.
- A phone using IPv6 to reach the relay can still punch toward an IPv4 server if the phone also has IPv4 connectivity.
- Both ends log at `info` whether a round got through.

### Direct connection status

`caudra connect status` and `Direct connections` under `Details` on the `caudra connect` page show whether direct connections are on, the addresses, and counts of nodes and devices connected directly or through the relay.

The CLI explains missing addresses:

- `No public address, because the tunnel runs over a WebSocket and the relay sees no UDP address for this server.`
- `No public address, because the relay did not report one. The relay may need an update.`
- `No IPv6 address, because this machine has no global IPv6 address.`

`Devices` and `Nodes` show `Direct · IPv6`, `Direct · Public address`, or `Direct · Hole-punched`. Local QUIC connections show `Tailscale · QUIC` or `LAN · QUIC`.

## What the relay sees

The [relay](/docs/connect/security/) sees server names, client addresses, and connection times. Traffic content stays encrypted.

## Trust model

The issuer's operator can [obtain a certificate for your server's name](/docs/connect/security/#trust-model).

## Rotate the address

Rotate a Connect address exposed in a screenshot or forwarded link to replace its secret label while keeping the name and certificate.

Rotation leaves browser sign-ins and node pairings intact. For a lost or compromised device, [sign it out](/docs/serve/sign-in/#devices) in `Devices` and [revoke its nodes](/docs/serve/nodes/) before rotating. Anyone with the new address still needs to sign in.

Rotation needs Connect on and the relay holding the current label. Otherwise the command explains why it cannot rotate and changes nothing.

1. Run `caudra connect rotate` or choose `Details` then `Rotate address` on the `caudra connect` page.
2. Confirm the current address. Without a terminal, pass `--yes`. If another change is in progress, retry in a moment.

Rotation revokes devices kept at other hosted locations permanently. Returning to one registers a new name.

### After the relay accepts a rotation

The old Connect address stops working once the relay accepts the new label hash. The tunnel stays open.

| Client or connection | What changes |
| --- | --- |
| Old address | The relay refuses new connections. The server rejects new requests even on existing connections. Open sockets, including live updates and terminals, stay open until they close |
| Bookmarks, sign-in links, and QR codes | Those for the old address stop working |
| Browser that started rotation at the old address | If still signed in when the relay accepts, it opens the new sign-in link when available |
| Other browsers | Sign in again at the new address |
| Linked nodes | Keep the link and receive the new address over it, even with only Connect access |
| Offline node with only Connect access | Needs a new invitation |
| [Mobile app](/docs/mobile/addresses/) | Learns the address on its next local or Tailscale connection. With only Connect access, pair again |

### Pending or refused rotations

`caudra connect status` and the web UI show `Address rotation pending:` with the reason while a rotation waits. The current address keeps working.

| Condition | Server behavior |
| --- | --- |
| Relay limit of 4 label changes per server in 24 hours | Retries until accepted |
| Uncertain reply, including network failure | Retries. From just before submission until a definite reply, the server also answers at the new address, even after restart |
| Relay predates labels or rejects the request as malformed | Ends rotation unless an earlier attempt could have succeeded. The refusal stays visible until you rotate again or forget the device |
| Other refusal | Retries at the next device check |
| Server restarts | Switches immediately if acceptance was saved. Otherwise keeps the pending label and retries |
| Connect off | Hides pending rotation until Connect starts again and resumes it |

If you rotate from the current address, the web UI warns when you need a sign-in link from another signed-in device or `caudra serve pair`.

| When | Warning begins with |
| --- | --- |
| Rotation waits | `This browser uses the current address. Once the relay accepts the new one, this browser can no longer reach this server here.` |
| Rotation finishes without a sign-in link | `This browser can no longer reach this server at its old address.` |
| Rotation fails and the server stops answering | `The rotation failed and this server no longer answers here, so it may have moved to a new address that this browser cannot reach.` |

## Sign-ins from the internet

Anyone who knows the Connect address can reach the sign-in page. A code has 256 random bits, works once, and expires after 5 minutes.

- After 10 failed sign-ins in a minute from one IPv4 address or IPv6 `/64`, further attempts from that network get `429 Too Many Requests`. Successes and other networks do not count against that limit.
- Each sign-in prints the browser and source address in the server terminal. If you did not initiate one, someone else used a link. Sign every device out in [`Devices`](/docs/serve/sign-in/#devices).

## Certificates

`caudra serve` starts with a self-signed certificate that nodes accept and browsers refuse. It generates a TLS key locally and sends only a certificate request to the relay.

| Event | Result |
| --- | --- |
| First order | The relay orders a wildcard such as `*.quiet-otter-7f3k.eu.d.caudra.net`. The private key stays on the server |
| Certificate arrives | Before presenting it or showing the browser link, the server checks its key and requires exactly the wildcard below its own name. After a mismatch it asks again later |
| Restart or renewal | The certificate survives restarts. The server renews with a fresh key in the certificate authority's renewal window |
| Relay reports the certificate revoked | The server immediately orders a replacement with a fresh key and presents the old certificate until the new one arrives |
| Let's Encrypt weekly limit on new certificates per domain | New names on the default relay wait. `caudra connect status` reports the delay. Nodes still link. Renewals do not count |
| Certificate authority unreachable | The relay refuses orders without counting them. The server retries later |

## Abuse and limits

Connect is for access to your own server. The relay [limits how many client networks reach each device](/docs/connect/security/#abuse-and-limits).

## Limits

`caudra-relay` sets [configurable limits](/docs/connect/security/#limits) on registrations, certificate orders, connections, and bandwidth.

## Run your own relay

You can [run `caudra-relay` on your own domain](/docs/connect/self-host/).
