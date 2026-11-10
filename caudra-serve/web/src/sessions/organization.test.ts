import { expect, test } from "bun:test"

import { emptySession } from "@/chat/reducer"
import { PLACE_SEPARATOR, placeLabel } from "@/projects/api"
import { listedSession, type ListedSession } from "@/sessions/api"
import {
  age,
  attention,
  JUST_NOW,
  pinOrder,
  rollUp,
  section,
  type Attention,
  type Section,
} from "@/sessions/organization"
import type { SessionStatus } from "@/events/stream"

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

test("approval wins over working, failure and unseen completion, and an unfinished plan asks for nothing", () => {
  const session = {
    ...emptySession(ROW.id, ROW.cwd),
    failure: "failed",
    plan: [{ content: "Review", priority: "high" as const, status: "pending" as const }],
  }
  expect(attention(status({ blocked: "permission" }), session, true)).toBe("approval")
  expect(attention(status("working"), session, true)).toBe("working")
  expect(attention(status("idle"), session, true)).toBe("failed")
  expect(attention(status("idle"), { ...session, failure: null }, true)).toBe("unseen")
  expect(attention(status("idle"), { ...session, failure: null }, false)).toBeNull()
})

test("a holder that went offline says nothing of what its session does", () => {
  expect(attention({ ...status({ blocked: "permission" }), offline: true })).toBeNull()
})

test.each<[Partial<ListedSession>, Attention | null, Section]>([
  [{ pinned: true }, "approval", "needs"],
  [{ pinned: true }, "input", "needs"],
  [{ pinned: true }, "failed", "needs"],
  [{ pinned: true }, "working", "pinned"],
  [{ pinned: true }, "unseen", "pinned"],
  [{}, "working", "working"],
  [{}, "unseen", "recent"],
  [{}, null, "recent"],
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

test("a session is placed by the longest root that holds it, not a shared path prefix", () => {
  const projects = [
    {
      id: "app",
      name: "App",
      root: "/work/app",
      sessions: [],
      worktrees: [
        { id: "main", root: "/work/app", branch: "main", main: true, sessions: [] },
        { id: "linked", root: "/work/app/linked", branch: "feature", main: false, sessions: [] },
        { id: "detached", root: "/work/detached", branch: null, main: false, sessions: [] },
      ],
    },
    { id: "notes", name: "Notes", root: "/work/notes", sessions: [], worktrees: null },
  ]
  expect(
    ["/work/app", "/work/app/linked/src", "/work/detached", "/work/notes/a", "/work/apple"].map((cwd) =>
      placeLabel(cwd, projects)
    )
  ).toEqual([
    `App${PLACE_SEPARATOR}main`,
    `App${PLACE_SEPARATOR}feature`,
    `App${PLACE_SEPARATOR}detached`,
    "Notes",
    "apple",
  ])
})

const NOW = Date.parse("2026-11-10T12:00:00Z")
test.each([
  ["2026-11-10T11:59:30Z", JUST_NOW],
  ["2026-11-10T11:55:00Z", "5m"],
  ["2026-11-10T09:00:00Z", "3h"],
  ["2026-11-08T12:00:00Z", "2d"],
  ["2026-10-20T12:00:00Z", "3w"],
  ["2024-11-10T12:00:00Z", "2y"],
  ["not a time", null],
])("a session updated at %s is aged %p", (updatedAt, expected) => {
  expect(age(updatedAt, NOW)).toBe(expected)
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

test.each<[(Attention | null)[], Attention | null]>([
  [["working", "unseen", "failed", "input", "approval"], "approval"],
  [["working", "unseen", "failed", "input"], "input"],
  [["working", "unseen", "failed"], "failed"],
  [["working", null, "unseen"], "unseen"],
  [[null, "working"], "working"],
  [[null], null],
  [[], null],
])("many sessions %j roll up to %s", (pills, expected) => {
  expect(rollUp(pills)).toBe(expected)
})
