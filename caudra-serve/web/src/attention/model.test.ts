import { expect, test } from "bun:test"
import { APP, summary as appSummary } from "@/apps/fixture"
import { issues, sessionIssues } from "@/attention/issues"
import type { LoginRisk, QuotaRisk } from "@/attention/quota"
import type { PaneState } from "@/events/stream"
import { SELF_NODE } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import { attentionIndex } from "#web/attention/model"

const remote = testNodeId("worker")
const risk: QuotaRisk = {
  key: "subscription", provider: "anthropic", providerName: "Anthropic", account: "work", node: null,
  machines: [{ node: SELF_NODE, account: "work" }, { node: remote, account: "work (hub)" }],
  machineLabel: "Hub", left: 8, spent: false, window: "Weekly", observedAt: null, resetsAt: null, stale: false,
}
const summary = { held: 2, commission: 0, commission_failed: 0, work_review: 0, budget: 0, approvals: [{ node: SELF_NODE, session: "a", block: "permission" }] }
const blocked = { session: "a", holder: "server", state: { blocked: "permission" }, more: 0 } as const

test("the sidebar counts issues rather than groups, pages, approvals or borrowers", () => {
  const sessions = sessionIssues({ statuses: { a: { ...blocked, subagents: [] }, b: { ...blocked, session: "b", node: remote, subagents: [] } },
    info: null, sessions: {}, known: {}, unseenSessions: {}, inboxSummary: summary })
  const { groups, marks, total } = attentionIndex(issues(sessions, summary, null, [risk, risk], []))
  expect(total).toBe(5)
  expect(groups.map(group => group.label)).toEqual(["2 sessions waiting", "2 messages held", "Anthropic · 8% left"])
  expect(marks.get("settings")?.total).toBe(4)
  expect(marks.get("manage")?.total).toBe(1)
  for (const path of ["messaging", "inbox"]) expect(marks.get(path)?.total).toBe(3)
  for (const path of ["nodes", "providers", "provider-accounts", `node:${remote}`, `node:${remote}:providers`, `pool:${remote}:anthropic`, `account:${remote}:anthropic:work (hub)`, "account:hub-page:anthropic:work"]) expect(marks.get(path)?.label).toBe("8% left")
  for (const path of ["push", "usage", "apps"]) expect(marks.has(path)).toBe(false)
})

test("a stalled provider waits for the user with who is stuck, and an ended stall leaves with it", () => {
  const stall = { provider: "OpenAI", cause: "spent", subagent: { id: "tsk_review", name: "Review auth" }, more: 0 } as const
  const rows = (state: PaneState) => sessionIssues({ statuses: { a: { ...blocked, subagents: [], stall, state } }, info: null, sessions: {}, known: {}, unseenSessions: {}, inboxSummary: null })
  expect(rows({ blocked: "provider" })).toMatchObject([{ kind: "session", id: "a", reason: "provider", priority: "waiting", stall }])
  expect(rows({ blocked: "permission" })[0]).not.toHaveProperty("stall")
  expect(rows("working")).toEqual([])
})

test("as held reviews clear, only quota paths remain until the final reset", () => {
  for (const held of [2, 1, 0]) {
    const index = attentionIndex(issues([], { ...summary, held, approvals: [] }, null, [risk], []))
    expect(index.total).toBe(held + 1)
    expect(index.marks.get("settings")?.total).toBe(held + 1)
    expect(index.marks.get("manage")?.total).toBe(1)
    expect(index.marks.get("inbox")?.total ?? 0).toBe(held)
    expect(index.marks.get("nodes")?.total).toBe(1)
  }
  expect(attentionIndex(issues([], null, [], [], []))).toEqual({ groups: [], marks: new Map(), total: 0 })
})

test("a failing app marks the apps and its own page, and nothing in the settings", () => {
  const { groups, marks } = attentionIndex(issues([], null, [appSummary({ health: "failing" })], [], []))
  expect(groups.map(({ priority, label }) => [priority, label])).toEqual([["failure", `${APP} needs attention`]])
  expect([...marks.keys()]).toEqual(["apps", `app:${APP}`])
})

test("a spent budget waits with the inbox's other reviews", () => {
  const { groups, marks } = attentionIndex(issues([], { ...summary, budget: 2, approvals: [] }, null, [], []))
  expect(groups.map(({ priority, label }) => [priority, label])).toEqual([["waiting", "2 spent budgets"], ["waiting", "2 messages held"]])
  expect(marks.get("inbox")).toMatchObject({ total: 4, priority: "waiting" })
})

test("an ended login needs fixing, one that ends soon is at risk, and both mark the machine's account", () => {
  const login = (account: string, ended: boolean): LoginRisk => ({ key: account, provider: "anthropic", providerName: "Anthropic", account, node: remote,
    machineLabel: "Worker", endsAt: ended ? 0 : Date.now() + 2.5 * 24 * 60 * 60_000, ended })
  const { groups, marks } = attentionIndex(issues([], null, null, [risk], [login("home", false), login("work", true)]))
  expect(groups.map(({ priority, label }) => [priority, label])).toEqual([
    ["failure", "Anthropic · Login ended"], ["risk", "Anthropic · 8% left"], ["risk", "Anthropic · Login ends in 2 d"],
  ])
  expect(marks.get(`account:${remote}:anthropic:work`)?.label).toBe("Login ended")
  expect(marks.get(`account:${remote}:anthropic:home`)?.label).toBe("Login ends in 2 d")
  expect(marks.get(`node:${remote}`)).toMatchObject({ total: 3, priority: "failure", label: "3 · Login ended" })
  expect(marks.get("account:hub-page:anthropic:home")).toBeUndefined()
  const own = attentionIndex(issues([], null, null, [], [{ ...login("home", true), node: SELF_NODE }]))
  expect(own.marks.get("account:hub-page:anthropic:home")?.label).toBe("Login ended")
})
