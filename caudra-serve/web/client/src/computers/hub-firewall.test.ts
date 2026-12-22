import { expect, test } from "bun:test"

import { policyOf, sourceOf, type FirewallCatalog } from "@/computers/firewall"
import { ALL_MACHINES_ON, holderComputers, holderDetail, holderStatus, hubFirewallApi, hubOriginOf, HUB_FIREWALL_PATH, machineLines, machineUsage, moveRefusal, nameFree, usedOnText, type HubFirewallListing, type HubHolder } from "@/computers/hub-firewall"
import { machineRows, MAX_POLL_MS, pollDelay, RETRYING_POLL_MS, UPDATING_POLL_MS } from "@/headless/use-hub-firewall"
import { SELF_NODE } from "@/lib/node"
import type { TokenStorage } from "@/store/shell"
import { testNodeId } from "@/test/ids"

const STORAGE: TokenStorage = { getItem: () => null, setItem: () => {}, removeItem: () => {} }
const LAPTOP = testNodeId("laptop")
const PROFILE_ID = "fwp_python"
const REVISION = 3
const STORE_REVISION = "7"
const STALE_MESSAGE = "The hub's firewall profiles changed since they were read"
const PROFILE = { id: PROFILE_ID, name: "Python", policy: policyOf("restricted", []), revision: REVISION, digest: "d", updated_ms: 1, all_nodes: false }
const HOLDER: HubHolder = { node: LAPTOP, assigned: true, status: "applied", reported_revision: REVISION, computers: [{ id: "cmp_dev", name: "dev", status: "live" }] }
const LISTING: HubFirewallListing = { revision: STORE_REVISION, profiles: [{ profile: PROFILE, holders: [HOLDER, { ...HOLDER, node: SELF_NODE, computers: [] }] }] }

test.each([
  ["a current report", HOLDER, "applied"],
  ["a current failure", { ...HOLDER, status: "failed", reason: "no" }, "failed"],
  ["a current hold back", { ...HOLDER, status: "unreviewed" }, "unreviewed"],
  ["a hold back of an older revision", { ...HOLDER, status: "unreviewed", reported_revision: REVISION - 1 }, "updating"],
  ["a report of an older revision", { ...HOLDER, reported_revision: REVISION - 1 }, "updating"],
  ["an older report while offline", { ...HOLDER, status: "offline", reported_revision: REVISION - 1 }, "offline"],
  ["an open sync without a report", { ...HOLDER, status: "updating", reported_revision: undefined }, "updating"],
] as const)("%s reads as %p", (_case, holder, expected) => {
  expect(holderStatus(holder, PROFILE)).toBe(expected)
})

test.each([
  ["a failure the machine retries", { ...HOLDER, status: "failed", reason: "the disk is full.", retrying: true }, "Laptop couldn't apply it: the disk is full. Retrying automatically."],
  ["a failure it does not", { ...HOLDER, status: "failed", reason: "unknown preset" }, "Laptop couldn't apply it: unknown preset."],
] as const)("%s says so", (_case, holder, expected) => {
  expect(holderDetail("Laptop", holder, "failed")).toBe(expected)
})

const MIRROR_ID = 4
const NO_COMPUTERS: HubHolder["computers"] = []
const CATALOG: FirewallCatalog = {
  state: "ready",
  profiles: [{ id: MIRROR_ID, name: "Python", revision: 1, policy: PROFILE.policy, source: { kind: "hub", hub: "hub", tenure: "t", profile: PROFILE_ID } }],
  computers: [
    { id: "cmp_web", name: "web", boot: 1, revision: 1, profile: MIRROR_ID, policy: PROFILE.policy, status: "live", error: null },
    { id: "cmp_own", name: "own", boot: 1, revision: 1, profile: null, policy: null, status: "live", error: null },
  ],
}

test.each([
  ["a machine read now", CATALOG, true, HOLDER, { reachable: true, known: true, names: ["web"] }],
  ["a machine read before it went offline", CATALOG, false, HOLDER, { reachable: false, known: true, names: ["web"] }],
  ["an offline machine that reported an older revision", null, false, { ...HOLDER, status: "offline", reported_revision: REVISION - 1 }, { reachable: false, known: true, names: ["dev"] }],
  ["an offline machine that never reported", null, false, { ...HOLDER, status: "offline", reported_revision: undefined, computers: NO_COMPUTERS }, { reachable: false, known: false, names: [] }],
  ["a machine whose read failed with nothing read", null, true, HOLDER, { reachable: false, known: true, names: ["dev"] }],
] as const)("%s shows the computers last known to use the profile", (_case, catalog, reachable, holder, expected) => {
  const usage = machineUsage(PROFILE_ID, holder, catalog, reachable)
  expect({ reachable: usage.reachable, known: usage.known, names: usage.followers.map((follower) => follower.name) }).toEqual({ ...expected, names: [...expected.names] })
})

const RESOURCE = { kind: "firewall_profile", id: PROFILE_ID } as const

test.each([
  ["the machine takes it back", { node: LAPTOP, resource: RESOURCE, outcome: "assigned" }, null],
  ["the machine refuses it", { node: LAPTOP, resource: RESOURCE, outcome: "refused" }, "Created on the hub, but couldn't assign it to Laptop. It keeps using its own profile."],
] as const)("a move where %s says so", (_case, result, expected) => {
  expect(moveRefusal({ results: [result] }, "Laptop")).toBe(expected)
})

