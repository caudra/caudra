import { expect, test } from "bun:test"

import {
  BUSY_DETAIL,
  changeLines,
  combinePresets,
  coveredText,
  decisionText,
  draftRule,
  effectiveText,
  EMPTY_RULE,
  ENTER_DESTINATION,
  firewallApi,
  firewallSummary,
  FIREWALL_PROTOCOL,
  FIREWALLS_UNREADABLE,
  followerProblem,
  keepDenied,
  LEGACY_DETAIL,
  networkDetail,
  NO_DEVICE,
  OFFLINE_POLICY,
  OUTDATED_NETWORK,
  parsePorts,
  policyOf,
  PORTS_PROBLEM,
  profileReview,
  RUNNING_FIREWALL,
  samePolicy,
  selectedPresets,
  serviceText,
  typedDestination,
  UNKNOWN_DETAIL,
  UNSUPPORTED_TARGET,
  widens,
  type FirewallRule,
  type FirewallView,
} from "@/computers/firewall"
import type { TokenStorage } from "@/store/shell"
import { testNodeId } from "@/test/ids"

const LINKED = testNodeId("linked")
const STORAGE: TokenStorage = { getItem: () => null, setItem: () => {}, removeItem: () => {} }
const PYPI: FirewallRule = { destination: "pypi.org", protocol: "tcp", port: 443, subdomains: false }
const GITHUB: FirewallRule = { destination: "github.com", protocol: "tcp", port: 22, subdomains: true }
const RESTRICTED = policyOf("restricted", [PYPI])
const DEVELOPMENT = { id: "development", version: 1, name: "Development", policy: { ...RESTRICTED, version: 1 as const } }
const INTERNET = policyOf("internet", [])
const DENYING = { ...INTERNET, denied_hosts: ["example.com"] }
const LOST = "the runtime stopped answering"
const VIEW: FirewallView = { id: "cmp_dev", name: "dev", boot: 3, revision: 2, profile: null, policy: RESTRICTED, status: "live", error: null }

function node(answer: () => Response) {
  return firewallApi(async () => answer(), STORAGE, LINKED)
}

test("a public port covers a narrower preset without granting other ports or transports", () => {
  const web = { id: "web", version: 1, name: "Web browsing", policy: { ...RESTRICTED, version: 1 as const, rules: [{ ...PYPI, destination: "@public" }] } }
  const selected = [web, DEVELOPMENT]
  const policy = combinePresets(selected)
  expect(policy).toEqual(web.policy)
  expect(selectedPresets(selected, selected, policy)).toEqual(selected)
  expect(widens(policy, RESTRICTED)).toBe(false)
  expect(widens(RESTRICTED, policy)).toBe(true)
  expect(widens(policy, policyOf("restricted", [GITHUB]))).toBe(true)
  expect(widens(policy, policyOf("restricted", [{ ...PYPI, protocol: "udp" }]))).toBe(true)
})

test("reviewing a profile binds its version, computers and boots, not their order", () => {
  const profile = { id: 1, name: "Python", revision: 4, policy: RESTRICTED }
  const first = { ...VIEW, profile: profile.id }
  const second = { ...first, id: "cmp_second" }
  const review = profileReview(profile, [first, second])
  expect(profileReview(profile, [second, first, VIEW])).toBe(review)
  expect(profileReview(profile, [second])).not.toBe(review)
  expect(profileReview(profile, [first, { ...second, boot: 4 }])).not.toBe(review)
  expect(profileReview(profile, [first, { ...second, revision: 3 }])).not.toBe(review)
  expect(profileReview({ ...profile, revision: 5 }, [first, second])).not.toBe(review)
})

