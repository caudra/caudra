import { expect, test } from "bun:test"
import { ZodError } from "zod"

import { MANAGEMENT_OFF, NO_LONGER_MANAGED, type ProviderAccountsSource } from "@/provider-accounts/fleet"
import { Refused } from "@/lib/api"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import { USAGE_VERSION, type UsageClient, type UsageParams, type UsageReport } from "@/usage/api"
import { part, report, slice, TOTALS, worktreeSlice } from "@/usage/fixture"
import { NO_ACCOUNT, providerKeyLabel } from "@/usage/text"
import {
  emptyChart,
  foldSeries,
  mergeProviderNames,
  mergeSeries,
  mergeUsage,
  OLDER_NODE,
  partValue,
  readUsage,
  SESSION_GONE,
  sessionProblem,
  UNKNOWN_ZONE,
  USAGE_OFFLINE,
  USAGE_UNREADABLE,
  type NodeUsage,
} from "@/usage/fleet"

const HUB = "home"
const GPU = testNodeId("gpu")
const OLD = testNodeId("old")
const DAY = 86_400
const MONDAY = 1_767_571_200
const NOT_FOUND = 404
const OFFLINE = 503
const FORBIDDEN = 403
const REPO = "/home/me/repo"
const PARAMS: UsageParams = { from: MONDAY, to: MONDAY + 3 * DAY, tz: "UTC", step: "day", split: "model", filters: {} }

const usage = (node: NodeId, label: string, answer: UsageReport): NodeUsage => ({ node, label, report: answer, sessions: [] })
const source = (node: NodeId, label: string, skipped: string | null = null): ProviderAccountsSource => ({ node, label, skipped })

const BERLIN = "Europe/Berlin"

function client(answers: Record<string, () => Promise<UsageReport>>) {
  const asked: string[] = []
  const usageClient: UsageClient = {
    report: async (node) => {
      asked.push(node)
      return answers[node]!()
    },
    sessions: async () => ({ version: USAGE_VERSION, sessions: [] }),
    session: async () => { throw new Error("unused") },
    mergeTargets: async () => { throw new Error("unused") },
    merge: async () => { throw new Error("unused") },
  }
  return { usageClient, asked }
}

test("a row each node no longer has a name for carries every such node, with the name a merge on it takes", () => {
  const account = "anthropic/default"
  const stale = (label: string) => report({
    breakdowns: { ...report().breakdowns, provider_account: { rows: [slice(account, 1)], other: null } },
    stale: label === "" ? {} : { [account]: label },
  })

  const merged = mergeUsage([usage(SELF_NODE, HUB, stale("anthropic:default")), usage(GPU, "gpu", stale("")), usage(OLD, "old", stale("anthropic:default"))], [], PARAMS, "model")

  expect(merged.breakdowns.provider_account.rows.map((row) => [row.label, row.cost, row.staleOn])).toEqual([
    [account, 3, [{ node: SELF_NODE, nodeLabel: HUB, subject: "anthropic:default" }, { node: OLD, nodeLabel: "old", subject: "anthropic:default" }]],
  ])
})

test("endpoint rows a provider nests merge across nodes, and keep the node that no longer has the endpoint", () => {
  const endpoint = "decisions:ninfer"
  const nesting = (stale: boolean) => report({
    breakdowns: { ...report().breakdowns, provider: { rows: [{ ...slice("ninfer-4090", 3), endpoints: [slice(endpoint, 1)] }], other: null } },
    stale: stale ? { [endpoint]: endpoint } : {},
  })

  const merged = mergeUsage([usage(SELF_NODE, HUB, nesting(false)), usage(OLD, "old", nesting(true))], [], PARAMS, "provider")

  expect(merged.breakdowns.provider.rows.map((row) => [row.label, row.cost, row.endpoints?.map((nested) => [nested.label, nested.cost, nested.staleOn])])).toEqual([
    ["ninfer-4090", 6, [[endpoint, 2, [{ node: OLD, nodeLabel: "old", subject: endpoint }]]]],
  ])
})

