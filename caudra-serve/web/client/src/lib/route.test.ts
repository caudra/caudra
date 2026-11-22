import { expect, test } from "bun:test"

import { lastRouteLabel, routeDetail, routeLabel, routesLabel, type Route } from "@/lib/route"

const SINCE = Date.UTC(2026, 10, 22, 12)
const RELAY: Route = { path: "relay", transport: "quic", protocol: "h3", since: SINCE }
const LAN: Route = { path: "lan", transport: "tcp", protocol: "http/1.1", since: SINCE }

test.each<[Route, string]>([
  [RELAY, "Relay · QUIC"],
  [LAN, "LAN · TCP"],
  [{ ...LAN, path: "tailscale" }, "Tailscale · TCP"],
  [{ ...LAN, path: "local", transport: "unix" }, "This machine · Unix socket"],
  [{ ...RELAY, path: "direct", direct_via: "ipv6" }, "Direct · IPv6 · QUIC"],
  [{ ...RELAY, path: "direct", direct_via: "port_mapping" }, "Direct · Router port · QUIC"],
  [{ ...RELAY, path: "direct", direct_via: "punched" }, "Direct · Hole-punched · QUIC"],
])("%o reads %s", (route, label) => {
  expect(routeLabel(route)).toBe(label)
})

test("routes read in the order the hub lists them", () => {
  expect(routesLabel([LAN, RELAY])).toBe("LAN · TCP, Relay · QUIC")
})

test("a last route names only its network", () => {
  expect(lastRouteLabel(RELAY)).toBe("Last via Relay")
})

test("a route's detail adds its HTTP version", () => {
  expect(routeDetail(LAN)).toBe("LAN · TCP · HTTP/1.1")
})