test("a node lists firewalls, a computer a shared change failed on and an unknown status as unconfirmed", async () => {
  const catalog = {
    protocol: FIREWALL_PROTOCOL,
    computers: [{ ...VIEW }, { id: "cmp_old", name: "old", boot: 1, revision: 0, profile: null, policy: null, status: "legacy" }, { ...VIEW, id: "cmp_new", status: "paused" }],
    profiles: [{ id: 1, name: "Python", revision: 4, policy: RESTRICTED }],
    presets: [DEVELOPMENT],
  }
  const listed = await node(() => Response.json(catalog)).list()
  expect(listed).toEqual({
    state: "ready",
    computers: [VIEW, { id: "cmp_old", name: "old", boot: 1, revision: 0, profile: null, policy: null, status: "legacy", error: null }, { ...VIEW, id: "cmp_new", status: "unknown" }],
    profiles: catalog.profiles,
    presets: catalog.presets,
  })
  const failed = await node(() => Response.json({ computers: [{ id: "cmp_dev", name: "dev", status: "unknown", error: LOST }] })).change({ action: "block", target: { id: "cmp_dev", boot: 3, revision: 2 } })
  expect(failed).toEqual([{ id: "cmp_dev", name: "dev", boot: null, revision: null, profile: null, policy: null, status: "unknown", error: LOST }])
})

test.each([
  ["no route", () => new Response(null, { status: 404 })],
  ["no POST route", () => new Response(null, { status: 405 })],
  ["the route read as a computer name", () => Response.json({ error: "invalid computer name", reason: "invalid_name" }, { status: 400 })],
  ["another protocol's answer", () => Response.json({ protocol: FIREWALL_PROTOCOL + 1, computers: [], profiles: [] })],
])("a node that answers %s predates firewalls", async (_case, answer) => {
  expect(await node(answer).list()).toEqual({ state: "outdated" })
})

test("a node's other refusals stay errors", async () => {
  await expect(node(() => Response.json({ error: "no", reason: "internal" }, { status: 500 })).list()).rejects.toThrow()
})

test.each([
  ["443", { port: 443 }],
  [" 8000-8100 ", { port: 8000, end_port: 8100 }],
  ["8000–8000", { port: 8000 }],
  ["0", null],
  ["65536", null],
  ["90-80", null],
  ["http", null],
  ["", null],
])("ports %p read as %p", (text, expected) => {
  expect(parsePorts(text)).toEqual(expected)
})

test.each([
  ["pypi.org", { destination: "pypi.org", subdomains: false, note: null }],
  ["https://pypi.org/simple/", { destination: "pypi.org", subdomains: false, note: "Saved as pypi.org. Rules match names, not paths." }],
  ["*.github.com", { destination: "github.com", subdomains: true, note: "Saved as github.com and its subdomains." }],
  ["http://[2001:db8::1]:8080/", { destination: "2001:db8::1", subdomains: false, note: "Saved as 2001:db8::1. Rules match names, not paths." }],
])("destination %p is saved as %p", (text, expected) => {
  expect(typedDestination(text)).toEqual(expected)
})

test("a draft rule takes the service's port, or the typed protocol and ports for another", () => {
  expect(draftRule({ ...EMPTY_RULE, destination: "pypi.org" })).toEqual({ rule: PYPI, note: null })
  expect(draftRule({ ...EMPTY_RULE, destination: "*.github.com", service: "SSH" })).toEqual({ rule: GITHUB, note: "Saved as github.com and its subdomains." })
  expect(draftRule({ ...EMPTY_RULE, destination: "203.0.113.5", service: "other", protocol: "udp", ports: "51820" })).toEqual({
    rule: { destination: "203.0.113.5", protocol: "udp", port: 51820, subdomains: false },
    note: null,
  })
  expect(draftRule({ ...EMPTY_RULE, destination: "  " })).toEqual({ problem: ENTER_DESTINATION })
  expect(draftRule({ ...EMPTY_RULE, destination: "pypi.org", service: "other", ports: "99999" })).toEqual({ problem: PORTS_PROBLEM })
})

