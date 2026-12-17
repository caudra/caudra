import { expect, test } from "bun:test"
import { issues, sessionIssues } from "@/attention/issues"
import type { QuotaRisk } from "@/attention/quota"
import { SELF_NODE } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import { attentionIndex } from "#web/attention/model"

const remote = testNodeId("worker")
const risk: QuotaRisk = {
  key: "subscription", provider: "anthropic", providerName: "Anthropic", account: "work", node: null,
  machines: [{ node: SELF_NODE, account: "work" }, { node: remote, account: "work (hub)" }],
  machineLabel: "Hub", left: 8, spent: false, window: "Weekly", observedAt: null, resetsAt: null, stale: false,
}
const summary = { held: 2, commission: 0, commission_failed: 0, work_review: 0, approvals: [{ node: SELF_NODE, session: "a", block: "permission" }] }
const blocked = { session: "a", holder: "server", state: { blocked: "permission" }, more: 0 } as const

test("the sidebar counts issues rather than groups, pages, approvals or borrowers", () => {
  const sessions = sessionIssues({ statuses: { a: { ...blocked, subagents: [] }, b: { ...blocked, session: "b", node: remote, subagents: [] } },
    info: null, sessions: {}, known: {}, unseenSessions: {}, inboxSummary: summary })
  const { groups, marks, total } = attentionIndex(issues(sessions, summary, null, [risk, risk]))
  expect(total).toBe(5)
  expect(groups.map(group => group.label)).toEqual(["2 sessions waiting", "2 messages held", "Anthropic · 8% left"])
  for (const path of ["settings", "manage"]) expect(marks.get(path)?.total).toBe(4)
  for (const path of ["messaging", "inbox"]) expect(marks.get(path)?.total).toBe(3)
  for (const path of ["nodes", "providers", "provider-accounts", `node:${remote}`, `node:${remote}:providers`, `pool:${remote}:anthropic`, `account:${remote}:anthropic:work (hub)`, "account:hub-page:anthropic:work"]) expect(marks.get(path)?.label).toBe("8% left")
  for (const path of ["push", "usage", "apps"]) expect(marks.has(path)).toBe(false)
})

test("as held reviews clear, only quota paths remain until the final reset", () => {
  for (const held of [2, 1, 0]) {
    const index = attentionIndex(issues([], { ...summary, held, approvals: [] }, null, [risk]))
    expect(index.total).toBe(held + 1)
    expect(index.marks.get("manage")?.total).toBe(held + 1)
    expect(index.marks.get("inbox")?.total ?? 0).toBe(held)
    expect(index.marks.get("nodes")?.total).toBe(1)
  }
  expect(attentionIndex(issues([], null, [], []))).toEqual({ groups: [], marks: new Map(), total: 0 })
})
