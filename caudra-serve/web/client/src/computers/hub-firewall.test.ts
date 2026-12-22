import { expect, test } from "bun:test"

import { policyOf, sourceOf } from "@/computers/firewall"
import { holderComputers, holderStatus, hubFirewallApi, hubOriginOf, HUB_FIREWALL_PATH, leavingHub, nameFree, usedOnText, type HubFirewallListing, type HubHolder } from "@/computers/hub-firewall"
import { machineRows } from "@/headless/use-hub-firewall"
import { SELF_NODE } from "@/lib/node"
import type { TokenStorage } from "@/store/shell"
import { testNodeId } from "@/test/ids"

const STORAGE: TokenStorage = { getItem: () => null, setItem: () => {}, removeItem: () => {} }
const LAPTOP = testNodeId("laptop")
const DESKTOP = testNodeId("desktop")
const HUB_ID = "node_hub"
const PROFILE_ID = "fwp_python"
const REVISION = 3
const STORE_REVISION = "7"
const STALE_MESSAGE = "The hub's firewall profiles changed since they were read"
const PROFILE = { id: PROFILE_ID, name: "Python", policy: policyOf("restricted", []), revision: REVISION, digest: "d", updated_ms: 1, all_nodes: false }
const HOLDER: HubHolder = { node: LAPTOP, assigned: true, status: "applied", reported_revision: REVISION, computers: [{ id: "cmp_dev", name: "dev", status: "live" }] }
const LISTING: HubFirewallListing = { revision: STORE_REVISION, profiles: [{ profile: PROFILE, holders: [HOLDER, { ...HOLDER, node: SELF_NODE, computers: [] }] }] }
const copyOf = (profile: string, hub = HUB_ID) => ({ source: { kind: "hub" as const, hub, tenure: "t", profile } })

test.each([
  ["a current report", HOLDER, "applied"],
  ["a current failure", { ...HOLDER, status: "failed", reason: "no" }, "failed"],
  ["a report of an older revision", { ...HOLDER, reported_revision: REVISION - 1 }, "updating"],
  ["an older report while offline", { ...HOLDER, status: "offline", reported_revision: REVISION - 1 }, "offline"],
  ["an open sync without a report", { ...HOLDER, status: "updating", reported_revision: undefined }, "updating"],
] as const)("%s reads as %p", (_case, holder, expected) => {
  expect(holderStatus(holder, PROFILE)).toBe(expected)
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

test.each([
  ["a copy the machine still holds", LAPTOP, copyOf(PROFILE_ID), false],
  ["a copy withdrawn from the machine", DESKTOP, copyOf(PROFILE_ID), true],
  ["a copy of a deleted profile", LAPTOP, copyOf("fwp_gone"), true],
  ["another hub's copy", LAPTOP, copyOf("fwp_gone", "node_other"), false],
  ["a detached copy", LAPTOP, { source: { kind: "detached" as const, hub: HUB_ID, profile: "fwp_gone" } }, false],
] as const)("%s is leaving the hub: %p", (_case, node, profile, expected) => {
  expect(leavingHub(LISTING, HUB_ID, node, profile)).toBe(expected)
})

test("nothing is leaving the hub before its profiles are read", () => {
  expect(leavingHub(null, HUB_ID, LAPTOP, copyOf("fwp_gone"))).toBe(false)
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
