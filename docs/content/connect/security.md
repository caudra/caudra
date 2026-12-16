---
title: "Relay trust and limits"
description: "What the Caudra Connect relay sees, who you trust when you use it, and the limits it enforces."
---

## What the relay sees

The relay sees connection details, including the secret label in your Connect address. Only the client and `caudra serve` hold the keys that encrypt traffic after the first TLS handshake messages.

| Visible to the relay | Details |
| --- | --- |
| Requested server name | The TLS handshake exposes the full name over TCP and QUIC. Anyone can derive the initial QUIC keys from the packet |
| Client IP address | Includes every address a QUIC connection moves to |
| QUIC connection IDs | Include a route that identifies the destination server |
| Traffic volume and timing | Opening and closing times and bytes transferred |

See the [trust model](#trust-model) for the risks if someone controls the relay or the certificate issuer.

### Secret labels

The secret label keeps someone who knows only the public server name from reaching the sign-in page. Treat the full address as a private link.

- Certificate Transparency logs publish the wildcard `*.<name>.<location>.d.caudra.net`. The random name reveals nothing about you. The wildcard omits the label.
- The relay closes connections with a missing or incorrect label before they reach your server or count against the [client network limit](#abuse-and-limits).
- The label appears in DNS lookups and TLS handshakes in clear text. Browser history, bookmarks, sign-in links, QR codes, and `caudra link` commands also contain it.
- Anyone with the full address can open the sign-in page. Signing in still requires a one-time code.

The relay accepts 4 label changes per server in 24 hours. Beyond that limit, it keeps the current label and the server retries later.

| Event | Effect |
| --- | --- |
| [Address rotation](/docs/connect/#rotate-the-address) | The old address works until the relay accepts the new label |
| Server loses its saved label | `caudra connect status` and the web UI show `Waiting for the relay to accept a new address.` Until then the server shows no Connect address and gives none to browsers or nodes |
| First start after upgrading a server registered without labels | The server creates a label and orders a new certificate. The old address stops working. Sign in again at the new address. LAN and tailnet nodes learn it on their next link. Connect-only nodes need new invitations |
| Relay cannot store labels | `caudra connect status` reports `the relay predates secret-label addresses, and its operator must upgrade it`. The server has no Connect address until then |
| New registration from a version without labels | A relay that supports labels refuses registration |

## Trust model

Browsers rely on TLS and public certificate authorities, so you trust the issuer's operator with browser traffic. [Linked nodes](/docs/serve/nodes/) authenticate the hub independently of TLS.

| Who controls what | What they can do |
| --- | --- |
| Hosted relay machine alone | An attacker can see metadata and refuse connections but cannot obtain a certificate for your name |
| Issuer | Obtain a certificate without your server requesting one, then use it to read and change browser traffic. The issuer holds the DNS token and the only certificate authority account the device names' CAA records allow |
| Malicious relay or issuer serving linked nodes | Cannot read the link. Both peers authenticate it with Noise keys pinned at pairing. Noise combines ML-KEM-768 with X25519 independently of TLS, so recorded links stay private against future quantum computers |

The hosted issuer runs on a separate machine unreachable from the internet. It verifies every request signature and permanently binds each name to the registering server's key. Your server keeps its [TLS private key](/docs/connect/#certificates).

To control both the DNS credentials and the certificate authority account, [run your own relay](/docs/connect/self-host/) with `--issuer local`, the default. A tailnet or a direct link bypasses the relay.

### Certificate Transparency warnings

`caudra connect status` and the `caudra connect` page warn when a logged certificate for your name uses a key your server never made.

If you see either warning, stop opening the Connect address in browsers. Use a tailnet, a direct link, or [your own relay](#trust-model).

| Warning | Risk |
| --- | --- |
| `Warning: a logged certificate for this device's name has a key this device never made.` | Someone else obtained a certificate, most likely the issuer's operator or someone with access to its DNS or certificate authority account |
| `Warning: someone may be flooding the log for this device's name.` | [crt.sh](https://crt.sh) lists more than 500 certificates. Checks cover only the newest 500, so older foreign certificates can go undetected |

For a foreign certificate:

- Status shows its serial number, issuer, validity, and log entry link. The web UI removes the address link and copy button, leaving plain text.
- The server logs the warning once. It stays visible until 30 days after expiry. Status lists the 100 foreign certificates that expire last and counts the rest.

### Certificate checks and unknown results

While Connect is on, the server checks public Certificate Transparency logs for foreign certificates. A clean check means only that [crt.sh](https://crt.sh) showed none at that time.

Browsers require signed promises from public logs to publish trusted certificates. Publication can take hours. The crt.sh index can lag by weeks or miss entries.

- The server searches for `<name>.<location>.d.caudra.net`, its wildcard, and all names below it. The query never includes the secret label.
- Only your server knows which TLS keys it made. It records each key before sending the order, so even a lost reply leaves a record for comparison with logged public keys.
- A check runs when Connect starts and again periodically.

`Certificate Transparency: unknown. The last check failed:` gives the reason. Status shows when the last full check succeeded. A foreign certificate can go undetected until checks succeed again.

| Reason | When the result is unknown |
| --- | --- |
| Current certificate missing from crt.sh | After its first 24 hours of validity, until it appears. Before then, or without an issuer certificate, a check can still be clean |
| Log unavailable, unreadable entry, or unreadable local certificate or key history | Until the server completes a check |
| Incomplete key history | If the server cannot load its record or save it before replacing a certificate or dropping an order, it can mistake its own key for a foreign one. It applies the rules in [Lost TLS key history](#lost-tls-key-history) |

### Lost TLS key history

If the server loses its key history, it uses each logged certificate's validity start to decide whether to warn about a key it has no record of.

- Validity starts more than 1 hour after the loss: the server warns at once.
- Validity starts earlier: the certificate could be the server's own, so the server withholds the warning. The result stays unknown until 30 days after that certificate expires, even if crt.sh stops listing it.

## Abuse and limits

Connect limits access to your own server by counting distinct client networks per device over the last 24 hours. One IPv4 address or IPv6 `/48` counts as a network.

- At 32 networks, the relay flags the device for review. It refuses additional networks until one counted network goes 24 hours without connecting. Counted networks keep working. `caudra connect status` and the web UI show `New client networks are refused until` with the time.
- `Registering` lasts a few seconds for local proof of work once per new device. A relay can ban registrations from a network or close a location to new registrations. Existing devices keep working. Caudra shows the refusal and retries at increasing intervals.
- Suspension turns Connect off, disables the address, and revokes the certificate. Device files and the suspension record survive restarts. Enabling Connect again cannot register another device.

To start over after suspension, run `caudra connect forget`, then `caudra connect`. Appeal or report abuse at [abuse@caudra.ai](mailto:abuse@caudra.ai). You can also use the [abuse report page](https://caudra.ai/connect-abuse/).

### Hosted logs and abuse checks

Hosted relays retain one log line per connection or [QUIC flow](#how-connections-and-flows-count) for 30 days.

| Record or check | Data used |
| --- | --- |
| Connection log | Device, name, location, client address, transport, time, duration, bytes transferred, and how it ended. Logs exclude content and the requested server name, including the secret label |
| Automatic checks of reported addresses | Abuse feeds and urlscan.io supply labelled addresses. Only current labels or those held within the last year count, even after rotation. A bare name or a label the server never held cannot trigger suspension from a report |
| Google Web Risk | The issuer stores only label hashes and queries the bare name. Matches cover that name or a parent zone, never a labelled address |

## Limits

`caudra-relay` enforces these defaults, and a relay you run sets its own with the flag beside each. With a [separate issuer](/docs/connect/self-host/#run-the-issuer-on-a-host-of-its-own), set the flags for new servers, certificate orders, and name retirement on the issuer. Set the others on the relay.

- New servers, registration attempts, API requests, connections, QUIC flows, and QUIC handshakes count one IPv4 address or IPv6 `/64` as a network. All `/64`s in one `/48` also share a limit four times as high.
- Network bans and [client network counts](#abuse-and-limits) use one IPv4 address or an entire IPv6 `/48`.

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

If `caudra connect status` reports a retired name, the server cannot reconnect. Run `caudra connect forget`, then `caudra connect`, to register a new name.

### How connections and flows count

The relay counts TCP connections and client QUIC flows separately. Both relay-wide connection limits also count servers' QUIC tunnels.

A flow covers one client IP address and UDP port talking to one server. It expires after 1 minute of silence from that address and port. Changing addresses starts a new flow while the old one counts until expiry.

| Client | Usage per server |
| --- | --- |
| HTTP/2 browser | One connection for pages, requests, and live updates |
| HTTP/1.1 browser | One connection per request and open socket. Multiple tabs can exhaust the 32 connections |
| WebTransport browser | One QUIC connection for pages and requests, plus one per open socket. Connections sharing an address and port share a flow |
| Linked node | One connection or flow through the relay. [Direct connections](/docs/connect/#direct-connections) bypass these limits |

Browser traffic to a Connect address always uses the relay.

At a limit, the relay refuses additional connections or flows until capacity returns. A QUIC handshake that needs another flow fails at the network limit. The socket opens as a WebSocket and counts against connection limits. If the refusal takes longer than 3 seconds, [later sockets on the page](/docs/connect/#browser-sockets) also use WebSockets.
