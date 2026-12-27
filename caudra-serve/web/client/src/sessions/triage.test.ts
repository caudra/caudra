import { describe, expect, test } from "bun:test"

import type { ListedSession } from "@/sessions/api"
import { organize, type Attention } from "@/sessions/organization"
import type { Looked } from "@/sessions/seen"
import { finishedSinceLooked, groupRows, nextBlocked, triage, waitingSince, type Triage } from "@/sessions/triage"

const BASE = Date.UTC(2026, 10, 19, 9)
const MINUTE = 60_000
const DUPLICATE_TITLE = "Fix the flaky test"
const PROJECT_A = "/work/a"
const PROJECT_B = "/work/b"

function row(id: string, minutes: number, extra: Partial<ListedSession> = {}): ListedSession {
  return { id, cwd: PROJECT_A, title: id, name: id, updatedAt: new Date(BASE + minutes * MINUTE).toISOString(), ...extra }
}

function sorted(rows: ListedSession[], pills: Record<string, Attention | null>, looked: Looked | null, heard: Record<string, number> = {}): Triage {
  const pill = (id: string) => pills[id] ?? null
  return triage(organize(rows, pill), pill, looked, (each) => waitingSince(each, heard[each.id]))
}

const ids = (rows: ListedSession[]) => rows.map((each) => each.id)

describe("triage", () => {
  test("lists what waits on a decision before what failed, each the longest waiting first", () => {
    const rows = [row("failed-old", 1), row("approval-new", 30), row("input-old", 2), row("approval-old", 5)]
    const pills: Record<string, Attention> = { "failed-old": "failed", "approval-new": "approval", "input-old": "input", "approval-old": "approval" }

    expect(ids(sorted(rows, pills, null).needs)).toEqual(["approval-old", "approval-new", "input-old", "failed-old"])
  })

  test("a stalled provider waits after decisions and before failures", () => {
    const rows = [row("failed", 1), row("provider", 5), row("plan", 9)]
    const pills: Record<string, Attention> = { failed: "failed", provider: "provider", plan: "plan" }

    expect(ids(sorted(rows, pills, null).needs)).toEqual(["plan", "provider", "failed"])
  })

  test("a secret waits as long as an answer does, after approvals and before plans", () => {
    const rows = [row("plan-old", 1), row("secret-new", 20), row("input-mid", 10), row("approval-new", 30)]
    const pills: Record<string, Attention> = { "plan-old": "plan", "secret-new": "secret", "input-mid": "input", "approval-new": "approval" }

    expect(ids(sorted(rows, pills, null).needs)).toEqual(["approval-new", "input-mid", "secret-new", "plan-old"])
  })

  test("a wait heard live counts from when it was heard, one heard on connecting from the session's last change", () => {
    const blocked = row("blocked", 10)

    expect(waitingSince(blocked, BASE + 20 * MINUTE)).toBe(BASE + 10 * MINUTE)
    expect(waitingSince(row("saved-later", 30), BASE + 20 * MINUTE)).toBe(BASE + 20 * MINUTE)
    expect(waitingSince({ ...blocked, updatedAt: undefined }, undefined)).toBeNull()
  })

  test("what finished since anyone looked lists the latest change first, and a pinned session that works is working", () => {
    const rows = [row("old", 1), row("new", 9), row("pinned", 5, { pinned: true, pinOrder: 0, archivedAt: null })]
    const looked: Looked = { since: BASE, at: {} }

    const listed = sorted(rows, { pinned: "working" }, looked)

    expect(ids(listed.finished)).toEqual(["new", "old"])
    expect(ids(listed.working)).toEqual(["pinned"])
  })

  test("a session this page saw finish unseen lists as finished without the server's looks", () => {
    const listed = sorted([row("done", 3), row("seen", 4)], { done: "unseen" }, null)

    expect(ids(listed.finished)).toEqual(["done"])
    expect(ids(listed.all)).toEqual(["done", "seen"])
  })

  test("ten sessions at once each list under the one filter that fits, and all ten under All", () => {
    const pills: Record<string, Attention | null> = {
      s0: "approval", s1: "input", s2: "failed", s3: "working", s4: "working", s5: "working", s6: null, s7: null, s8: "plan", s9: null,
    }
    const rows = Object.keys(pills).map((id, index) => row(id, index))
    const looked: Looked = { since: BASE, at: { s9: BASE + 60 * MINUTE } }

    const listed = sorted(rows, pills, looked)

    expect(ids(listed.needs).toSorted()).toEqual(["s0", "s1", "s2", "s8"])
    expect(ids(listed.working).toSorted()).toEqual(["s3", "s4", "s5"])
    expect(ids(listed.finished)).toEqual(["s7", "s6"])
    expect(listed.all).toHaveLength(rows.length)
    expect(new Set(ids(listed.all)).size).toBe(rows.length)
  })

  test("sessions that share a title stay apart, and the next one offered is another session, not another title", () => {
    const first = row("first", 1, { title: DUPLICATE_TITLE })
    const second = row("second", 2, { title: DUPLICATE_TITLE })

    const listed = sorted([first, second], { first: "approval", second: "approval" }, null)

    expect(ids(listed.needs)).toEqual(["first", "second"])
    expect(nextBlocked(listed.needs, first.id)).toEqual(second)
    expect(nextBlocked(listed.needs, second.id)).toEqual(first)
    expect(nextBlocked([first], first.id)).toBeNull()
  })

  test("a session that blocked while no alert arrived still needs the user, from its live status alone", () => {
    const missed = row("missed", 3)

    const listed = sorted([missed, row("quiet", 4)], { missed: "approval" }, { since: BASE, at: { quiet: BASE + 10 * MINUTE } })

    expect(ids(listed.needs)).toEqual(["missed"])
    expect(listed.finished).toEqual([])
  })

  test("an ask answered on the desktop leaves Needs you, and the next session offered moves on", () => {
    const rows = [row("answered", 1), row("waiting", 2)]
    const before = sorted(rows, { answered: "approval", waiting: "input" }, null)

    const after = sorted(rows, { answered: "working", waiting: "input" }, null)

    expect(nextBlocked(before.needs, "elsewhere")?.id).toBe("answered")
    expect(ids(after.needs)).toEqual(["waiting"])
    expect(ids(after.working)).toEqual(["answered"])
    expect(nextBlocked(after.needs, "answered")?.id).toBe("waiting")
  })
})