test.each([
  ["every machine applied it", [HOLDER], 0, null],
  ["a machine is applying it", [{ ...HOLDER, reported_revision: REVISION - 1 }], 0, UPDATING_POLL_MS],
  ["a machine failed and retries", [{ ...HOLDER, status: "failed", retrying: true }], 0, RETRYING_POLL_MS],
  ["a machine failed for good", [{ ...HOLDER, status: "failed" }], 0, null],
  ["a machine is offline", [{ ...HOLDER, status: "offline" }], 0, null],
  ["the hub failed to answer twice", [{ ...HOLDER, reported_revision: REVISION - 1 }], 2, UPDATING_POLL_MS * 4],
  ["the hub keeps failing to answer", [{ ...HOLDER, reported_revision: REVISION - 1 }], 10, MAX_POLL_MS],
] as const)("the page reads the hub's profiles again when %s", (_case, holders, failures, expected) => {
  expect(pollDelay({ revision: STORE_REVISION, profiles: [{ profile: PROFILE, holders: [...holders] }] }, failures)).toBe(expected)
})

test.each([
  ["nothing changes", { add: [], remove: [] }, null, []],
  ["a machine gets it and another loses it", { add: [{ label: "Laptop" }], remove: [{ label: "Desk" }] }, null, ["Gives it to Laptop", "Takes it off Desk"]],
  ["it goes to every machine", { add: [], remove: [] }, true, [ALL_MACHINES_ON]],
] as const)("the summary says so when %s", (_case, plan, allNodes, expected) => {
  expect(machineLines(plan, allNodes)).toEqual([...expected])
})

test("a hub profile counts its machines and the computers they last named", () => {
  expect(usedOnText(LISTING.profiles[0]!)).toBe("Used on 2 machines · 1 computer")
  expect(usedOnText({ holders: [] })).toBe("Not given to any machine.")
})

test("a machine's computers show only once it reported the current revision", () => {
  expect(holderComputers(HOLDER, PROFILE).map((view) => [view.name, view.status])).toEqual([["dev", "live"]])
  expect(holderComputers({ ...HOLDER, computers: [{ id: "cmp_x", name: "x", status: "strange", error: "lost" }] }, PROFILE)[0]).toMatchObject({ status: "unknown", error: "lost" })
  expect(holderComputers({ ...HOLDER, reported_revision: REVISION - 1 }, PROFILE)).toEqual([])
})

test("a node's copy finds its hub profile only on the hub that keeps it", () => {
  expect(hubOriginOf(LISTING, { source: { kind: "hub", hub: "hub", tenure: "t", profile: PROFILE_ID } })?.profile.name).toBe(PROFILE.name)
  expect(hubOriginOf(LISTING, { source: { kind: "detached", hub: "other", profile: "fwp_other" } })).toBeUndefined()
  expect(hubOriginOf(LISTING, {})).toBeUndefined()
  expect(sourceOf({})).toEqual({ kind: "local" })
})

test("a name another hub profile has is taken, whatever its case", () => {
  expect(nameFree(LISTING, " python ", null)).toBe(false)
  expect(nameFree(LISTING, "python", PROFILE_ID)).toBe(true)
  expect(nameFree(LISTING, "Node", null)).toBe(true)
})

test("an edit sends the revision read in If-Match and a stale one reads as stale", async () => {
  const sent: Request[] = []
  const api = hubFirewallApi(async (input, init) => {
    sent.push(new Request(new URL(String(input), "http://hub"), init))
    if (sent.length === 1) return Response.json({ revision: "8", profile: PROFILE })
    return Response.json({ error: STALE_MESSAGE, kind: "stale" }, { status: 412 })
  }, STORAGE)
  const saved = await api.update(STORE_REVISION, PROFILE_ID, { name: "Py" })
  expect(saved).toEqual({ revision: "8", profile: PROFILE, results: [] })
  expect(sent[0]!.method).toBe("PUT")
  expect(new URL(sent[0]!.url).pathname).toBe(`${HUB_FIREWALL_PATH}/profiles/${PROFILE_ID}`)
  expect(sent[0]!.headers.get("If-Match")).toBe(`"${STORE_REVISION}"`)
  expect(await sent[0]!.json()).toEqual({ name: "Py" })
  await expect(api.remove(STORE_REVISION, PROFILE_ID)).rejects.toMatchObject({ status: 412 })
})

test("this hub comes first among the machines, then the managed nodes and those still holding the profile", () => {
  const reply = {
    revision: "1",
    nodes: [
      { node: "b", label: "Beta", managed: true, provider_accounts: [], endpoints: [] },
      { node: "c", label: "Gamma", managed: false, provider_accounts: [], endpoints: [], firewall_profiles: [PROFILE_ID] },
      { node: "d", label: "Delta", managed: false, provider_accounts: [], endpoints: [] },
    ],
    hub_firewall_profiles: [PROFILE_ID],
  }
  const rows = machineRows(reply, PROFILE_ID, () => true)
  expect(rows.map((row) => [row.id, row.holds])).toEqual([["self", true], ["b", false], ["c", true]])
  expect(machineRows(reply, null, () => true)[0]!.holds).toBe(false)
})