test("nodes with different keys merge: totals add up, rows of a label add up, and each node's projects stay apart", () => {
  const hub = report({
    totals: { ...TOTALS, cost: 2, input: 10, priced_turns: 2 },
    previous: { ...TOTALS, cost: 1 },
    breakdowns: { ...report().breakdowns, model: { rows: [slice("anthropic/opus", 2)], other: null }, project: { rows: [slice(REPO, 2)], other: null } },
  })
  const gpu = report({
    totals: { ...TOTALS, cost: 5, subscription_cost: 3, priced_turns: 1 },
    previous: { ...TOTALS, cost: 4 },
    breakdowns: {
      ...report().breakdowns,
      model: { rows: [slice("openai/gpt", 4), slice("anthropic/opus", 1)], other: slice("", 0.5) },
      project: { rows: [slice(REPO, 5)], other: null },
    },
  })

  const merged = mergeUsage([usage(SELF_NODE, HUB, hub), usage(GPU, "gpu", gpu)], [], PARAMS, "model")

  expect(merged.totals).toEqual({ ...TOTALS, cost: 7, subscription_cost: 3, input: 10, priced_turns: 3 })
  expect(merged.previous).toEqual({ ...TOTALS, cost: 5 })
  expect(merged.breakdowns.model.rows.map((row) => [row.label, row.cost, row.turns])).toEqual([["openai/gpt", 4, 1], ["anthropic/opus", 3, 2]])
  expect(merged.breakdowns.model.other?.cost).toBe(0.5)
  expect(merged.breakdowns.project.rows.map((row) => [row.label, row.nodeLabel, row.cost])).toEqual([[REPO, "gpu", 5], [REPO, HUB, 2]])
  expect(merged.breakdowns.node.rows.map((row) => [row.key, row.cost, row.subscription_cost])).toEqual([[GPU, 5, 3], [SELF_NODE, 2, 0]])
})

test("the same worktree path on two nodes stays apart in breakdowns and chart series", () => {
  const path = "/worktrees/feature"
  const answer = (cost: number) => report({
    breakdowns: { ...report().breakdowns, worktree: { rows: [worktreeSlice(REPO, path, cost)], other: null } },
    series: { step: "day", split: "worktree", points: [{ start: MONDAY, parts: { [path]: part(cost) }, other: null }] },
  })
  const data = mergeUsage([usage(GPU, "gpu", answer(5)), usage(SELF_NODE, HUB, answer(2))], [], { ...PARAMS, filters: { project: REPO } }, "worktree")
  expect(data.breakdowns.worktree.rows.map(({ nodeLabel, label, project, cost }) => [nodeLabel, label, project, cost])).toEqual([["gpu", path, REPO, 5], [HUB, path, REPO, 2]])
  expect(data.series.keys.map(({ key, node, project }) => [node, project, data.series.points[0]?.parts[key]?.cost])).toEqual([[GPU, REPO, 5], [SELF_NODE, REPO, 2]])
})

test("a node that read all time leaves no previous period to compare with", () => {
  const merged = mergeUsage([usage(SELF_NODE, HUB, report({ previous: TOTALS })), usage(GPU, "gpu", report())], [], PARAMS, "model")

  expect(merged.previous).toBeNull()
})

test("series points align by start, every day of the range is present, and the gaps are empty", () => {
  const hub = report({ series: { step: "day", split: "model", points: [{ start: MONDAY, parts: { a: part(1) }, other: null }] } })
  const gpu = report({ series: { step: "day", split: "model", points: [{ start: MONDAY, parts: { a: part(2), b: part(3) }, other: part(4) }, { start: MONDAY + 2 * DAY, parts: { b: part(1) }, other: null }] } })

  const series = mergeSeries([usage(SELF_NODE, HUB, hub), usage(GPU, "gpu", gpu)], "model", "day", MONDAY, MONDAY + 3 * DAY, null, "UTC")

  expect(series.points.map((point) => [point.start, point.parts.a?.cost, point.parts.b?.cost, point.other?.cost])).toEqual([
    [MONDAY, 3, 3, 4],
    [MONDAY + DAY, undefined, undefined, undefined],
    [MONDAY + 2 * DAY, undefined, 1, undefined],
  ])
  expect(series.keys.map((key) => key.key)).toEqual(["a", "b"])
})

