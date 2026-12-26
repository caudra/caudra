import { expect, test } from "bun:test"

import { envClient, type HostRow, type HubEntry, type HubEnvReply } from "@/env/api"
import { EXPIRED, forwardingDetail, heldConflict, SOURCE_LABELS, timeLeft } from "@/env/text"
import { changesOf, planOf, rowsOf, switchesOf } from "@/headless/use-hub-assignments"
import { entryGroups, inUse, siblingsOf, usesByDefault } from "@/headless/use-hub-env"
import { envRefusal, hostGroups, setOps } from "@/headless/use-node-env"
import type { AssignmentsReply, NodeOutcome } from "@/hub-provider-accounts/api"
import { keptSibling, NEW_ENTRY_REFUSED, outcomeReason, switchedFrom, switchOutcome } from "@/hub-provider-accounts/text"
import { Refused } from "@/lib/api"
import { testNodeId } from "@/test/ids"

const STALE = "stale words"
const NOW = Date.parse("2026-12-07T12:00:00Z")
const MINUTE_MS = 60_000
const GPU = testNodeId("gpu")
const NAS = testNodeId("nas")

const entry = (id: string, label: string, extra: Partial<HubEntry> = {}): HubEntry => ({
  id, name: "AWS_PROFILE", label, kind: "variable", masked: true, config_backed: false, holders: [], used_on_hub: false, refusals: [], ...extra,
})
const PROD = entry("env_prod", "prod", { used_on_hub: true })
const STAGING = entry("env_staging", "staging")
const REPLY: HubEnvReply = {
  revision: "4",
  names: [
    { name: "TOKEN", entries: [entry("env_token", "ci", { name: "TOKEN", kind: "secret" })], skipped_on_hub: false },
    { name: "AWS_PROFILE", entries: [STAGING, PROD], skipped_on_hub: false },
  ],
  pass: [],
}

test("entries group by variable name, names and labels in order", () => {
  expect(entryGroups(REPLY).map((group) => [group.name, group.entries.map((listed) => listed.label)])).toEqual([
    ["AWS_PROFILE", ["prod", "staging"]],
    ["TOKEN", ["ci"]],
  ])
})

test("a new entry is used on this hub by default only while the hub uses none of its name", () => {
  expect(inUse(REPLY.names[1])?.label).toBe("prod")
  expect(usesByDefault(REPLY, "AWS_PROFILE")).toBe(false)
  expect(usesByDefault(REPLY, "TOKEN")).toBe(true)
  expect(usesByDefault(REPLY, "NEW_NAME")).toBe(true)
})

const ASSIGNMENTS: AssignmentsReply = {
  revision: "9",
  nodes: [
    { node: GPU, label: "gpu", managed: true, provider_accounts: [], endpoints: [], variables: [PROD.id] },
    { node: NAS, label: "nas", managed: true, provider_accounts: [], endpoints: [] },
  ],
}
const STAGING_RESOURCE = { kind: "variable", id: STAGING.id } as const

test("a node holding a sibling entry switches to this one, and the save takes the sibling off it with the add", () => {
  const rows = rowsOf(ASSIGNMENTS, STAGING_RESOURCE, () => true, siblingsOf(REPLY.names[1]!, STAGING))
  expect(rows.map((row) => [row.label, row.held?.map((sibling) => sibling.label)])).toEqual([["gpu", ["prod"]], ["nas", undefined]])
  const plan = planOf(rows, new Map([[GPU, true], [NAS, true]]))
  expect(switchesOf(plan).map((row) => row.label)).toEqual(["gpu"])
  expect(changesOf(STAGING_RESOURCE, plan)).toEqual([
    { resource: STAGING_RESOURCE, add: [{ node: GPU }, { node: NAS }], remove: [] },
    { resource: { kind: "variable", id: PROD.id }, add: [], remove: [{ node: GPU }] },
  ])
})

test("a plain add sends no sibling change", () => {
  const rows = rowsOf(ASSIGNMENTS, STAGING_RESOURCE, () => true, siblingsOf(REPLY.names[1]!, STAGING))
  expect(changesOf(STAGING_RESOURCE, planOf(rows, new Map([[NAS, true]])))).toEqual([{ resource: STAGING_RESOURCE, add: [{ node: NAS }], remove: [] }])
})

