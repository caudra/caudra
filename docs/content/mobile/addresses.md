---
title: "Server addresses"
description: "The local, Tailscale, and connect addresses Caudra Mobile learns for a server, and how it chooses and checks them."
---

When you pair, the app asks the computer for its local, Tailscale, and Connect addresses. It also keeps the address from the sign-in link.

## Address order

The app checks the last working address first. If that fails, it tries the remaining addresses in order: direct, Tailscale, then Connect. It uses the first address that passes the [pairing-key check](#pairing-key-check).

After you [rotate the Connect address](/docs/connect/#rotate-the-address), pair again with a fresh link so the phone knows the new address.

## Connection status

Tap the computer name and open `Settings` > `Connection`. `Last address` shows the most recent address. If the computer is offline, tap `Reconnect` to try again.

## QUIC sockets on Android

The native Android app uses WebSockets for chats and terminals, including through [Caudra Connect](/docs/connect/). It does not use direct QUIC connections.

## Pairing-key check

The pairing-key check keeps the app's device token away from a server it did not pair with. A private address such as `192.168.1.20` can belong to another computer on another network, so the server must prove it is the one the phone paired with before the app sends its token there.

At sign-in, the app gets a pairing key separate from the token. The app sends a fresh challenge to verify the server. Over plain HTTP it sends the authenticated request on the same connection that answered the challenge.

The server answers the app's pairing-key challenge only for addresses it recognizes. A host forwarding the challenge from an unrecognized address fails the check.

| The challenge arrived | The server answers for |
| --- | --- |
| Directly | The IP address and port the challenge arrived on |
| Through the relay | The connect address |
| On loopback | Loopback and `localhost` |
| Any way | Origins, host names, and IP addresses that `[serve] allowed_origins` or `allowed_hosts` lists. List only addresses that reach this server |

The check cannot protect plain HTTP traffic from interception. Use [Caudra Connect](/docs/connect/) or Tailscale on networks you do not trust.

### Port forwards

A router or Docker port forward can change the address the server sees. If the server refuses the address, check `[serve] allowed_origins`. Add the address the phone uses only if you control it.

A router that forwards a public port to the server's private address has another effect. Anyone who reaches the public port gets answers for that private address. A host at the same private address on another network can then relay the phone's challenge to your server and pass the check.

### When an address fails the check

The app refuses redirects and skips addresses that fail verification. If you see `This address did not prove it belongs to the paired server.`, join the computer's network or pair again with a new link.

### Phones and servers without a pairing key

The native Android app requires a pairing key. If the server is too old to supply one, update `caudra serve`, then pair the phone again.

### Pairing key warnings

`caudra serve` warns at startup if phones need a new pairing key or the server cannot open `pairing.key`.

- If the server made a new `pairing.key`, pair each phone again.
- If the server cannot open the key, fix the file or directory named in the startup warning, then restart the server.

## Connection problems

| Warning | What to do |
| --- | --- |
| `The server refused this address. Check the allowed origins on the server.` | Use the address in a fresh pairing link or check `[serve] allowed_origins` |
| `Sign-in failed. Pair again with a new link.` | Request a fresh link on the computer |
| `Caudra refused a redirect to another address.` | Pair with the server's own address |
