import { expect, test } from "bun:test"

import { emptySession, reduce } from "@/chat/reducer"
import { loadedHistory, prependPage } from "@/chat/history"
import type { ChatSession } from "@/chat/types"
import { byteLength } from "@/composer/draft"
import type { ListedSession } from "@/sessions/api"
import { readSnapshot, SNAPSHOT_TRANSCRIPTS, takeSnapshot, type SnapshotSource } from "@/sessions/snapshot"

const DIR = "/proj"
const SAVED_AT = 1_700_000_000_000
const SAID = "Explain the build"
const REPLIED = "It compiles the web bundle first."

function row(id: string): ListedSession {
  return { id, cwd: DIR, title: null, name: id }
}

function shown(id: string, reply = REPLIED): ChatSession {
  return reduce({ ...emptySession(id, DIR), readiness: "ready", turn: { promptId: "p" } }, [
    { type: "update", update: { sessionUpdate: "user_message_chunk", content: { type: "text", text: SAID }, messageId: `m-${id}` } },
    { type: "update", update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: reply } } },
  ])
}

function source(sessions: ChatSession[], change: Partial<SnapshotSource> = {}): SnapshotSource {
  return { listed: sessions.map((session) => row(session.id)), sessions: Object.fromEntries(sessions.map((session) => [session.id, session])), activeSessionId: null, ...change }
}

test("a saved copy reads back as the list and transcripts it saved, loading and idle", () => {
  const session = shown("s1")
  const { text } = takeSnapshot(source([session]), null, SAVED_AT)
  const copy = readSnapshot(text)!

  expect(copy.savedAt).toBe(SAVED_AT)
  expect(copy.listed).toEqual([row("s1")])
  expect(copy.transcripts).toEqual([{ ...session, readiness: "loading", turn: null }])
})

test("the saved tail excludes prepended pages but keeps live messages", () => {
  const tail = shown("s1")
  const transcript = { start: 50, end: 52, total: 52, prevCursor: 50, snapshotId: "v1" }
  const history = loadedHistory({ caudra: { transcript, features: ["session/transcript"] } })!
  const paged = prependPage(tail, history, {
    ...transcript, start: 0, end: 50, prevCursor: null, snapshotChanged: false,
    updates: [{ sessionUpdate: "user_message_chunk", messageId: "archived", content: { type: "text", text: SAID } }],
  })
  const live = reduce(paged, [{ type: "update", update: { sessionUpdate: "agent_message_chunk", messageId: "live", content: { type: "text", text: REPLIED } } }])
  const { text } = takeSnapshot(source([live]), null, SAVED_AT)
  expect(text).not.toContain("archived")
  const [saved] = readSnapshot(text)!.transcripts
  expect(saved.history).toBeUndefined()
  expect(saved.turns.order).toEqual(tail.turns.order)
  expect(saved.entities).toEqual({ ...tail.entities, "agent:live": live.entities["agent:live"] })
})

test("the copy keeps the shown session first and at most its share of transcripts", () => {
  const sessions = Array.from({ length: SNAPSHOT_TRANSCRIPTS + 2 }, (_, index) => shown(`s${index}`))
  const last = sessions.at(-1)!.id
  const { snapshot } = takeSnapshot(source(sessions, { activeSessionId: last }), null, SAVED_AT)

  expect(snapshot.transcripts).toHaveLength(SNAPSHOT_TRANSCRIPTS)
  expect(snapshot.transcripts[0]!.id).toBe(last)
})

test("a transcript past the budget is left out whole, and the copy stays within it", () => {
  const small = shown("small")
  const large = shown("large", "x".repeat(4096))
  const budget = byteLength(takeSnapshot(source([small]), null, SAVED_AT).text) + 1024
  const { snapshot, text } = takeSnapshot(source([large, small]), null, SAVED_AT, budget)

  expect(snapshot.transcripts.map((session) => session.id)).toEqual(["small"])
  expect(byteLength(text)).toBeLessThanOrEqual(budget)
  expect(readSnapshot(text)!.transcripts.map((session) => session.id)).toEqual(["small"])
})

test("a session that is not showing its current state keeps the copy saved before", () => {
  const before = takeSnapshot(source([shown("s1")]), null, SAVED_AT).snapshot
  const loading = { ...emptySession("s1", DIR), readiness: "loading" as const }
  const { snapshot } = takeSnapshot({ listed: null, sessions: { s1: loading }, activeSessionId: "s1" }, before, SAVED_AT + 1)

  expect(snapshot.listed).toEqual(before.listed)
  expect(snapshot.transcripts).toEqual(before.transcripts)
})

test.each([
  ["nothing", null],
  ["text that is not JSON", "{"],
  ["another version", JSON.stringify({ version: 99, savedAt: 1, listed: [], transcripts: [] })],
])("a file holding %s gives no copy", (_, text) => {
  expect(readSnapshot(text)).toBeNull()
})