test("a node holding two siblings lists both, and switching takes both off it", () => {
  const OTHER = entry("env_other", "other")
  const twice: AssignmentsReply = { ...ASSIGNMENTS, nodes: [{ ...ASSIGNMENTS.nodes[0]!, variables: [PROD.id, OTHER.id] }] }
  const group = { name: "AWS_PROFILE", entries: [STAGING, PROD, OTHER], skipped_on_hub: false }
  const rows = rowsOf(twice, STAGING_RESOURCE, () => true, siblingsOf(group, STAGING))
  expect(rows[0]!.held?.map((sibling) => sibling.label)).toEqual(["prod", "other"])
  expect(changesOf(STAGING_RESOURCE, planOf(rows, new Map([[GPU, true]])))).toEqual([
    { resource: STAGING_RESOURCE, add: [{ node: GPU }], remove: [] },
    { resource: { kind: "variable", id: PROD.id }, add: [], remove: [{ node: GPU }] },
    { resource: { kind: "variable", id: OTHER.id }, add: [], remove: [{ node: GPU }] },
  ])
})

test.each([
  ["a removed sibling says the node switched", { outcome: "removed" }, switchedFrom("prod")],
  ["a switch the node refused keeps the sibling", { outcome: "refused", code: "switch_refused", reason: "node_refused" }, keptSibling("prod", NEW_ENTRY_REFUSED)],
  ["a sibling the node no longer held says nothing", { outcome: "not_assigned" }, null],
] as const)("%s", (_, outcome, expected) => {
  expect(switchOutcome("prod", { resource: { kind: "variable", id: PROD.id }, node: GPU, ...outcome })).toBe(expected)
})

test("a conflict names the entry the node holds instead", () => {
  const conflict: NodeOutcome = { resource: STAGING_RESOURCE, node: GPU, outcome: "conflict", held: { id: PROD.id, label: "prod" } }
  expect(outcomeReason(conflict)).toBe(heldConflict("prod"))
})

test("a stale write reads as the stale words, and a refused edit as each problem it named", () => {
  expect(envRefusal(new Refused("Precondition Failed", 412), STALE)).toBe(STALE)
  const invalid = new Refused("Some changes do not fit", 422, { kind: "invalid", errors: [{ index: 0, kind: "invalid_name", message: "Bad name" }, { index: 1, kind: "too_large", message: "Too big" }] })
  expect(envRefusal(invalid, STALE)).toBe("Bad name Too big")
})

test("renaming a variable unsets the old name in the same save", () => {
  expect(setOps("NEW", "v", "OLD")).toEqual([{ op: "unset", name: "OLD" }, { op: "set", name: "NEW", value: "v" }])
  expect(setOps("SAME", "v", "SAME")).toEqual([{ op: "set", name: "SAME", value: "v" }])
})

test("host variables group by whether they are forwarded, filtered by name", () => {
  const host = (name: string, forwarding: HostRow["forwarding"]): HostRow => ({ name, source: "process", forwarding })
  const rows = [host("HOME", { state: "built_in" }), host("AWS_REGION", { state: "prefix", detail: "AWS_*" }), host("EDITOR", { state: "not_forwarded" }), host("BASH_ENV", { state: "unforwardable", detail: "bash_startup" })]
  expect(hostGroups(rows, "").map(([group, shown]) => [group, shown.map((row) => row.name)])).toEqual([
    ["forwarded", ["HOME", "AWS_REGION"]],
    ["not_forwarded", ["EDITOR"]],
    ["unforwardable", ["BASH_ENV"]],
  ])
  expect(hostGroups(rows, "aws").flatMap(([, shown]) => shown.map((row) => row.name))).toEqual(["AWS_REGION"])
})

test("an older node tells of a variable that only the .env file of a project sets", async () => {
  const row: HostRow = { name: "API_URL", source: "project_env_file", forwarding: { state: "unforwardable", detail: "project_env_file" } }
  const reply = { revision: "1", set: [], pass: [], host: [row], remembered: [], session_secrets: [], lent: [] }
  const client = envClient(async () => Response.json(reply), { getItem: () => null, setItem: () => {}, removeItem: () => {} })
  expect((await client.read(GPU)).host).toEqual([row])
  expect([SOURCE_LABELS[row.source], forwardingDetail(row.forwarding)]).toEqual(["Project .env", "Only the project's .env sets it"])
})

test("a session secret says how long it has left", () => {
  expect(timeLeft(NOW + 192 * MINUTE_MS, NOW)).toBe("Expires in 3 h 12 min")
  expect(timeLeft(NOW + 120 * MINUTE_MS, NOW)).toBe("Expires in 2 h")
  expect(timeLeft(NOW + 5 * MINUTE_MS, NOW)).toBe("Expires in 5 min")
  expect(timeLeft(NOW - 1, NOW)).toBe(EXPIRED)
})