describe("seen markers", () => {
  const changed = row("changed", 10)

  test.each([
    ["looked before the change", { since: BASE, at: { changed: BASE + 5 * MINUTE } }, true],
    ["looked after the change", { since: BASE, at: { changed: BASE + 15 * MINUTE } }, false],
    ["never looked, changed since sign-in", { since: BASE, at: {} }, true],
    ["never looked, changed before sign-in", { since: BASE + 20 * MINUTE, at: {} }, false],
  ] as const)("%s", (_, looked, expected) => {
    expect(finishedSinceLooked(changed, null, looked)).toBe(expected)
  })

  test("without the server's looks, the page's own unseen mark decides", () => {
    expect(finishedSinceLooked(changed, "unseen", null)).toBe(true)
    expect(finishedSinceLooked(changed, null, null)).toBe(false)
  })

  test("what waits, works, or was archived never counts as finished", () => {
    const looked: Looked = { since: BASE, at: {} }

    expect(finishedSinceLooked(changed, "approval", looked)).toBe(false)
    expect(finishedSinceLooked(changed, "working", looked)).toBe(false)
    expect(finishedSinceLooked({ ...changed, archivedAt: BASE / 1000 }, null, looked)).toBe(false)
  })
})

describe("grouping", () => {
  test("groups keep the order of their first row, and each keeps the rows' order", () => {
    const rows = [row("a1", 3), row("b1", 2, { cwd: PROJECT_B }), row("a2", 1)]

    const groups = groupRows(rows, "project", (each) => ({ key: each.cwd, label: each.cwd }))

    expect(groups.map((group) => [group.label, ids(group.rows)])).toEqual([
      [PROJECT_A, ["a1", "a2"]],
      [PROJECT_B, ["b1"]],
    ])
    expect(groupRows(rows, "none", () => ({ key: "", label: "" }))).toHaveLength(1)
    expect(groupRows([], "none", () => ({ key: "", label: "" }))).toEqual([])
  })
})
