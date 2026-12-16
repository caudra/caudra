---
title: "Run your own relay"
description: "Run caudra-relay on a domain of your own: DNS records, the relay, the issuer, and the zone."
---

`caudra-relay` gives Caudra servers HTTPS addresses on your domain. You need a public IP address, port 443, and a domain with DNS at Cloudflare or Porkbun.

## DNS records

Point both names at the relay with A and AAAA records. [`caudra-relay dns`](#manage-the-zone) can manage the whole zone.

| Name | Serves |
| --- | --- |
| `relay.example.net` | Relay API and server tunnels |
| `*.d.example.net` | Servers at `<label>.<name>.d.example.net` |

At Cloudflare, select `DNS only` for both. The relay needs the original TLS connection, which the Cloudflare proxy would terminate.

### DNS credentials

The issuer uses the DNS provider's API to answer certificate challenges for server names. Keep separate credentials for [`caudra-relay dns`](#manage-the-zone) on your own machine.

| Provider | Issuer permissions | Challenge propagation wait |
| --- | --- | --- |
| Cloudflare | API token with `Zone`, `DNS`, `Edit` for this zone only | Up to 2 minutes |
| Porkbun | API key with `dns` only, never `domains`. Restrict it to this domain and the host's address | Up to 5 minutes. Minimum TTL is 600 seconds for every record |

### Device certificate challenges

The issuer keeps device addresses resolvable while the challenge TXT record hides them from the zone wildcard.

1. The issuer creates a CNAME from `*.<name>.d.example.net` to `_relay.d.example.net`. The zone wildcard supplies the relay addresses there.
2. It creates the TXT record at `_acme-challenge.<name>.d.example.net`. If that fails, it tries to remove the new CNAME immediately.
3. It removes the CNAME with the last challenge record for that name. At startup it also tries to remove unused challenge CNAMEs and older issuers' CNAMEs at bare server names.

Publish no records at `_relay.d.example.net`. The certificate authority follows the CNAME for CAA checks. An empty CAA answer there lets the [device zone's CAA records](#caa-records) apply. Pointing at `relay.example.net` would allow only TLS-ALPN-01.

## Redirect the domain itself

An optional redirect sends every HTTPS request for the domain itself to one URL, discarding the request path.

1. Start the relay with `--apex-host example.net --apex-redirect https://example.com/`.
2. Publish the relay's addresses at the domain with [`caudra-relay dns`](#manage-the-zone) and `--apex-redirect`.

The relay returns `301` with the URL in `Location`. It sends `Strict-Transport-Security: max-age=63072000; includeSubDomains; preload` for browser HSTS preload eligibility. This header covers all subdomains. The relay and server names accept only HTTPS.

The domain gets a separate TLS-ALPN-01 certificate. Until it arrives, connections to the domain close. A refusal leaves the relay's certificate order and service to other names unaffected.

## Start the relay

`caudra-relay` and `caudra-relay relay` both start the relay. No release includes it yet.

Before starting the container:

- Give UID `10001`, the container user, ownership of `/srv/caudra-relay`.
- Allow TCP and UDP port `443` through the firewall. Browsers use UDP for HTTP/3.
- Preserve client addresses. The relay uses them for quotas and reports them to servers for sign-in limits. Put nothing in front of the relay that replaces client addresses with its own.

Build the image from a [source checkout](https://github.com/caudra/caudra):

```bash
docker build -f caudra-relay/Dockerfile -t caudra-relay .
```

For Cloudflare, set `CAUDRA_RELAY_CLOUDFLARE_TOKEN` in your shell and substitute your zone ID:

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

On first start, the relay orders its own `relay.example.net` certificate with TLS-ALPN-01 on port `443`, even with a separate issuer. Until it arrives, only that challenge works on port `443` and `/healthz` returns `503`. The relay renews the certificate and keeps serving the old one until a replacement arrives, even during a certificate authority outage.

### Relay options

`caudra-relay` accepts flags or the corresponding environment variables.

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

See [Limits](/docs/connect/security/#limits) for quota flags. The relay writes JSON to standard output, one event per connection or QUIC flow, excluding content. `RUST_LOG` defaults to `info`.

## Run the issuer on a host of its own

A separate issuer protects existing device names if someone takes over the relay host. Run `caudra-relay issuer` on a second machine only the relay can reach, such as over a private network.

```mermaid
flowchart LR
  S[caudra serve] -->|signed requests| R[Public relay]
  subgraph Private
  I[Issuer]
  end
  R -->|pinned HTTPS| I
  I -->|device challenges| D[DNS provider]
  I -->|device orders| C[Certificate authority]
  R -->|relay orders| C
```

- Keep the device ACME account, DNS credentials, and registry binding names to server keys on the issuer. The credentials need access only to the device zone. The relay uses its own ACME account and holds no DNS credentials.
- The relay forwards signed requests unchanged with the client address. The issuer verifies each signature. The relay retains its own servers' names, keys, label hashes, and revocation status. Revoked servers lose their tunnels within a minute.
- The issuer trusts reported addresses and activity. A compromised relay can consume another network's registration quota or keep idle names from retiring. Neither grants a certificate. The daily registration limit across all networks caps new names.
- If the issuer stops responding, registrations and orders return `503` without consuming issuer quotas.

### Pin the relay and issuer certificates

The relay and issuer authenticate each other with SHA-256 pins of their self-signed certificates.

1. Start each host with 64 zeros as its peer's pin. Use `--issuer-cert-sha256` on the relay and `--relays` on the issuer. Each creates its certificate on first start and refuses all peers with the zero pin.
2. Read `pin` in each host's log or run `openssl x509 -in identity.pem -outform DER | sha256sum` on its identity file.
3. Copy each pin to the other host and restart both.

| Issuer setting | Device locations |
| --- | --- |
| `--relays <sha256>` | One relay without a location label |
| `--relays eu=<sha256>,us=<sha256>` | Each relay gets only its location's records. Set `CAUDRA_RELAY_DEVICE_ZONE` on each relay to `<location>.<issuer device zone>`, such as `eu.d.example.net`. Keep `d.example.net` on the issuer |

### Issuer options

`caudra-relay issuer` accepts flags or the corresponding environment variables.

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

### CAA records

CAA records restrict the certificate authority, account, and validation method for each name. The closest records apply, so the relay and device zone use their own records instead of the domain's.

For Let's Encrypt, publish these records:

| Name | CAA record |
| --- | --- |
| Device zone | `0 issue "letsencrypt.org; accounturi=<issuer account URL>; validationmethods=dns-01"` |
| Device zone | `0 issuewild "letsencrypt.org; accounturi=<issuer account URL>; validationmethods=dns-01"` |
| Relay name and domain itself | `0 issue "letsencrypt.org; validationmethods=tls-alpn-01"` |
| Domain itself | `0 issuewild ";"` |

Without the device zone restriction, someone controlling the relay could answer TLS-ALPN-01 for a server name using another account. Server certificates are wildcards, so the issuer's account must be able to issue them.

The issuer checks CAA when it opens its account. These warning prefixes identify configuration problems:

| Warning starts with | What to check |
| --- | --- |
| `CAA on the device zone does not bind issuance to this ACME account and DNS-01` | Restrict issuance to the issuer's account and DNS-01 |
| `CAA issuewild on the device zone does not let this ACME account issue` | Every server order fails. Check the `issuewild` record |
| `the alias target has CAA records` | Remove CAA records that answer for `_relay.d.example.net`, including wildcard CAA records |

## Manage the zone

`caudra-relay dns` manages the entire zone and deletes unrelated records. Run both commands on your own machine with credentials separate from the relay and issuer.

At Cloudflare, grant `DNS Edit` on the zone and `SSL and Certificates Read`. The latter lets the plan warn about `Cloudflare Universal SSL is on for this zone`. Universal SSL adds CAA records for Cloudflare's own certificate authorities.

1. Run `caudra-relay dns plan`. It makes no changes. Review `+` for creation, `~` for modification, and `-` for deletion.
2. Pass the printed digest to `caudra-relay dns apply --plan <digest>` with the same options.

Example for Porkbun:

```bash
caudra-relay dns plan --dns-provider porkbun --zone example.net --device-zone d.example.net \
  --relay-ipv4 192.0.2.1 --relay-ipv6 2001:db8::1 \
  --acme-account-url https://acme-v02.api.letsencrypt.org/acme/acct/<id>
caudra-relay dns apply --plan <digest> --dns-provider porkbun --zone example.net \
  --device-zone d.example.net --relay-ipv4 192.0.2.1 --relay-ipv6 2001:db8::1 \
  --acme-account-url https://acme-v02.api.letsencrypt.org/acme/acct/<id>
```

### DNS changes and errors

`caudra-relay dns apply` recalculates the plan before changing the zone and changes nothing unless it matches the digest you pass.

- Before planning, both commands stop at `the DNS host lists a record outside the zone` if a record lies outside `--zone`. Check the zone ID or domain.
- If you see `the zone no longer matches the plan you reviewed, so nothing was changed`, review the new plan and use its digest.
- Updates preserve resolution by changing records with the same name and type in place. A CNAME or Porkbun ALIAS cannot coexist with another record, so the command changes its type in place.
- The first failed change stops the command with an error and a list of completed and outstanding changes. Replacements exist before deletion. Final verification lists the zone again and fails on a mismatch.

### Records managed by the DNS command

`caudra-relay dns` sets TTLs to 300 seconds or the provider's minimum if higher. The zone accepts no mail.

| Name | Records |
| --- | --- |
| Relay and device addresses | [A and AAAA](#dns-records) |
| Domain, relay, and device zone | [CAA](#caa-records) |
| `*.d.example.net` or `*.<location>.d.example.net` | HTTPS `1 . alpn="h3,h2"` for HTTP/3 on the first visit. The relay name and domain get no HTTPS record |
| Domain and device names | Null MX |
| Domain | `v=spf1 -all` |
| `_dmarc` | Rejects all mail, including mail from device names |
| `*._domainkey` | Empty DKIM key |

Device names get no wildcard TXT record. Resolvers could cache it for `_acme-challenge` past the issuer's deadline.

The command deletes other records except:

- NS, SOA, and the issuer's `_acme-challenge` records.
- CNAMEs from `*.<name>.d.example.net` or bare server names to `_relay.d.example.net`. Only the issuer removes these, even without a matching challenge record.

### DNS for multiple locations

`caudra-relay dns` publishes regional relay names and device zones with one `--location <id>=<ipv4>,<ipv6>` per location.

- Replace `--relay-ipv4` and `--relay-ipv6` with, for example, `--location eu=192.0.2.1,2001:db8::1 --location us=192.0.2.2,2001:db8::2`.
- For a domain redirect, add `--apex-redirect --apex-location eu` to select the serving relay.
- After removing a location, delete leftover `_acme-challenge` TXT records and `*.<name>.<location>.d` and `<name>.<location>.d` aliases by hand.

### DNS options

`caudra-relay dns` accepts flags or the corresponding environment variables.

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

## Revoke a server

`caudra-relay issuer revoke` can revoke a certificate or the entire device while the issuer runs.

| Command | Effect |
| --- | --- |
| `caudra-relay issuer revoke <id or name>` | Marks the current certificate revoked, then asks the certificate authority to revoke it. Within an hour the server orders a replacement with a fresh key under the same name |
| `caudra-relay issuer revoke <id or name> --device` | Revokes every certificate and permanently retires the name. Pending orders fail and the relay drops the tunnel within a minute |

The command reads `--db`, `--acme-account`, and `--acme-directory` from the [issuer variables](#issuer-options). With a built-in issuer, pass the relay's `--db` and `--acme-account` instead.

- A missing or unreadable account key leaves the registry unchanged.
- If the certificate authority fails to confirm revocation, the command exits with an error. Run the same command again. It retries only unconfirmed revocations without marking new ones.
- The issuer also retries unconfirmed revocations on its own. The registry retains revoked certificates until confirmation or expiry.

## Point Caudra at it

Configure your self-hosted relay under [`[connect]`](/docs/configuration/#connect) in the global `caudra.toml`. The URL must use `https`. Leave `location` unset or `"auto"`.

```toml
[connect]
relay = "https://relay.example.net"
device_zone = "d.example.net"
```

Restart `caudra serve`. If the server registered elsewhere, it checks that the new relay answers, queues the old device for [revocation](/docs/connect/#device-revocation), and registers a new name. It proceeds even if the old relay is unreachable.