test("all time fills the months from the oldest bucket on", () => {
  const january = Date.UTC(2026, 0, 1) / 1000
  const april = Date.UTC(2026, 3, 1) / 1000

  const series = mergeSeries([], "model", "month", null, april + DAY, january + DAY, "UTC")

  expect(series.points.map((point) => point.start)).toEqual([january, Date.UTC(2026, 1, 1) / 1000, Date.UTC(2026, 2, 1) / 1000, april])
})

test("a node split sums each node's parts and remainder into one key per node", () => {
  const gpu = report({ series: { step: "day", split: "provider", points: [{ start: MONDAY, parts: { a: part(2), b: part(3) }, other: part(4) }] } })

  const series = mergeSeries([usage(GPU, "gpu", gpu)], "node", "day", MONDAY, MONDAY + DAY, null, "UTC")

  expect(series.keys).toEqual([{ key: GPU, label: "gpu", node: GPU, nodeLabel: "gpu" }])
  expect(series.points[0]!.parts[GPU]?.cost).toBe(9)
  expect(series.points[0]!.other).toBeNull()
})

test("the chart keeps the keys with the most and folds the rest, and each node's remainder, into Other", () => {
  const points = [{ start: MONDAY, parts: { a: part(5), b: part(1), c: part(3), d: part(0) }, other: part(2) }]
  const series = mergeSeries([usage(GPU, "gpu", report({ series: { step: "day", split: "model", points } }))], "model", "day", MONDAY, MONDAY + DAY, null, "UTC")

  const chart = foldSeries(series, partValue("cost", "billed"), 2)

  expect(chart.keys.map((key) => key.key)).toEqual(["a", "c"])
  expect(chart.folded).toBe(true)
  expect(chart.rows).toEqual([{ start: MONDAY, values: { a: 5, c: 3 }, other: 3, total: 11 }])
})

test("covered spend charts apart from billed spend, never added to it", () => {
  const points = [{ start: MONDAY, parts: { a: part(5, { subscription_cost: 7 }) }, other: null }]
  const series = mergeSeries([usage(GPU, "gpu", report({ series: { step: "day", split: "model", points } }))], "model", "day", MONDAY, MONDAY + DAY, null, "UTC")

  expect(foldSeries(series, partValue("cost", "covered")).rows[0]!.total).toBe(7)
  expect(foldSeries(series, partValue("cost", "billed")).rows[0]!.total).toBe(5)
})

test("skipped and failing nodes stay out of the totals, and coverage says why for each", async () => {
  const sources = [source(SELF_NODE, HUB), source(GPU, "gpu"), source(OLD, "old"), source(testNodeId("laptop"), "laptop", MANAGEMENT_OFF)]
  const { usageClient, asked } = client({
    [SELF_NODE]: async () => report({ totals: { ...TOTALS, cost: 1 } }),
    [GPU]: async () => { throw new Refused("offline", OFFLINE) },
    [OLD]: async () => { throw new Refused("Not Found", NOT_FOUND) },
  })

  const { read, coverage } = await readUsage(usageClient, sources, PARAMS)

  expect(asked.toSorted()).toEqual([GPU, OLD, SELF_NODE].toSorted())
  expect(read.map((row) => row.node)).toEqual([SELF_NODE])
  expect(coverage.map((row) => [row.label, row.problem?.text ?? null])).toEqual([[HUB, null], ["gpu", USAGE_OFFLINE], ["old", OLDER_NODE], ["laptop", MANAGEMENT_OFF]])
})

test.each([
  ["a refusal of management", new Refused("not managing", FORBIDDEN, { error: "x", kind: "not_managing" }), NO_LONGER_MANAGED],
  ["unreadable data", new ZodError([]), USAGE_UNREADABLE],
  ["a v1 node refusing the worktree filter", new Refused("unknown field `worktree`", 400), OLDER_NODE],
  ["a v1 node refusing the worktree split", new Refused("unknown variant `worktree`", 400), OLDER_NODE],
])("%s is told as such", async (_, cause, text) => {
  const { usageClient } = client({ [GPU]: async () => { throw cause } })

  const { coverage } = await readUsage(usageClient, [source(GPU, "gpu")], PARAMS)

  expect(coverage[0]!.problem?.text).toBe(text)
})

