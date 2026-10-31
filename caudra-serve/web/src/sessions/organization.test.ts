import { expect, test } from "bun:test"

import { emptySession } from "@/chat/reducer"
import { listedSession, type ListedSession } from "@/sessions/api"
import {
  attention,
  pinOrder,
  recentGroups,
  section,
  type Attention,
  type Section,
} from "@/sessions/organization"
import type { SessionStatus } from "@/status/stream"

const ROW: ListedSession = { id: "session", cwd: "/work/app", title: "Title", name: "Prompt" }
const status = (state: SessionStatus["state"]): SessionStatus => ({
  session: ROW.id,
  state,
  holder: "server",
  subagents: [],
  more: 0,
})

test.each([
  [{ blocked: "permission" }, "approval"],
  [{ blocked: "question" }, "input"],
  ["working", "working"],
  ["error", "failed"],
  ["idle", "unseen"],
] as const)("attention priority for %j", (state, expected) => {
  expect(attention(status(state), undefined, true)).toBe(expected)
})

test("approval wins over working, failure, a plan and unseen completion", () => {
  const session = {
    ...emptySession(ROW.id, ROW.cwd),
    failure: "failed",
    plan: [{ content: "Review", priority: "high" as const, status: "pending" as const }],
  }
  expect(attention(status({ blocked: "permission" }), session, true)).toBe("approval")
  expect(attention(status("working"), session, true)).toBe("working")
  expect(attention(status("idle"), session, true)).toBe("failed")
  expect(attention(status("idle"), { ...session, failure: null }, true)).toBe("plan")
  expect(attention(status("idle"), undefined, false)).toBeNull()
})

test.each<[Partial<ListedSession>, Attention | null, Section]>([
  [{ pinned: true }, "approval", "needs"],
  [{ pinned: true }, "input", "needs"],
  [{ pinned: true }, "working", "working"],
  [{ pinned: true }, null, "pinned"],
  [{}, "failed", "recent"],
  [{ archivedAt: 123, pinned: true }, "working", "archived"],
])("each session has one attention section", (fields, pill, expected) => {
  expect(section({ ...ROW, ...fields }, pill)).toBe(expected)
})

test("pins sort by persisted order without mutating input", () => {
  const rows = [
    { ...ROW, id: "last", pinOrder: 9 },
    { ...ROW, id: "first", pinOrder: -2 },
    { ...ROW, id: "unset", pinOrder: null },
  ]
  expect([...rows].sort(pinOrder).map((row) => row.id)).toEqual(["first", "last", "unset"])
  expect(rows[0]?.id).toBe("last")
})

test("recent groups use the longest worktree root, not a shared path prefix", () => {
  const groups = recentGroups(
    [
      ROW,
      { ...ROW, id: "linked", cwd: "/work/app/linked/src" },
      { ...ROW, id: "else", cwd: "/work/apple" },
    ],
    [
      {
        id: "app",
        name: "App",
        root: "/work/app",
        sessions: [],
        worktrees: [
          { id: "linked", root: "/work/app/linked", branch: "feature", main: false, sessions: [] },
        ],
      },
    ]
  )
  expect(groups.map((group) => [group.label, group.rows.map((row) => row.id)])).toEqual([
    ["App", [ROW.id]],
    ["App / feature", ["linked"]],
    ["apple", ["else"]],
  ])
})

test("ACP arrangements accept the discovery contract and tolerate old servers", () => {
  const base = { sessionId: ROW.id, cwd: ROW.cwd }
  expect(
    listedSession({
      ...base,
      _meta: { caudra: { pinned: true, pinOrder: -2, archivedAt: "2026-01-01T00:00:00Z" } },
    })
  ).toMatchObject({ pinned: true, pinOrder: -2, archivedAt: 1767225600 })
  expect(section(listedSession(base), null)).toBe("recent")
  expect(
    listedSession({
      ...base,
      _meta: { caudra: { pinned: true, pinOrder: "bad", archivedAt: "bad" } },
    })
  ).toMatchObject({ pinned: true, pinOrder: null, archivedAt: null })
})
