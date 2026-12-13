import { expect, test } from "bun:test"

import { testNodeId } from "@/test/ids"
import { addSteps, startOf } from "@/usage/calendar"
import { loadKey, pickFilter, rangeStart, shownMeasure, shownPayer, usageParams, validateUsageSearch, type UsageSearch } from "@/usage/query"

const GPU = testNodeId("gpu")
const BERLIN = "Europe/Berlin"
const HOUR = 3600
const REPO = "/home/me/repo"
const LINKED = "/worktrees/feature"
/** Wednesday 2026-03-25 15:30 UTC, the week Berlin moves its clocks forward. */
const NOW = Date.UTC(2026, 2, 25, 15, 30) / 1000

test.each<[string, UsageSearch]>([
  ["the defaults", {}],
  ["the speed view", { view: "speed" }],
  ["every field", { view: "efficiency", range: "7d", measure: "tokens", payer: "covered", split: "node", scale: "share", provider: "anthropic", provider_account: "anthropic/work", model: "anthropic/opus", project: "/home/me/repo", purpose: "chat", node: [GPU], session: "ses_1", sessionNode: GPU }],
])("a search with %s reads back as written", (_, search) => {
  expect(validateUsageSearch(JSON.parse(JSON.stringify(search)))).toEqual(search)
})

test("an unreadable field reads as left out, and the rest stays", () => {
  expect(validateUsageSearch({ view: "quality", range: "1y", measure: "cost", node: ["not-a-node"], project: "" })).toEqual({ measure: "cost" })
})

test("what the page only shows differently does not read again", () => {
  expect(loadKey({ view: "efficiency", measure: "tokens", payer: "covered", scale: "share", session: "ses_1" })).toBe(loadKey({}))
  expect(loadKey({ split: "node" })).not.toBe(loadKey({ split: "provider" }))
  expect(loadKey({ project: "/a" })).not.toBe(loadKey({}))
  expect(loadKey({ project: REPO, worktree: LINKED })).not.toBe(loadKey({ project: REPO }))
})

test.each([
  ["24h", NOW - 23 * HOUR - 30 * 60, "hour"],
  ["7d", Date.UTC(2026, 2, 18, 23) / 1000, "day"],
  ["12m", Date.UTC(2025, 2, 23, 23) / 1000, "week"],
] as const)("%s starts on a whole step in the browser's zone", (range, from, step) => {
  const params = usageParams({ range }, NOW * 1000, BERLIN)

  expect([params.from, params.step]).toEqual([from, step])
})

test("all time reads from the first bucket by month", () => {
  const params = usageParams({ range: "all" }, NOW * 1000, BERLIN)

  expect([params.from, params.to, params.step]).toEqual([null, NOW, "month"])
  expect(rangeStart("all", NOW, BERLIN)).toBeNull()
})

test("days across the clock change are 23 hours long and still start at midnight", () => {
  const saturday = startOf("day", Date.UTC(2026, 2, 28, 12) / 1000, BERLIN)
  const sunday = addSteps("day", saturday, 1, BERLIN)
  const monday = addSteps("day", sunday, 1, BERLIN)

  expect(saturday).toBe(Date.UTC(2026, 2, 27, 23) / 1000)
  expect(monday - sunday).toBe(23 * HOUR)
  expect(monday).toBe(Date.UTC(2026, 2, 29, 22) / 1000)
})

test("weeks start on Monday and months on the first", () => {
  expect(startOf("week", NOW, BERLIN)).toBe(Date.UTC(2026, 2, 22, 23) / 1000)
  expect(startOf("month", NOW, BERLIN)).toBe(Date.UTC(2026, 1, 28, 23) / 1000)
  expect(addSteps("month", startOf("month", NOW, BERLIN), 1, BERLIN)).toBe(Date.UTC(2026, 2, 31, 22) / 1000)
})

test("Cost shows billed spend unless the range holds only covered spend, and a chosen payer wins", () => {
  expect(shownPayer({}, null)).toBe("billed")
  expect(shownPayer({}, { cost: 0, subscription_cost: 3 })).toBe("covered")
  expect(shownPayer({}, { cost: 1, subscription_cost: 3 })).toBe("billed")
  expect(shownPayer({ payer: "billed" }, { cost: 0, subscription_cost: 3 })).toBe("billed")
})

test("a split by token type charts tokens", () => {
  expect(shownMeasure({ split: "token_type", measure: "cost" })).toBe("tokens")
  expect(shownMeasure({ split: "model" })).toBe("cost")
})

test("worktree drill-downs in an address require a project", () => {
  const search = { worktree: LINKED, split: "worktree", tab: "worktree" } as const
  expect(validateUsageSearch(search)).toEqual({})
  const scoped = validateUsageSearch({ ...search, project: REPO })
  expect(scoped).toEqual({ ...search, project: REPO })
  expect(usageParams(scoped, NOW, BERLIN)).toMatchObject({ split: "worktree", filters: { project: REPO, worktree: LINKED } })
})

test.each<[string, Parameters<typeof pickFilter>, Partial<UsageSearch> | null]>([
  ["a project on the server page filters by its node too", ["project", { label: REPO, node: GPU }, true], { project: REPO, worktree: undefined, node: [GPU] }],
  ["a project on a node's page filters by the path alone", ["project", { label: REPO, node: GPU }, false], { project: REPO, worktree: undefined }],
  ["a worktree pick sets its project and node", ["worktree", { label: LINKED, project: REPO, node: GPU }, true], { project: REPO, worktree: LINKED, node: [GPU] }],
  ["a worktree on a node page needs no node filter", ["worktree", { label: LINKED, project: REPO, node: GPU }, false], { project: REPO, worktree: LINKED }],
  ["a model filters by its label", ["model", { label: "opus", node: null }, true], { model: "opus" }],
  ["a node filters by itself", ["node", { label: "gpu", node: GPU }, true], { node: [GPU] }],
  ["a node on a node's page filters by nothing", ["node", { label: "gpu", node: GPU }, false], null],
  ["a token type filters by nothing", ["token_type", { label: "input", node: null }, true], null],
  ["a key with no label filters by nothing", ["provider_account", { label: "", node: null }, true], null],
  ["a provider's usage with no account recorded filters by nothing", ["provider_account", { label: "anthropic/", node: null }, true], null],
  ["a provider account filters by its label", ["provider_account", { label: "anthropic/work", node: null }, true], { provider_account: "anthropic/work" }],
])("%s", (_, args, filter) => {
  expect(pickFilter(...args)).toEqual(filter)
})
