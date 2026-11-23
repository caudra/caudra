import { expect, test } from "bun:test"

import { DIRECT_VIA, ROUTE_PATHS, ROUTE_SEPARATOR, TRANSPORTS, type RoutePath } from "@/lib/route"
import type { AddressKind } from "~/servers/address"
import type { SocketTransport } from "~/servers/quic-sockets"
import { directVia, routeLabel, routePath, routeTitle, socketHost, socketTransport } from "~/servers/route"

const RELAY_HOST = "quiet-otter.d.caudra.net"
const RELAY_URL = `https://${RELAY_HOST}`
const HOME_LAN = "http://192.168.1.20:22837"

test.each<[string, AddressKind, RoutePath]>([
  ["http://192.168.1.20:22837", "direct", "lan"],
  ["http://10.0.0.5:22837", "direct", "lan"],
  ["http://172.20.1.2:22837", "direct", "lan"],
  ["http://studio.local:22837", "direct", "lan"],
  ["http://[fe80::1]:22837", "direct", "lan"],
  ["http://203.0.113.7:22837", "direct", "direct"],
  ["http://172.32.0.1:22837", "direct", "direct"],
  ["http://127.0.0.1:22837", "direct", "local"],
  ["http://localhost:22837", "direct", "local"],
  ["http://100.101.102.103:22837", "tailscale", "tailscale"],
  [RELAY_URL, "connect", "relay"],
  ["https://caudra.example.com", "connect", "direct"],
])("%s (%s) crosses %s", (url, kind, path) => {
  expect(routePath({ url, kind })).toBe(path)
  expect(routeLabel({ url, kind })).toBe(ROUTE_PATHS[path])
})

test.each<[string, string | null, SocketTransport | undefined, SocketTransport | undefined]>([
  [RELAY_URL, null, "quic", "quic"],
  [RELAY_URL, null, "websocket", "websocket"],
  [RELAY_URL, null, undefined, undefined],
  [HOME_LAN, null, undefined, "websocket"],
  [HOME_LAN, RELAY_HOST, "quic", "quic"],
  [HOME_LAN, RELAY_HOST, "websocket", "websocket"],
])("sockets on the route to %s, over nearby QUIC to %s, heard as %s run over %s", (url, nearbyHost, heard, transport) => {
  expect(socketTransport(url, nearbyHost, heard)).toBe(transport)
})

test.each([
  [HOME_LAN, null, "192.168.1.20:22837"],
  [HOME_LAN, RELAY_HOST, RELAY_HOST],
  [RELAY_URL, null, RELAY_HOST],
])("sockets on the route to %s, over nearby QUIC to %s, open at %s", (url, nearbyHost, host) => {
  expect(socketHost(url, nearbyHost)).toBe(host)
})

test("the title names QUIC only when the sockets run over it, and the direct path once they run through a punched hole", () => {
  const relay = { url: RELAY_URL, kind: "connect" } as const
  expect([routeTitle(relay, "quic"), routeTitle(relay, "websocket"), routeTitle(relay, "punched")]).toEqual([
    `${ROUTE_PATHS.relay}${ROUTE_SEPARATOR}${TRANSPORTS.quic}`,
    ROUTE_PATHS.relay,
    `${ROUTE_PATHS.direct}${ROUTE_SEPARATOR}${TRANSPORTS.quic}`,
  ])
  expect([directVia("quic"), directVia("punched")]).toEqual([null, DIRECT_VIA.punched])
})