test.each([
  [PYPI, "HTTPS"],
  [{ ...PYPI, protocol: "udp" as const }, "UDP 443"],
  [{ ...PYPI, port: 8000, end_port: 8100 }, "TCP 8000–8100"],
])("rule %p names its service %p", (rule, expected) => {
  expect(serviceText(rule)).toBe(expected)
})

test("changes name the mode, each added rule and each removed one", () => {
  expect(changeLines(null, OFFLINE_POLICY)).toEqual(["Sets Offline"])
  expect(changeLines(RESTRICTED, RESTRICTED)).toEqual([])
  expect(changeLines(RESTRICTED, policyOf("restricted", [GITHUB]))).toEqual(["Allows github.com and subdomains on SSH", "Stops allowing pypi.org on HTTPS"])
  expect(changeLines(RESTRICTED, INTERNET)).toEqual(["Changes Restricted to Internet"])
})

test("changes name each website blocked and no longer blocked, but none that a parent covers", () => {
  expect(changeLines(INTERNET, DENYING)).toEqual(["Blocks example.com and subdomains"])
  expect(changeLines(DENYING, INTERNET)).toEqual(["Stops blocking example.com and subdomains"])
  expect(changeLines(DENYING, { ...RESTRICTED, denied_hosts: ["cdn.example.com", "tracker.test"] })).toEqual([
    "Changes Internet to Restricted",
    "Allows pypi.org on HTTPS",
    "Blocks tracker.test and subdomains",
    "Stops blocking example.com and subdomains",
  ])
})

test("what a firewall reaches counts the blocked websites, unless it reaches nothing", () => {
  expect(effectiveText(DENYING)).toBe(`${effectiveText(INTERNET)} 1 website stays blocked, whatever else is allowed.`)
  expect(effectiveText({ ...RESTRICTED, denied_hosts: ["cdn.pypi.org", "tracker.test"] })).toBe(`${effectiveText(RESTRICTED)} 2 websites stay blocked, whatever else is allowed.`)
  for (const closed of [OFFLINE_POLICY, policyOf("restricted", [])]) expect(effectiveText(keepDenied(DENYING, closed))).toBe(effectiveText(closed))
})

test.each([
  ["offline to empty restricted", OFFLINE_POLICY, policyOf("restricted", []), false],
  ["offline to restricted", OFFLINE_POLICY, RESTRICTED, true],
  ["an added rule", RESTRICTED, policyOf("restricted", [PYPI, GITHUB]), true],
  ["a removed rule", policyOf("restricted", [PYPI, GITHUB]), RESTRICTED, false],
  ["restricted to internet", RESTRICTED, INTERNET, true],
  ["internet to restricted", INTERNET, RESTRICTED, false],
  ["restricted to offline", RESTRICTED, OFFLINE_POLICY, false],
  ["a host no longer denied", DENYING, INTERNET, true],
  ["a host denied besides", INTERNET, DENYING, false],
  ["a denied host's parent denied", { ...INTERNET, denied_hosts: ["cdn.example.com"] }, DENYING, false],
  ["a denying firewall taken offline", DENYING, OFFLINE_POLICY, false],
])("%s widens access: %p", (_case, before, next, expected) => {
  expect(widens(before, next)).toBe(expected)
})

test("editing a firewall that denies hosts sends them back with the change", async () => {
  const view = { ...VIEW, policy: DENYING }
  const listed = await node(() => Response.json({ protocol: FIREWALL_PROTOCOL, computers: [view], profiles: [] })).list()
  if (listed.state !== "ready") throw new Error(listed.state)
  const policy = keepDenied(listed.computers[0]!.policy!, RESTRICTED)
  let sent: unknown
  await firewallApi(async (_url, init) => {
    sent = JSON.parse(String(init?.body))
    return Response.json({ computers: [view] })
  }, STORAGE, LINKED).change({ action: "apply", target: { id: VIEW.id, boot: 3, revision: 2 }, policy })
  expect(sent).toMatchObject({ policy: { mode: "restricted", rules: [PYPI], denied_hosts: ["example.com"] } })
  expect(samePolicy(policy, RESTRICTED)).toBe(false)
  expect(keepDenied(RESTRICTED, INTERNET)).toEqual(INTERNET)
  expect(selectedPresets([DEVELOPMENT], [DEVELOPMENT], policy)).toEqual([DEVELOPMENT])
})