test("a session the node no longer holds says so, not that the node is too old", () => {
  expect(sessionProblem(new Refused("no such session", NOT_FOUND, { error: "x", kind: "unknown_session" }))).toBe(SESSION_GONE)
  expect(sessionProblem(new Refused("Not Found", NOT_FOUND))).toBe(OLDER_NODE)
})

test("a node that answers in another time zone than asked stays out of the numbers, and coverage says why", async () => {
  const { usageClient } = client({
    [SELF_NODE]: async () => report({ tz: BERLIN, totals: { ...TOTALS, cost: 1 } }),
    [GPU]: async () => report({ tz: "UTC", totals: { ...TOTALS, cost: 5 } }),
  })

  const { read, coverage } = await readUsage(usageClient, [source(SELF_NODE, HUB), source(GPU, "gpu")], { ...PARAMS, tz: BERLIN })

  expect(read.map((row) => row.node)).toEqual([SELF_NODE])
  expect(coverage.map((row) => [row.label, row.problem?.text ?? null])).toEqual([[HUB, null], ["gpu", UNKNOWN_ZONE]])
})

test.each([
  ["no turn at all", { ...TOTALS }, "cost", "billed", "nothing"],
  ["turns without a price", { ...TOTALS, unpriced_turns: 2, input: 10 }, "cost", "billed", "unpriced"],
  ["priced turns a subscription covered", { ...TOTALS, priced_turns: 1, subscription_cost: 3 }, "cost", "billed", "unbilled"],
  ["priced turns that were billed", { ...TOTALS, priced_turns: 1, cost: 3 }, "cost", "covered", "uncovered"],
  ["tokens of no turn", { ...TOTALS }, "tokens", "billed", "nothing"],
] as const)("an empty chart of %s says so", (_, totals, measure, payer, reason) => {
  expect(emptyChart(totals, measure, payer)).toBe(reason)
})

test("a provider takes this server's name for it, else the name most nodes give it", () => {
  const OWN = "ninfer"
  const SHARED = "gateway"
  const named = (names: Record<string, string>) => report({ provider_names: names })
  const read = [
    usage(GPU, "gpu", named({ [OWN]: "GPU box", [SHARED]: "Gateway" })),
    usage(OLD, "old", named({ [OWN]: "Old box", [SHARED]: "Gateway" })),
    usage(testNodeId("nas"), "nas", named({ [SHARED]: "Shared gateway" })),
    usage(SELF_NODE, HUB, named({ [OWN]: "Ninfer 4090" })),
    usage(testNodeId("legacy"), "legacy", report()),
  ]

  expect(mergeProviderNames(read)).toEqual({ [OWN]: "Ninfer 4090", [SHARED]: "Gateway" })
})

test("on a tie between nodes, a provider takes the alphabetically first name", () => {
  const read = [usage(GPU, "gpu", report({ provider_names: { ninfer: "Zeta" } })), usage(OLD, "old", report({ provider_names: { ninfer: "Alpha" } }))]

  expect(mergeProviderNames(read)).toEqual({ ninfer: "Alpha" })
})

test.each([
  ["provider", "ninfer", "Ninfer 4090"],
  ["provider_account", "ninfer/work", "Ninfer 4090 · work"],
  ["provider_account", "groq/work", "groq/work"],
  ["provider_account", "ninfer/", `Ninfer 4090 · ${NO_ACCOUNT}`],
  ["provider_account", "groq/", `groq · ${NO_ACCOUNT}`],
  ["model", "ninfer/served", "ninfer/served"],
  ["model", "decisions:ninfer/decision-1", "ninfer (decision model) · decision-1"],
] as const)("a %s key %s reads as %s", (dimension, label, expected) => {
  expect(providerKeyLabel(label, dimension, { ninfer: "Ninfer 4090", "decisions:ninfer": "ninfer (decision model)" })).toBe(expected)
})
