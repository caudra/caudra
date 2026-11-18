import { expect, test } from "bun:test"

import { nodeIdSchema } from "@/lib/node"
import type { ListedSession } from "@/sessions/api"
import { appShortcuts, NEW_SESSION_SHORTCUT, recentSessions } from "./shortcuts"

const LINKED = nodeIdSchema.parse("L".repeat(43))
const SERVER = "server-a"

function listed(id: string, updatedAt?: string, extra: Partial<ListedSession> = {}): ListedSession {
  return { id, cwd: "/work/app", title: null, name: `Session ${id}`, ...(updatedAt === undefined ? {} : { updatedAt }), ...extra }
}

const OLD = listed("old", "2026-01-01T00:00:00Z")
const NEWEST = listed("newest", "2026-03-01T00:00:00Z", { title: "Fix\nthe   build" })
const MIDDLE = listed("middle", "2026-02-01T00:00:00Z", { node: LINKED })
const UNDATED = listed("undated")
const LATER = listed("later", "2026-02-15T00:00:00Z")

test("recent sessions come latest first, those with no date last", () => {
  expect(recentSessions([UNDATED, OLD, NEWEST, MIDDLE], 4).map(({ id }) => id)).toEqual(["newest", "middle", "old", "undated"])
})

test("the launcher offers New session, then the three latest sessions, as links that name their server", () => {
  expect(appShortcuts({ id: SERVER, listed: [OLD, NEWEST, MIDDLE, LATER, UNDATED] }, "caudra-debug")).toEqual([
    { id: NEW_SESSION_SHORTCUT, label: "New session", url: "caudra-debug://new" },
    { id: "session:newest", label: "Fix the build", url: `caudra-debug://n/self/s/newest?server=${SERVER}` },
    { id: "session:later", label: "Session later", url: `caudra-debug://n/self/s/later?server=${SERVER}` },
    { id: "session:middle", label: "Session middle", url: `caudra-debug://n/${LINKED}/s/middle?server=${SERVER}` },
  ])
})

test.each([
  ["no server is shown", null],
  ["the server shown lists no sessions yet", { id: SERVER, listed: null }],
])("when %s the launcher offers New session alone", (_, shown) => {
  expect(appShortcuts(shown, "caudra").map(({ id }) => id)).toEqual([NEW_SESSION_SHORTCUT])
})