test.each([
  ["live", { label: "Restricted · 1", tone: "muted", detail: RUNNING_FIREWALL, mode: "restricted" }, "Restricted · 1, in force"],
  ["busy", { label: "Busy", tone: "busy", detail: BUSY_DETAIL, mode: null }, `Busy. ${BUSY_DETAIL}`],
  ["disabled", { label: "No network", tone: "muted", detail: NO_DEVICE, mode: "offline" }, `No network. ${NO_DEVICE}`],
  ["legacy", { label: "Internet", tone: "warn", detail: LEGACY_DETAIL, mode: null }, `Internet. ${LEGACY_DETAIL}`],
  ["unknown", { label: "Unconfirmed", tone: "error", detail: UNKNOWN_DETAIL, mode: null }, `Unconfirmed. ${UNKNOWN_DETAIL}`],
] as const)("a %s firewall reads as its summary and details line", (status, summary, detail) => {
  const view = { ...VIEW, status, policy: status === "legacy" ? null : RESTRICTED }
  expect(firewallSummary(view, "public", "ready")).toEqual(summary)
  expect(networkDetail(summary, status)).toBe(detail)
})

test("without a firewall view the summary says how far reading got, never the stale creation setting", () => {
  expect(firewallSummary(undefined, "none", "outdated")).toEqual({ label: "Offline", tone: "muted", detail: OUTDATED_NETWORK, mode: null })
  expect(firewallSummary(undefined, "public", "failed")).toEqual({ label: "Unconfirmed", tone: "error", detail: FIREWALLS_UNREADABLE, mode: null })
  expect(firewallSummary(undefined, "public", "reading").label).toBe("Checking…")
  expect(firewallSummary({ ...VIEW, status: "unknown", error: LOST }, "public", "ready").detail).toBe(LOST)
})

test.each([
  ["without a boot", { ...VIEW, boot: null }, RESTRICTED, UNSUPPORTED_TARGET],
  ["busy", { ...VIEW, status: "busy" as const }, RESTRICTED, BUSY_DETAIL],
  ["without a network device", { ...VIEW, status: "disabled" as const }, OFFLINE_POLICY, NO_DEVICE],
  ["unconfirmed, given access", { ...VIEW, status: "unknown" as const }, RESTRICTED, UNKNOWN_DETAIL],
  ["unconfirmed, blocked", { ...VIEW, status: "unknown" as const }, OFFLINE_POLICY, null],
  ["stopped", { ...VIEW, status: "next_start" as const }, INTERNET, null],
])("a follower %s takes the change or says why not", (_case, view, policy, expected) => {
  expect(followerProblem(view, policy)).toBe(expected)
})

test("a check names the rule that allowed it, or why it was blocked", () => {
  const policy = policyOf("restricted", [GITHUB, PYPI])
  expect(decisionText({ allowed: true, reason: "rule", rule: 1 }, policy)).toBe("Matches pypi.org on HTTPS.")
  expect(decisionText({ allowed: false, reason: "no_matching_rule", rule: null }, policy)).toBe("No rule allows it.")
})

test("a covered rule names the rule that already allows it", () => {
  const policy = policyOf("restricted", [GITHUB, { ...GITHUB, destination: "api.github.com", subdomains: false }])
  expect(coveredText({ policy, warnings: [{ rule: 1, covered_by: 0, kind: "shadowed" }] }, policy, 1)).toBe("github.com and subdomains on SSH already allows this, so nothing was added.")
  expect(coveredText({ policy, warnings: [] }, policy, 1)).toBeNull()
})
