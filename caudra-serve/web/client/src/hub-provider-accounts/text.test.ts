import { expect, test } from "bun:test"

import { BASE_URL_EMPTY, BASE_URL_SCHEME, BASE_URL_SECRET, baseUrlProblem, ENTERPRISE_HOST_EMPTY, ENTERPRISE_HOST_INSECURE, ENTERPRISE_HOST_MALFORMED, ENTERPRISE_HOST_PUBLIC, enterpriseHostProblem, freshestReading, type FreshestReading, parsedModels, readingAgeOf, resetsAt, sharedWith, usedBy } from "@/hub-provider-accounts/text"
import type { HubReading, QuotaReading } from "@/hub-provider-accounts/api"

const NOW = Date.parse("2026-11-30T12:00:00Z")
const HOUR_MS = 3_600_000

test.each([
  [true, ["gpu", "nas"], "Used on this hub, lent to gpu, nas"],
  [true, [], "Used on this hub, lent to no node"],
  [false, ["gpu", "nas"], "Lent to gpu, nas"],
  [false, [], "Not used on this hub or lent to any node"],
  [null, [], "Not lent to any node"],
  [null, ["gpu", "nas"], "Lent to gpu, nas"],
] as const)("summarizes hub use %p and nodes %p", (hub, nodes, expected) => expect(usedBy(hub, nodes)).toBe(expected))

test("a reading says its age, and each window when it resets", () => {
  const reading = { node: "gpu", observed_at_ms: NOW - 2 * HOUR_MS, windows: [{ label: "5h", used_percent: 40, resets_at_ms: NOW + 3 * HOUR_MS }, { label: "weekly", used_percent: 12.5 }] }

  expect(reading.windows.map(resetsAt)).toEqual([new Date(NOW + 3 * HOUR_MS).toISOString(), null])
  expect(readingAgeOf(reading, NOW)).toBe("Read 2 h ago")
})

const nodeRead = (node: string, hoursAgo: number) => ({ node, observed_at_ms: NOW - hoursAgo * HOUR_MS, windows: [{ label: "5h", used_percent: 40 }] })
const hubRead = (hoursAgo: number) => ({ state: "read" as const, reading: false, stale: false, observed_at_ms: NOW - hoursAgo * HOUR_MS, windows: [{ label: "5h", used_percent: 70 }] })
const OLDER_NODE = nodeRead("gpu", 2)
const NEWER_NODE = nodeRead("nas", 1)

test.each<[string, QuotaReading[], HubReading | undefined, FreshestReading | null]>([
  ["the newest node reading beats an older one", [OLDER_NODE, NEWER_NODE], undefined, { reader: "node", reading: NEWER_NODE }],
  ["the hub's own reading wins when it is newer", [OLDER_NODE, NEWER_NODE], hubRead(0), { reader: "hub", reading: hubRead(0) }],
  ["a newer node reading beats the hub's own", [NEWER_NODE], hubRead(2), { reader: "node", reading: NEWER_NODE }],
  ["a failed hub read is ignored", [OLDER_NODE], { state: "failed", reading: false, reason: "refused" }, { reader: "node", reading: OLDER_NODE }],
  ["a hub that has not read is ignored", [OLDER_NODE], { state: "not_read", reading: true }, { reader: "node", reading: OLDER_NODE }],
  ["no reading gives none", [], { state: "not_read", reading: false }, null],
])("%s", (_case, readings, hub_reading, expected) => {
  expect(freshestReading({ readings, hub_reading })).toEqual(expected)
})

test.each([
  [0, null],
  [1, "Also lent to 1 other node"],
  [3, "Also lent to 3 other nodes"],
])("an account lent to %i other nodes says %p", (others, text) => {
  expect(sharedWith(others)).toBe(text)
})

test.each([
  ["acme", null],
  ["https://acme.ghe.com/", null],
  [" ", ENTERPRISE_HOST_EMPTY],
  ["http://acme.ghe.com", ENTERPRISE_HOST_INSECURE],
  ["acme.ghe.com/login", ENTERPRISE_HOST_MALFORMED],
  ["acme.ghe.com:8443", ENTERPRISE_HOST_MALFORMED],
  ["api.github.com", ENTERPRISE_HOST_PUBLIC],
])("the enterprise host %p reads as %p", (host, problem) => {
  expect(enterpriseHostProblem(host)).toBe(problem)
})

test.each([
  ["https://llm.example.com/v1", null],
  ["http://localhost:8080/v1", null],
  ["", BASE_URL_EMPTY],
  ["llm.example.com", BASE_URL_SCHEME],
  ["file:///etc/passwd", BASE_URL_SCHEME],
  ["https://user:sk@llm.example.com/v1", BASE_URL_SECRET],
  ["https://llm.example.com/v1?key=sk", BASE_URL_SECRET],
])("the base URL %p reads as %p", (url, problem) => {
  expect(baseUrlProblem(url)).toBe(problem)
})

test("models split at commas, spaces, and line breaks, once each", () => {
  expect(parsedModels("large, small\nlarge  tiny")).toEqual(["large", "small", "tiny"])
})
