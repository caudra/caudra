---
title: "Relay trust and limits"
description: "What the Caudra Connect relay sees, who you trust when you use it, and the limits it enforces."
---

## What the relay sees

The relay sees:

- the server name each client asks for in its TLS handshake, secret label included
- each client's IP address, and every address a QUIC connection moves to
- the connection IDs of QUIC packets, which start with a route the relay gives each server so that it knows where to send each packet
- when connections open and close, and how many bytes they carry

Over QUIC, a client's first packets carry its TLS handshake under keys that anyone can derive from the packet, so the relay reads the server name there as it does over TCP. Over TCP and QUIC alike, the client and your server encrypt everything after the first messages of the handshake with keys that only they hold.

A link between a node and its hub stays private even from a relay operator who turns malicious. The Noise keys both sides pinned when they paired authenticate the link, and the link does not rely on TLS. Its handshake adds ML-KEM-768 to X25519 on its own, so link traffic a relay records stays private from a future quantum computer, whatever key exchange the TLS around it used. See [Linked processes](/docs/serve/nodes/).

Browsers rely on TLS and the public certificate authorities. The default relay keeps the account that orders certificates and the DNS token for the device names on a separate issuer host, which the internet cannot reach. That issuer binds each name to the key of the server that registered it, checks every request signature itself, and never moves a name to another key. Someone who takes over the relay host can therefore see traffic metadata and turn servers away, but cannot get a certificate for your server's name. Whoever runs the issuer can get one, as the [trust model](#trust-model) explains.

Certificate Transparency logs publish every certificate, so anyone can learn your server's name. The name is random and says nothing about you. The certificate names only `*.<name>.<location>.d.caudra.net`, so the logs never show the secret label. The relay closes every connection whose server name lacks the right label before it reaches your server or counts against the [client network limit](#abuse-and-limits). A scanner that reads the logs finds the name but cannot reach your sign-in page.

The label is not a password. Each TLS handshake and DNS lookup sends it unencrypted, and browser history, bookmarks, sign-in links, QR codes, and `caudra link` commands all hold it. Anyone who has the address can reach the sign-in page, and signing in still needs a one-time code. Share the address as you would a private link.

A server that registered before secret labels makes one at its next start and orders a new certificate. Its address changes to the labelled form, and the address without the label stops working. Nodes that also reach this server over LAN or a tailnet learn the new address the next time they link. A node that reaches it only through connect needs a new invitation. Browsers must open the new address and sign in again. A relay that predates secret labels cannot store one. `caudra connect status` then says that its operator must upgrade it, and the server has no connect address until then. A relay with secret labels refuses to register a new server from a Caudra version without them.

A server changes its label when you [rotate the address](/docs/connect/#rotate-the-address), or when it lost the saved one. The relay takes 4 label changes per server in 24 hours. Past that, the relay keeps the label it has and the server sends the new label again later. A server that lost its label shows no connect address until the relay accepts the new one, and gives none to browsers or linked nodes. `caudra connect status` and the caudra connect section of the web UI say that it is waiting for the relay to accept a new address.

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

To avoid trusting a relay operator with your browser traffic, [run your own relay](/docs/connect/self-host/) with its issuer inside it (`--issuer local`, the default), so the DNS credentials and the certificate authority account are yours. A tailnet or a direct link reaches the server without any relay.

## Abuse and limits

Connect is for reaching your own server, not for serving the public. The relay counts the distinct client networks that connect to each device in a rolling 24-hour window. One IPv4 address or one IPv6 /48 counts as a network. Connections without the device's secret label close before they count, so scanners that read public certificate logs do not use up this limit. A device that reaches 32 networks is flagged for review. Beyond 32 networks, the relay refuses new networks until one of the counted networks has not connected for 24 hours. Networks already counted keep working. `caudra connect status` and Devices show when new networks can connect again.

Registration requires proof of work. Your server solves it locally, which takes a few seconds once per new device. Status stays at Registering while it works. A relay can also ban a network from registering devices or close a location to new registrations. Existing devices keep working when registration is closed. Caudra shows the refusal and retries with backoff.

If the relay suspends a device, connect turns off, its address stops working, and the relay revokes its certificate. Caudra keeps the device files and the suspension record on disk. Restarting or enabling connect does not register another device. Run `caudra connect forget`, then `caudra connect`, to start over. Contact [abuse@caudra.ai](mailto:abuse@caudra.ai) to appeal a suspension.

Hosted relays log one line per connection with the device, its name and location, the client address, transport, time, duration, bytes transferred, and how the connection ended. Over QUIC, one line covers the traffic between one client address and port and one server, until that address sends nothing for a minute. They never log content or the server name the client asked for, so a secret label never reaches the logs. These logs are kept for 30 days.

Automatic abuse checks count a reported address against a server only when the address carries a secret label that the server holds or held in the last year, so changing the label does not hide an address the server already served. A report of the name alone, or of the name with a label the server never held, suspends no server. The issuer stores only hashes of labels, so Google Web Risk lookups ask about the name without its label. They match a listing of that name or a zone above it, never a labelled address. Labelled addresses reach the checks through abuse feeds and urlscan.io.

Report abuse to [abuse@caudra.ai](mailto:abuse@caudra.ai) or through [the abuse report page](https://caudra.ai/connect-abuse/).

## Limits

`caudra-relay` enforces these limits by default. A relay you run sets its own with the flag beside each. With a [separate issuer](/docs/connect/self-host/#run-the-issuer-on-a-host-of-its-own), the issuer enforces new servers, certificate orders, and retired names, and takes those flags instead of the relay. New servers, registration attempts, API requests, connections, QUIC flows, and QUIC handshakes count one IPv4 address or one IPv6 /64 as a network. Each IPv6 /48 also gets four times that limit, shared by all the /64s inside it. Network bans and the client networks of a server count one IPv4 address or a whole IPv6 /48 as a network.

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

Traffic between a linked node and the server skips these limits once it takes a [direct connection](/docs/connect/#direct-connections). Browser traffic always passes through the relay.
