---
title: "Server addresses"
description: "The local, Tailscale, and connect addresses Caudra Mobile learns for a server, and how it chooses and checks them."
---

After it signs in, the app asks the server for every address that reaches it: its addresses on local networks, its Tailscale addresses, and its connect address while connect is on. The server never lists loopback addresses. The app asks again each time it reaches the server.

## Address order

At startup or after losing the server, the app prefers the last working address, even if it went through the relay. `Reconnect` gives nearby addresses priority instead.

```mermaid
flowchart TD
  Pick{Which address to use?} -->|startup or connection lost| Last{Last address still works?}
  Pick -->|Reconnect| Near{Local or Tailscale available?}
  Last -->|no| Near
  Last -->|yes| Keep[Use last address]
  Near -->|yes| Direct[Use nearby address]
  Near -->|no| Connect{Connect available?}
  Connect -->|yes| Relay[Use relay]
  Connect -->|no| Warn[Show connection problem]
```

The app checks addresses together and uses the first that passes the [pairing-key check](#pairing-key-check) in order of preference. Among the remaining addresses, local comes before Tailscale, then Connect. A phone paired at home can therefore reach the server through the relay when you leave.

- While the app is open on the relay, it keeps looking for a local or Tailscale address. When one passes the check, the app switches and reopens chat and terminal connections.
- Checks stop in the background and restart when you open the app or change networks.
- Linked nodes also support [address fallback](/docs/connect/#address-fallback).

After you [rotate the connect address](/docs/connect/#rotate-the-address), the app learns the new one the next time it reaches the server at a local or Tailscale address. A phone that reaches the server only through connect must pair again. The warning on the home screen offers `Pair again` when the connect address fails its secure connection.

## Connection status

The phone shows how it reaches the server on the line under the server name on the home screen, the line under a chat's title, and the server's card under `Paired servers` in `Settings`.

| Label | The phone reaches the server |
| --- | --- |
| `LAN` | At an address on a local network |
| `Tailscale` | At a Tailscale address |
| `Direct` | At a public address, including after a [hole punch](#quic-sockets-on-android) |
| `Relay` | Through the connect relay |
| `This machine` | At a loopback address |
| `· QUIC` after a label | Over HTTP/3, for its sockets |

Tap the line, or choose `Connection` in the server menu, to see the address, the protocol, and one of these:

- `Checking for a closer route…`
- `Using the closest route`
- `Only reachable through the relay`

`Reconnect` there tries the addresses again, closest first, and opens the chat and status sockets again.

Under `Addresses`, the server's card in `Settings` lists every address the app knows for the server, including the connect address and the addresses a merge added. Each row shows the kind, `Direct`, `Tailscale`, or `caudra connect`, and the host. `In use` marks the address the app reaches the server at, and `Last used` marks it while the server is out of reach. Tap a row to copy the address.

## QUIC sockets on Android

On Android, chats and terminals can use HTTP/3 (QUIC) through the hosted relays or, with [direct connections](/docs/connect/#direct-connections) on, at a nearby address.

| Route | Home screen | Where chat and terminal sockets open |
| --- | --- | --- |
| Hosted relay | `Relay · QUIC` | At the connect address |
| Local or Tailscale with direct connections on | `LAN · QUIC` or `Tailscale · QUIC` | At the same address, without the relay |
| Successful hole punch | `Direct · QUIC` | At the server's public address for new sockets. Other requests still use the relay |

Direct QUIC connections use the connect address's name and certificate. Android tries hole punching only through a QUIC relay with direct connections on. After a network change, the app starts on the relay again and tries a new punch. On iOS, connections through Connect stay on the relay.

If the app cannot send the opening request over QUIC, for example because the network blocks UDP, it switches to WebSockets at the same address. Later sockets use WebSockets there until the network changes. If the request went out but failed or timed out, the socket closes without a WebSocket attempt. The app reopens chat sockets when the network changes or the app wakes.

## Pairing-key check

The pairing-key check keeps the app's device token away from a server it did not pair with. A private address such as `192.168.1.20` can belong to another computer on another network, so the server must prove it is the one the phone paired with before the app sends its token there.

At sign-in, the app gets a pairing key separate from the token. It checks the server when it picks an address and when it returns from the background. After a network change, the app rechecks plain HTTP addresses before the next request. HTTPS addresses stay verified because the phone checks the certificate on every request.

The server answers the app's pairing-key challenge only for addresses it recognizes. A host forwarding the challenge from an unrecognized address fails the check.

| The challenge arrived | The server answers for |
| --- | --- |
| Directly | The IP address and port the challenge arrived on |
| Through the relay | The connect address |
| On loopback | Loopback and `localhost` |
| Any way | Origins, host names, and IP addresses that `[serve] allowed_origins` or `allowed_hosts` lists. List only addresses that reach this server |

The check cannot protect plain HTTP traffic from interception. Use [Caudra Connect](/docs/connect/) or Tailscale on networks you do not trust.

### Port forwards

A router or Docker port forward can change the address the server sees. If the app says `The server answers at this address through a port forward, so it cannot tell the address is its own.`, add the address the phone uses to `[serve] allowed_origins`.

A router that forwards a public port to the server's private address has another effect. Anyone who reaches the public port gets answers for that private address. A host at the same private address on another network can then relay the phone's challenge to your server and pass the check.

### When an address fails the check

The app skips an address if the server fails the check, redirects, or does not recognize the challenge. If you see `The server at this address did not prove it is the one this device paired with.`, join the computer's network or pair again with a new link.

- The app shows cached chat images as unavailable until an address passes the check. It loads images only from a verified address.
- Only a 401 from an address that passed since the app last returned from the background or saw the network change signs the phone out.
- If the app cannot read the pairing key it kept, it sends the token nowhere and asks you to pair again.
- If you cancel a pairing after the server already signed the phone in, the app signs that device out only at an address that already passed the check. Otherwise the device stays in [Devices](/docs/serve/sign-in/#devices) until you sign it out there or it expires.

### Phones and servers without a pairing key

Without a pairing key, the app uses only the sign-in address and the connect address. Only those addresses receive the token or can sign the phone out.

- A phone paired before the check existed gets a key from either address. If neither answers, the app asks you to pair again instead of using a local address it discovered.
- If an older app saved no sign-in address and you have no Connect address, pair again.
- If the server is too old to supply a key, update `caudra serve` to use its other addresses.

### Pairing key warnings

`caudra serve` warns at startup if phones need a new pairing key or the server cannot open `pairing.key`.

- If the server made a new `pairing.key`, pair each phone again.
- If the app says `The server cannot open its pairing key, so this device cannot pair with it or check it.`, read the startup warning. Fix the file or directory it names, then restart the server. For example, a parent of the state directory may allow your group to write to it. Browsers can still sign in.

## Connection problems

The app shows a warning when it cannot reach the server. If the server is too old, the app lists the controls that need an upgrade.

| Warning | What to do |
| --- | --- |
| `The secure connection failed.` | If you just turned on Connect, allow a few minutes for the certificate and try again |
| `The server refused the request's Origin.` | Use the address in a fresh pairing link or check `[serve] allowed_origins` |
| `This device is signed out.` | Tap `Pair again` and use a new link |
| `The server took too long to answer.` | Check your connection and try again |
