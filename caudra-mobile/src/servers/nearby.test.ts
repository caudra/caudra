import { expect, test } from "bun:test"

import type { AddressKind, DirectPaths } from "~/servers/address"
import { nearbyRoute, socketOrigin } from "~/servers/nearby"
import type { NearbyRoute } from "~/servers/quic-sockets"

const CONNECT_HOST = "quiet-otter.d.caudra.net"
const TAILNET = "http://100.64.0.2:22837"
const TAILNET_V6 = "http://[fd7a:115c:a1e0::2]:22837"
const LAN = "http://192.168.1.20:22837"
const TAILSCALE_CANDIDATE = "100.64.0.2:41641"
const TAILSCALE_V6_CANDIDATE = "[fd7a:115c:a1e0:0:0:0:0:2]:41641"
const LAN_CANDIDATE = "192.168.1.20:41641"
const DIRECT: DirectPaths = {
  host: CONNECT_HOST,
  candidates: [
    { address: "203.0.113.7:51234", via: "public" },
    { address: TAILSCALE_CANDIDATE, via: "tailscale" },
    { address: TAILSCALE_V6_CANDIDATE, via: "tailscale" },
    { address: LAN_CANDIDATE, via: "lan" },
  ],
}

test.each<[string, string, AddressKind, DirectPaths | null, string | null]>([
  ["the Tailscale address", TAILNET, "tailscale", DIRECT, TAILSCALE_CANDIDATE],
  ["an IPv6 Tailscale address written another way", TAILNET_V6, "tailscale", DIRECT, TAILSCALE_V6_CANDIDATE],
  ["the LAN address", LAN, "direct", DIRECT, LAN_CANDIDATE],
  ["a LAN address of another IP", "http://192.168.1.21:22837", "direct", DIRECT, null],
  ["a Tailscale address with only a LAN candidate of its IP", TAILNET, "tailscale", { ...DIRECT, candidates: [{ address: TAILSCALE_CANDIDATE, via: "lan" }] }, null],
  ["the relay", `https://${CONNECT_HOST}`, "connect", DIRECT, null],
  ["a server that named no connect host", TAILNET, "tailscale", null, null],
])("the nearby route from %s", (_, at, kind, direct, address) => {
  const route = nearbyRoute(new URL(at), kind, direct)

  expect(route).toEqual(address === null ? null : { address, origin: at })
})

/** Sockets that carry every nearby route, or none, as on iOS, noting each route they were given. */
function sockets(carry: boolean) {
  const given: [string, NearbyRoute | null][] = []
  return {
    given,
    nearby: (host: string, route: NearbyRoute | null) => {
      given.push([host, route])
      return carry && route !== null
    },
  }
}

test("sockets whose tickets a nearby address handed out open at the connect host over QUIC there", () => {
  const carried = sockets(true)

  const opened = socketOrigin(new URL(TAILNET), "tailscale", DIRECT, carried)

  expect(opened).toEqual({ origin: new URL(`https://${CONNECT_HOST}`), nearbyHost: CONNECT_HOST })
  expect(carried.given).toEqual([[CONNECT_HOST, { address: TAILSCALE_CANDIDATE, origin: TAILNET }]])
})

test.each<[string, string, AddressKind, boolean]>([
  ["the IP matches no candidate", "http://100.64.0.9:22837", "tailscale", true],
  ["the quic module cannot carry them, as on iOS", TAILNET, "tailscale", false],
  ["the app picked the relay", `https://${CONNECT_HOST}`, "connect", true],
])("sockets open at the address that handed out their tickets when %s, and the host leaves any nearby route", (_, at, kind, carry) => {
  const carried = sockets(carry)

  const opened = socketOrigin(new URL(at), kind, DIRECT, carried)

  expect(opened).toEqual({ origin: new URL(at), nearbyHost: null })
  expect(carried.given.at(-1)?.[0]).toBe(CONNECT_HOST)
})

test("without a connect host the server named, sockets open where their tickets came from", () => {
  const carried = sockets(true)

  expect(socketOrigin(new URL(TAILNET), "tailscale", null, carried)).toEqual({ origin: new URL(TAILNET), nearbyHost: null })
  expect(carried.given).toEqual([])
})
