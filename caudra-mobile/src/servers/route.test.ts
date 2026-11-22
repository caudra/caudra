import { expect, test } from "bun:test"

import type { AddressKind } from "~/servers/address"
import type { SocketTransport } from "~/servers/quic-sockets"
import { DIRECT, LAN, QUIC_SUFFIX, RELAY, routeLabel, routeTitle, socketTransport, TAILSCALE, THIS_MACHINE } from "~/servers/route"

const RELAY_URL = "https://quiet-otter.d.caudra.net"

test.each<[string, AddressKind, string]>([
  ["http://192.168.1.20:22837", "direct", LAN],
  ["http://10.0.0.5:22837", "direct", LAN],
  ["http://172.20.1.2:22837", "direct", LAN],
  ["http://studio.local:22837", "direct", LAN],
  ["http://[fe80::1]:22837", "direct", LAN],
  ["http://203.0.113.7:22837", "direct", DIRECT],
  ["http://172.32.0.1:22837", "direct", DIRECT],
  ["http://127.0.0.1:22837", "direct", THIS_MACHINE],
  ["http://localhost:22837", "direct", THIS_MACHINE],
  ["http://100.101.102.103:22837", "tailscale", TAILSCALE],
  [RELAY_URL, "connect", RELAY],
  ["https://caudra.example.com", "connect", DIRECT],
])("%s (%s) reads %s", (url, kind, label) => {
  expect(routeLabel({ url, kind })).toBe(label)
})

test.each<[string, SocketTransport | undefined, SocketTransport | undefined]>([
  [RELAY_URL, "quic", "quic"],
  [RELAY_URL, "websocket", "websocket"],
  [RELAY_URL, undefined, undefined],
  ["http://192.168.1.20:22837", undefined, "websocket"],
])("sockets to %s heard as %s run over %s", (url, heard, transport) => {
  expect(socketTransport(url, heard)).toBe(transport)
})

test("the title names QUIC only when the sockets run over it", () => {
  expect([routeTitle({ url: RELAY_URL, kind: "connect" }, "quic"), routeTitle({ url: RELAY_URL, kind: "connect" }, "websocket")]).toEqual([`${RELAY}${QUIC_SUFFIX}`, RELAY])
})
