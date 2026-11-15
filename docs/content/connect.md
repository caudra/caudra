---
title: "Connect"
description: "Reach your Caudra web server and link nodes to it from anywhere through a relay that sees only encrypted traffic (experimental)."
---

`caudra connect` gives a running [`caudra serve`](/docs/serve/) an HTTPS address of its own, such as `https://quiet-otter-7f3k.d.caudra.net`, that works from anywhere. Browsers sign in there, and [linked nodes and TUIs](/docs/serve/#linked-processes-experimental) reach the server there when they are away from its network. The server opens one connection out to a relay, and the relay sends each client down it. So it works behind NAT and firewalls, with no VPN and no inbound port.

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

The first time, the server registers with the relay, which gives it a random name that is never reused, and opens its tunnel. The command waits up to 15 seconds for the tunnel, then prints the address, a sign-in link, and a `caudra link` command:

```text
caudra connect is online at https://quiet-otter-7f3k.d.caudra.net.
Its certificate is valid until 2027-04-01T00:00:00Z.
Open this link on another device to sign it in, once, within 5 minutes:
https://quiet-otter-7f3k.d.caudra.net/#code=Vb2…
█▀▀▀▀▀█ ▄▀ █ █▀▀▀▀▀█
…
Run this command where another Caudra process runs to link it, once, within 5 minutes:
caudra link 'wss://quiet-otter-7f3k.d.caudra.net/api/link#v=1&id=…&secret=…&hub=…&via=connect'
```

The QR code appears only in a terminal. Until the address has its [certificate](#certificates), a line saying that it waits stands in for the sign-in link.

`caudra connect` also sets `enabled = true` under [`[connect]`](/docs/configuration/#connect) in the global `caudra.toml`, so the server connects each time it starts. When no server runs, it saves the setting and says that the next `caudra serve` connects.

The Enable and Disable buttons in Devices save the same setting. The tunnel uses Caudra's proxy settings, including `NO_PROXY`. It supports HTTP CONNECT through an `http://` proxy, including Basic authentication. Other proxy schemes produce a status error instead of a direct connection.

| Command | Effect |
|---|---|
| `caudra connect` | Turn connect on, wait for the tunnel, and print the address, a sign-in link, and a `caudra link` command |
| `caudra connect status` | Print whether the running server is registering, dialling the relay, or online, its address, when its certificate expires, and any tunnel or certificate error. Exits with code 1 when no server runs |
| `caudra connect disable` | Close the tunnel and set `enabled = false`. The server keeps its name and certificate, so `caudra connect` brings back the same address |
| `caudra connect forget` | Revoke this server at the relay and delete its keys and certificates. The relay retires the name, and the next `caudra connect` registers a new one. Works when no server runs too |

The server keeps its keys and certificates in `connect/` in the [state directory](/docs/configuration/#directory-layout), in files only your user can read.

## Browsers

Open the sign-in link that `caudra connect` prints, or scan its QR code. While the certificate is valid, `caudra serve pair` and **Pair a device** list **caudra connect** first, with the same one-time code as the other interfaces. Before that, they say that the address waits for its certificate and list the other interfaces. [Signing in](/docs/serve/#signing-in) works as it does at any other address. A browser keeps one sign-in per address, so a browser signed in on your LAN signs in once more at the connect address.

While connect is on, the server answers requests for its connect address over HTTPS without an `allowed_hosts` entry.

## Linked nodes

Run the `caudra link` command that `caudra connect` printed to pair a node or a TUI through the relay. Nodes skip the TLS certificate check on a connect address. The Noise handshake inside TLS proves the hub's key, which the node pinned when it paired, and the invitation's secret never crosses the network. So a node links as soon as the server registers, on the self-signed certificate the server presents until its real one arrives, and it keeps linking if the certificate authority is slow.

### Address fallback

A hub tells remote nodes its direct addresses except loopback, its Tailscale addresses, and its connect address while connect is on. It sends the list each time a node links, and again when the list changes, such as when you turn connect on or off. The node keeps the list in `link/hubs.json` and replaces it each time.

To link, a node first dials the address that worked last time. Then it tries the direct and Tailscale addresses, waiting up to 3 seconds for each, and then the connect address. A laptop paired on your LAN therefore reaches the hub through the relay when you take it elsewhere. Since the address that worked comes first, it keeps using the relay until that fails.

`url` in `link/hubs.json` records the address that worked last. The node dials it only while `addresses` lists it, so editing `url` by hand no longer moves a node to another address. A node paired before this version has only the address it paired at, until it links once.

## What the relay sees

The relay sees:

- the server name each client asks for in its TLS handshake
- each client's IP address
- when connections open and close, and how many bytes they carry

A link between a node and its hub stays private even from a relay operator who turns malicious. The Noise keys both sides pinned when they paired authenticate the link, and the link does not rely on TLS.

Browsers rely on TLS and the public certificate authorities. Whoever runs the relay controls DNS for the device names and the account that orders their certificates. They could obtain a certificate for your server's name and then read and change that browser traffic, as with other hosted tunnels. If that is more trust than you want to give, [run your own relay](#run-your-own-relay) or reach the server over a tailnet.

Certificate Transparency logs publish every certificate, so anyone can learn your server's name. The name is random and says nothing about you.

## Sign-ins from the internet

Anyone on the internet can open the connect address and reach the sign-in page. A sign-in code is 256 random bits, works once, and expires after 5 minutes, which makes it too long to guess. After 10 failed sign-ins in a minute from one network, an IPv4 address or an IPv6 /64, the tunnel answers further attempts from that network with `429 Too Many Requests`. Successful sign-ins do not use this budget. There is no shared sign-in limit that one network can exhaust for everyone else.

Each sign-in prints a line in the server's terminal with the browser and the address it came from. If you did not cause a line, someone else used a link. Open [Devices](/docs/serve/#devices) and sign every device out.

## Certificates

From the moment it registers, the server presents a self-signed certificate, which linked nodes accept and browsers refuse. It then makes a TLS key and sends the relay a certificate request, and the relay orders a certificate for the server's name. The relay never receives the TLS key. The server keeps the certificate across restarts and renews it with a fresh key inside the window the certificate authority sets.

The default relay orders from Let's Encrypt, which limits how many new certificates one domain gets each week. Renewals do not count. In a week when many new servers register, a new name may wait for its certificate. `caudra connect status` says so, and linked nodes work meanwhile. While the relay cannot reach the certificate authority, it turns orders away without counting them, and the server tries again later.

## Limits

`caudra-relay` enforces these limits by default. A relay you run sets its own with the flag beside each. A network is one IPv4 address or one IPv6 /64. Each IPv6 /48 also gets four times a network's limit, which covers all the /64s inside it.

| Limit | Default | Flag |
|---|---|---|
| New servers from one network | 10 a day | `--registrations-per-ip` |
| Registration attempts from one network, refused ones included | 30 an hour | `--registration-attempts-per-ip` |
| API requests from one network | 120 a minute | `--api-requests-per-ip` |
| Certificate orders per server, renewals excluded | 3 a week | `--orders-per-week` |
| New certificates across all servers, renewals excluded | 40 a week | `--new-certificates-per-week` |
| Connections open at once per server | 32, the most allowed | `--streams-per-device` |
| Connections open at once from one client network to one server | 16 | `--streams-per-client` |
| Connections to the relay from one network | 256 | `--connections-per-ip` |
| Connections to the relay in total | 16384 | `--max-connections` |
| Bandwidth per server, both directions together | 2 MiB a second | `--bandwidth-per-device`, in bytes |
| Time a connection may carry nothing before it closes | 10 minutes | `--idle-secs` |
| Time without contact before the relay retires a server's name | 90 days | `--inactive-days` |

A server whose name the relay retired cannot connect, and `caudra connect status` shows the relay's error. Run `caudra connect forget`, then `caudra connect`, to register a new name.

Each browser request and each open page holds one of a server's connections while it lasts. Many open tabs, or many nodes that reach one hub through the relay, can use up its 32. Further connections are closed until some finish.

All traffic passes through the relay. Peer-to-peer connections that skip it are not available yet.

## Run your own relay

The relay is the `caudra-relay` program, and you can run it on a domain of your own. It needs a host with a public IP address and port 443 free, and a domain whose DNS Cloudflare serves. The relay answers the certificate authority's DNS challenges through the Cloudflare API.

### DNS records

In the Cloudflare zone, point two names at the host with A and AAAA records:

| Name | Serves |
|---|---|
| `relay.example.net` | the relay's API and the servers' tunnels |
| `*.d.example.net` | each server, at `<name>.d.example.net` |

Set both to **DNS only**. Cloudflare's proxy would end TLS itself, and the relay must receive it untouched. Create an API token that may edit DNS in that zone. The relay changes only the `_acme-challenge` TXT records under these two names. It orders its own certificate for `relay.example.net` when it first starts, and renews it. Until it has that certificate, port 443 accepts nothing and `/healthz` answers `503`. A relay that already holds a certificate serves even while the certificate authority is unreachable.

### Start the relay

No release ships `caudra-relay` yet. Build its container image from a checkout of the [source](https://github.com/caudra/caudra):

```bash
docker build -f caudra-relay/Dockerfile -t caudra-relay .
```

Then run it, with the token in `CAUDRA_RELAY_CLOUDFLARE_TOKEN` in your shell:

```bash
docker run --detach --restart unless-stopped --publish 443:443 \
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

The container runs as UID 10001, which must own `/srv/caudra-relay`. The relay counts its quotas by client address, and each server counts sign-ins by the address the relay reports. Put nothing in front of the relay that replaces client addresses with its own.

Each flag also reads the variable beside it:

| Flag | Variable | Default | Meaning |
|---|---|---|---|
| `--relay-host` | `CAUDRA_RELAY_HOST` | `relay.caudra.net` | The relay's own name, which serves the API and the tunnels |
| `--device-zone` | `CAUDRA_RELAY_DEVICE_ZONE` | `d.caudra.net` | The zone under which each server gets `<name>.<zone>` |
| `--db` | `CAUDRA_RELAY_DB` | required | The SQLite registry of servers, retired names, and certificates |
| `--acme-account` | `CAUDRA_RELAY_ACME_ACCOUNT` | required | The ACME account key, PEM, created on first start |
| `--acme-directory` | `CAUDRA_RELAY_ACME_DIRECTORY` | Let's Encrypt | The certificate authority's ACME directory URL |
| `--acme-contact` | `CAUDRA_RELAY_ACME_CONTACT` | none | The email address of the ACME account |
| `--cloudflare-token` | `CAUDRA_RELAY_CLOUDFLARE_TOKEN` | required | A Cloudflare API token that may edit DNS in the zone |
| `--cloudflare-zone-id` | `CAUDRA_RELAY_CLOUDFLARE_ZONE_ID` | required | The Cloudflare zone that holds the relay's name and the device zone |
| `--listen` | - | `0.0.0.0:443` and `[::]:443` | An address to accept clients on. Give it once per address. On a host without IPv6, pass `--listen 0.0.0.0:443` |
| `--metrics` | - | `127.0.0.1:9090` | The address of Prometheus `/metrics` and `/healthz` |
| `--drain-secs` | `CAUDRA_RELAY_DRAIN_SECS` | `80`, at most `90` | How long `SIGTERM` waits for open connections |

[Limits](#limits) lists the quota flags. The relay logs JSON to standard output, one event per connection without its content, and `RUST_LOG` sets the level, `info` by default.

### Point Caudra at it

Set `relay` and `device_zone` under [`[connect]`](/docs/configuration/#connect) in the global `caudra.toml`, then restart `caudra serve`:

```toml
[connect]
relay = "https://relay.example.net"
device_zone = "d.example.net"
```

The relay URL must use `https`. A server that registered with another relay registers again under a new name when it starts. Run `caudra connect forget` before you switch, so that the old relay revokes the old name.
