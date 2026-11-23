import { expect, test } from "bun:test"
import type { ConnectionFailure } from "@/connection/diagnosis"

import { CONNECT_PROBE_MS, NEARBY_PROBE_MS, firstReachable, parseAddresses, parseDirect, probeOrder, punchable, type Address, type Candidate, type CandidateVia, type DirectPaths } from "./address"

const DIRECT = "http://192.168.1.20:22837"
const TAILNET = "http://100.101.102.103:22837"
const CONNECT = "https://quiet-otter.d.caudra.net"
const LOOPBACK = "http://127.0.0.1:7788"
const CONNECT_HOST = "quiet-otter.d.caudra.net"
const IPV6_CANDIDATE = "[2001:db8::22]:41641"
const PUBLIC_CANDIDATE = "203.0.113.7:51234"
const TAILSCALE_CANDIDATE = "100.101.102.103:41641"
const LAN_CANDIDATE = "192.168.1.20:41641"
const ADDRESSES: Address[] = [
  { kind: "connect", url: CONNECT },
  { kind: "tailscale", url: TAILNET },
  { kind: "direct", url: DIRECT },
]

test.each<[string, string | null, Candidate[]]>([
  [
    "nothing worked yet: direct, then Tailscale, then connect",
    null,
    [
      { url: DIRECT, timeoutMs: NEARBY_PROBE_MS },
      { url: TAILNET, timeoutMs: NEARBY_PROBE_MS },
      { url: CONNECT, timeoutMs: CONNECT_PROBE_MS },
    ],
  ],
  [
    "the connect address worked last: it comes first, with its own time",
    CONNECT,
    [
      { url: CONNECT, timeoutMs: CONNECT_PROBE_MS },
      { url: DIRECT, timeoutMs: NEARBY_PROBE_MS },
      { url: TAILNET, timeoutMs: NEARBY_PROBE_MS },
    ],
  ],
  [
    "an address the server no longer lists worked last: it is tried first all the same",
    LOOPBACK,
    [
      { url: LOOPBACK, timeoutMs: NEARBY_PROBE_MS },
      { url: DIRECT, timeoutMs: NEARBY_PROBE_MS },
      { url: TAILNET, timeoutMs: NEARBY_PROBE_MS },
      { url: CONNECT, timeoutMs: CONNECT_PROBE_MS },
    ],
  ],
])("probe order when %s", (_case, lastWorking, expected) => {
  expect(probeOrder(ADDRESSES, lastWorking)).toEqual(expected)
})

/** A probe each candidate settles by hand, in whatever order a test picks. */
function manualProbes() {
  const pending = new Map<string, PromiseWithResolvers<ConnectionFailure | null>>()
  const probe = (candidate: Candidate) => {
    const settle = Promise.withResolvers<ConnectionFailure | null>()
    pending.set(candidate.url, settle)
    return settle.promise
  }
  return { probe, answer: (url: string, failure: ConnectionFailure | null) => pending.get(url)!.resolve(failure), fail: (url: string) => pending.get(url)!.reject(new Error(url)) }
}

test("every address is probed at once, and the first in order that answers wins", async () => {
  const { probe, answer } = manualProbes()
  const reached = firstReachable(probeOrder(ADDRESSES, null), probe)
  answer(CONNECT, null)
  answer(TAILNET, "signed-out")
  answer(DIRECT, "timeout")
  expect(await reached).toEqual({ url: TAILNET, failure: null })
})

test("a probe that throws counts as unreachable", async () => {
  const { probe, answer, fail } = manualProbes()
  const reached = firstReachable(probeOrder(ADDRESSES, null), probe)
  fail(DIRECT)
  answer(TAILNET, "unreachable")
  answer(CONNECT, null)
  expect(await reached).toEqual({ url: CONNECT, failure: null })
})

test("a relay certificate failure is not lost behind an unreachable local address", async () => {
  const result = await firstReachable(probeOrder(ADDRESSES, null), async ({ url }) => url === CONNECT ? "tls" : "timeout")
  expect(result).toEqual({ url: null, failure: "tls" })
})

test("addresses keep the kinds this build knows, as origins", () => {
  const body = { addresses: [{ kind: "direct", url: `${DIRECT}/` }, { kind: "carrier-pigeon", url: "http://10.0.0.1" }, { kind: "connect", url: CONNECT }] }
  expect(parseAddresses(body)).toEqual([
    { kind: "direct", url: DIRECT },
    { kind: "connect", url: CONNECT },
  ])
})

test.each<[string, unknown, DirectPaths | null]>([
  [
    "candidates and their host",
    { addresses: [], direct: [{ address: IPV6_CANDIDATE, via: "ipv6" }, { address: PUBLIC_CANDIDATE, via: "public" }], direct_host: CONNECT_HOST },
    { host: CONNECT_HOST, candidates: [{ address: IPV6_CANDIDATE, via: "ipv6" }, { address: PUBLIC_CANDIDATE, via: "public" }] },
  ],
  [
    "a way this build does not know is dropped",
    { addresses: [], direct: [{ address: IPV6_CANDIDATE, via: "carrier-pigeon" }, { address: PUBLIC_CANDIDATE, via: "public" }], direct_host: CONNECT_HOST },
    { host: CONNECT_HOST, candidates: [{ address: PUBLIC_CANDIDATE, via: "public" }] },
  ],
  [
    "nearby candidates on the tailnet and the LAN",
    { addresses: [], direct: [{ address: TAILSCALE_CANDIDATE, via: "tailscale" }, { address: LAN_CANDIDATE, via: "lan" }], direct_host: CONNECT_HOST },
    { host: CONNECT_HOST, candidates: [{ address: TAILSCALE_CANDIDATE, via: "tailscale" }, { address: LAN_CANDIDATE, via: "lan" }] },
  ],
  ["a server too old to list any", { addresses: [{ kind: "connect", url: CONNECT }] }, null],
  ["candidates without a host", { addresses: [], direct: [{ address: PUBLIC_CANDIDATE, via: "public" }] }, null],
  ["only ways this build does not know", { addresses: [], direct: [{ address: PUBLIC_CANDIDATE, via: "carrier-pigeon" }], direct_host: CONNECT_HOST }, null],
  ["a direct list that is not one", { addresses: [], direct: "nearby", direct_host: CONNECT_HOST }, null],
])("direct paths: %s", (_case, body, expected) => {
  expect(parseDirect(body)).toEqual(expected)
})

test.each<[CandidateVia, boolean]>([
  ["ipv6", true],
  ["public", true],
  ["punched", false],
  ["tailscale", false],
  ["lan", false],
])("a punch may aim at a %s candidate: %p", (via, aimed) => {
  expect(punchable({ address: PUBLIC_CANDIDATE, via })).toBe(aimed)
})

test("addresses read the same with or without direct paths", () => {
  const body = { addresses: [{ kind: "connect", url: CONNECT }], direct: [{ address: PUBLIC_CANDIDATE, via: "public" }], direct_host: CONNECT_HOST }
  expect(parseAddresses(body)).toEqual([{ kind: "connect", url: CONNECT }])
})
