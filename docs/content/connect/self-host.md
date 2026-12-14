---
title: "Run your own relay"
description: "Run caudra-relay on a domain of your own: DNS records, the relay, the issuer, and the zone."
---

The relay is the `caudra-relay` program, and you can run it on a domain of your own. It needs a host with a public IP address and port 443 free, and a domain whose DNS Cloudflare or Porkbun serves. The issuer answers the certificate authority's DNS challenges for server names through that DNS host's API.

## DNS records

In the zone, point two names at the host with A and AAAA records. [`caudra-relay dns`](#manage-the-zone) can write them, along with every other record the zone needs:

| Name | Serves |
|---|---|
| `relay.example.net` | the relay's API and the servers' tunnels |
| `*.d.example.net` | each server, at `<label>.<name>.d.example.net` |

At Cloudflare, set both to **DNS only**. Cloudflare's proxy would end TLS itself, and the relay must receive it untouched.

The issuer changes two kinds of records under the device zone. It writes a server's `_acme-challenge.<name>.d.example.net` TXT record, and while that record exists it also points `*.<name>.d.example.net` at `_relay.d.example.net` with a CNAME, which it creates before the TXT record. Without the CNAME, the challenge record would hide the server's addresses from the zone's wildcard, and they would stop resolving during each order. The wildcard answers `_relay.d.example.net` with the relay's addresses. The CNAME does not point at `relay.example.net`, because the certificate authority follows it when it looks up CAA records, and the relay's name allows only TLS-ALPN-01. Publish no records at `_relay.d.example.net`, so that its CAA lookup comes back empty and the device zone's CAA records apply. The issuer warns at start when it finds CAA records there. The issuer removes the CNAME with the last challenge record for that name. If creating the challenge record fails, the issuer tries to remove the new CNAME at once. At each start, it tries to remove every such CNAME that no challenge record needs, and every CNAME at a bare server name that older issuers wrote.

At Porkbun, every record has a TTL of at least 600 seconds, and the issuer waits up to 5 minutes for a challenge record to reach public resolvers, rather than 2 minutes at Cloudflare.

The relay orders its own certificate for `relay.example.net` with the TLS-ALPN-01 challenge on port 443, whether the issuer runs in the relay or on a host of its own. It orders the certificate when it first starts and renews it. Until it has that certificate, port 443 answers only the certificate authority's challenge, and `/healthz` answers `503`. A relay that already holds a certificate keeps serving it while the certificate authority is unreachable, and replaces it only once the new one is issued.

## Redirect the domain itself

The relay can also answer for the domain itself, such as `example.net`, and redirect every HTTPS request there to a site of your choice. Start it with `--apex-host example.net --apex-redirect https://example.com/`, and publish the relay's addresses at the domain with [`caudra-relay dns --apex-redirect`](#manage-the-zone). The relay answers with `301` and the given URL as `Location`, without the request's path. It also sends `Strict-Transport-Security: max-age=63072000; includeSubDomains; preload`, so the domain can join the browsers' HSTS preload list. That header covers every name under the domain. The relay's name and the servers answer only HTTPS.

The relay orders a separate certificate for the domain, with TLS-ALPN-01 as well. Until it has that certificate, connections to the domain close, and the relay's own name and the servers are not affected. A certificate authority that refuses the domain never delays the relay's own certificate.

Give whatever answers the challenges credentials for that alone:

| DNS host | Credentials |
|---|---|
| Cloudflare | An API token with Zone, DNS, Edit on this one zone only |
| Porkbun | An API key with the `dns` permission only, never `domains`, restricted to this domain and to the address of the host that uses it |

Both let the issuer write the challenge TXT records and the CNAME records at server names. Keep separate credentials for `caudra-relay dns` on your own machine.

## Start the relay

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

[Limits](/docs/connect/security/#limits) lists the quota flags. The relay logs JSON to standard output, one event per connection or QUIC flow without its content, and `RUST_LOG` sets the level, `info` by default. `caudra-relay` and `caudra-relay relay` both run the relay.

## Run the issuer on a host of its own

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

## Manage the zone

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

## Revoke a server

`caudra-relay issuer revoke <id or name>` marks a server's current certificate revoked in the registry, then asks the certificate authority to revoke it. Within the hour, the server sees it revoked and orders a new certificate with a fresh key under the same name. Add `--device` to revoke the server itself. Its orders in flight fail, every certificate it holds is revoked, its name is never given out again, and the relay drops its tunnel within a minute.

The registry keeps each certificate it marked revoked until the certificate authority confirms the revocation or the certificate expires. When the certificate authority does not confirm one, the command fails and says so. Run the same command again. It finishes the certificates the certificate authority has not confirmed and marks nothing new. The issuer also retries them every 5 minutes. The command opens the ACME account before it changes anything, so a missing or unreadable account key leaves the registry as it was.

The command reads `--db`, `--acme-account`, and `--acme-directory` from the same variables as the issuer, and runs beside a running issuer. For a relay with the issuer built in, pass the relay's `--db` and `--acme-account` instead.

## Point Caudra at it

Set `relay` and `device_zone` under [`[connect]`](/docs/configuration/#connect) in the global `caudra.toml`, then restart `caudra serve`:

```toml
[connect]
relay = "https://relay.example.net"
device_zone = "d.example.net"
```

The relay URL must use `https`. Leave `location` unset or `auto`. A server that registered with another relay checks that the new relay answers, queues the old device for background revocation, and registers under a new name when it starts. It does not wait for the old relay to answer.
