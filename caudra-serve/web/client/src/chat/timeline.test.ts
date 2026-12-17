import { expect, test } from "bun:test"
import type { SessionUpdate } from "@agentclientprotocol/sdk"
import { nestedScope } from "@/chat/child-calls"

import { emptySession, reduce } from "@/chat/reducer"
import { matchingRows, turnStops } from "@/chat/navigation"
import { deriveRows, promptMessageId, rowDeriver, rowIds, rowText, type DerivedRows } from "@/chat/timeline"
import type { ChatEvent, ChatSession, NoticeItem } from "@/chat/types"

const GROUPED = { collapsed: true, compact: false, write: false, row: true, live: null, label: "Reading" }
const GROUP_LIMIT = 50
const FIRST_BUCKET = 512

function says(update: SessionUpdate): ChatEvent {
  return { type: "update", update }
}

const prompt = (id: string, text = "Do it."): ChatEvent => says({ sessionUpdate: "user_message_chunk", messageId: id, content: { type: "text", text } })
const reply = (id: string, text: string): ChatEvent => says({ sessionUpdate: "agent_message_chunk", messageId: id, content: { type: "text", text } })
const thought = (id: string, text: string): ChatEvent => says({ sessionUpdate: "agent_thought_chunk", messageId: id, content: { type: "text", text } })

function call(id: string, card: Record<string, unknown> | null = GROUPED, toolName = "file_read"): ChatEvent {
  return says({ sessionUpdate: "tool_call", toolCallId: id, title: `${toolName} ${id}`, status: "in_progress", _meta: { caudra: { toolName, ...(card === null ? {} : { card }) } } })
}

const done = (id: string): ChatEvent => says({ sessionUpdate: "tool_call_update", toolCallId: id, status: "completed" })

function session(...events: ChatEvent[]): ChatSession {
  return reduce(emptySession("s", null), events)
}

const shape = (derived: DerivedRows) => derived.rows.map((row) => ("ids" in row ? [row.kind, row.ids] : [row.kind, row.id]))

const render = (id: string, output: Record<string, unknown>): ChatEvent => says({
  sessionUpdate: "tool_call_update", toolCallId: id, status: "completed", _meta: { caudra: { output } }
})
const visual = (digit: string, title: string | null = "Diagram") => ({
  SvgRender: { title, bytes: 1, media: { sha256: digit.repeat(64), bytes: 1 }, display: "inline", view_box: [0, 0, 40, 30] }
})

test("the last revision per format follows work, precedes the streaming reply, and stays in its turn", () => {
  const current = session(
    prompt("u1"), reply("a1", "Looking"), call("1"), render("1", visual("a")),
    call("2"), render("2", { HtmlRender: { title: "Diagram", bytes: 1, media: { sha256: "b".repeat(64), bytes: 1 }, display: "inline" } }),
    call("3"), render("3", visual("c")), call("4"), done("4")
  )
  const rows = rowDeriver()
  const before = rows(current)
  expect(before.map((row) => row.kind)).toEqual(["prompt", "reply", "work-group", "visual", "visual"])
  expect(before.at(-1)).toMatchObject({ footer: "u1", media: { kind: "svg", source: { sha256: "c".repeat(64) } } })
  const streaming = reduce(current, [reply("a2", "Here")])
  const during = rows(streaming)
  expect(during.at(-2)?.key).toBe(before.at(-1)?.key)
  expect(during.at(-1)).toMatchObject({ kind: "reply", footer: "u1" })
  expect(rows(reduce(streaming, [reply("a2", " it is.")]))).toBe(during)
  const later = reduce(streaming, [prompt("u2"), call("5"), render("5", visual("d"))])
  const replay = deriveRows(null, later).rows
  expect(replay.filter((row) => row.kind === "visual").map(({ media }) => media.render.media.sha256[0])).toEqual(["b", "c", "d"])
})

test("cancelling later work leaves the published card at turn end without a final reply", () => {
  const cancelled = session(prompt("u"), call("1"), render("1", visual("a")), call("2"),
    { type: "turn-ended", promptId: "u", stopReason: "cancelled", error: null })
  expect(deriveRows(null, cancelled).rows.at(-1)).toMatchObject({ kind: "visual", footer: "u" })
})

test("deferred render references retain nested scopes and separate untitled cards without reading the full output", () => {
  const output = { deferred: true, bytes: 500000, handle: "opaque", renders: [
    { path: [0, 1], output: visual("a", null) }, { path: [1], output: visual("b", null) }
  ] }
  const { rows } = deriveRows(null, session(prompt("u"), call("1"), render("1", output)))
  const [tool] = rowIds(rows[1])
  expect(rows.filter((row) => row.kind === "visual").map(({ id }) => id)).toEqual([nestedScope(nestedScope(tool, 0), 1), nestedScope(tool, 1)])
})

let noticeCount = 0
/** An observation, quiet unless `fields` give it a tone or decisions. */
function observed(title: string, fields: Record<string, unknown> = {}): ChatEvent {
  const eventId = `${title}-${noticeCount++}`
  const event = { type: "notice", kind: "injected", tone: "info", text: `${title}\nBody`, observation: true, ...fields } as const
  return { type: "structured", notification: { sessionId: "s", runId: 1, eventId, event } } as ChatEvent
}
const noticeKeys = (derived: DerivedRows): [string, number][] => derived.rows.map((row) => [row.kind, rowIds(row).length])

/** A finished turn and an open one, each a prompt, a reply, two grouped reads, and a reply. */
function twoTurns(): ChatSession {
  return session(
    prompt("u1"), reply("a1", "Looking."), call("r1"), call("r2"), reply("a2", "Found."),
    prompt("u2"), reply("a3", "Again."), call("r3"), call("r4"), reply("a4", "Still looking.")
  )
}

test("find counts matching rows in reading order, including the titles inside a group", () => {
  const shown = twoTurns()
  const { rows } = deriveRows(null, shown)
  expect(matchingRows(rows, shown.entities, "  LoOKING  ")).toEqual([1, 7])
  expect(matchingRows(rows, shown.entities, "file_read")).toEqual([2, 6])
  expect(matchingRows(rows, shown.entities, "   ")).toEqual([])
})

test("turn stops name each prompt and its list index", () => {
  expect(turnStops(deriveRows(null, twoTurns()).rows)).toEqual([{ index: 0, id: "user:u1" }, { index: 4, id: "user:u2" }])
})

test("rows keep the order their items arrived in, and calls that collapse share one row", () => {
  const derived = deriveRows(null, twoTurns())

  expect(shape(derived)).toEqual([
    ["prompt", "user:u1"], ["reply", "agent:a1"], ["work-group", ["tool:r1", "tool:r2"]], ["reply", "agent:a2"],
    ["prompt", "user:u2"], ["reply", "agent:a3"], ["work-group", ["tool:r3", "tool:r4"]], ["reply", "agent:a4"],
  ])
  expect(derived.rows.map((row) => row.turn)).toEqual([...Array(4).fill("turn:0"), ...Array(4).fill("turn:1")])
})

test("every kind of item gets a row of its kind, sized by kind", () => {
  const derived = deriveRows(null, session(
    prompt("u1"), thought("a1", "Hmm."), reply("a1", "Yes."), call("w1", { ...GROUPED, write: true }), call("s1", { ...GROUPED, collapsed: false, window: true }, "python_execution"), call("m1", null, "mcp"),
    { type: "notice", text: "Noted." },
    { type: "background-task", report: { sessionId: "s", taskId: "job", command: "build" } }
  ))

  expect(derived.rows.map((row) => [row.kind, row.size])).toEqual([
    ["prompt", "prompt:0"], ["thinking", "thinking"], ["reply", "reply:0"], ["tool", "tool:open"], ["tool", "tool:open"], ["tool", "tool"],
    ["notice", "notice"], ["task", "task"],
  ])
})

test("a run holding a shell window takes the open size its call would alone", () => {
  const windowed = { ...GROUPED, collapsed: false, family: "shell", window: true }
  const derived = deriveRows(null, session(prompt("u1"), call("r1"), call("s1", windowed, "shell"), reply("a1", "Ran."), call("r2")))

  expect(derived.rows.map((row) => [row.kind, row.size])).toEqual([["prompt", "prompt:0"], ["work-group", "tool:open"], ["reply", "reply:0"], ["work-group", "work-group"]])
})

test("text streaming into a message changes no row and not the list of rows", () => {
  const before = twoTurns()
  const first = deriveRows(null, before)
  const second = deriveRows(first, reduce(before, [reply("a4", " Nearly there.")]))

  expect(second.rows).toBe(first.rows)
  expect(second.turns.get("turn:1")!.rows).toBe(first.turns.get("turn:1")!.rows)
})

test("a call that settles inside a group changes no row", () => {
  const before = twoTurns()
  const first = deriveRows(null, before)

  expect(deriveRows(first, reduce(before, [done("r3")])).rows).toBe(first.rows)
})

test("a new row re-derives the open turn only, and every row that did not change is the same object", () => {
  const before = twoTurns()
  const first = deriveRows(null, before)
  const second = deriveRows(first, reduce(before, [call("w1", { ...GROUPED, write: true })]))

  expect(second.rows).not.toBe(first.rows)
  expect(second.rows).toHaveLength(first.rows.length + 1)
  expect(second.turns.get("turn:0")).toBe(first.turns.get("turn:0")!)
  expect(second.turns.get("turn:1")).not.toBe(first.turns.get("turn:1")!)
  expect(second.rows.slice(0, 7).map((row, index) => row === first.rows[index])).toEqual(Array(7).fill(true))
  expect(second.rows[7]).toMatchObject({ key: "agent:a4", footer: null })
  expect(second.rows[8]).toMatchObject({ kind: "tool", id: "tool:w1", footer: "u2" })
})

test("a turn's last row carries the prompt its footer is for, and a turn no prompt started carries none", () => {
  const derived = deriveRows(null, twoTurns())
  const unprompted = deriveRows(null, session(reply("a1", "Hello.")))

  expect(derived.rows.map((row) => row.footer)).toEqual([null, null, null, "u1", null, null, null, "u2"])
  expect(unprompted.rows.map((row) => row.footer)).toEqual([null])
  expect(promptMessageId("user:u1")).toBe("u1")
  expect(promptMessageId("agent:a1")).toBeNull()
})

test("a message that grows into the next size class is the only row replaced", () => {
  const before = twoTurns()
  const first = deriveRows(null, before)
  const second = deriveRows(first, reduce(before, [reply("a3", "x".repeat(FIRST_BUCKET))]))

  expect(second.rows[5]).toMatchObject({ key: "agent:a3", size: "reply:1" })
  expect(second.rows.map((row, index) => row === first.rows[index])).toEqual([true, true, true, true, true, false, true, true])
})

test("a call joins the group open when it arrived and never moves, and a group fills at its limit", () => {
  const before = session(prompt("u1"), call("r1"), reply("a1", "Between."), call("r2"))
  const first = deriveRows(null, before)
  const second = deriveRows(first, reduce(before, [call("r3")]))
  const many = deriveRows(null, session(prompt("u1"), ...Array.from({ length: GROUP_LIMIT + 1 }, (_, index) => call(`r${index}`))))

  expect(shape(first)).toEqual([["prompt", "user:u1"], ["work-group", ["tool:r1"]], ["reply", "agent:a1"], ["work-group", ["tool:r2"]]])
  expect(second.rows[1]).toBe(first.rows[1])
  expect(second.rows[3]).toMatchObject({ key: first.rows[3].key, ids: ["tool:r2", "tool:r3"] })
  expect(many.rows.map((row) => (row.kind === "work-group" ? row.ids.length : 0))).toEqual([0, GROUP_LIMIT, 1])
})

test("a rewound transcript drops the rows of the turns it lost and keeps the others", () => {
  const before = twoTurns()
  const first = deriveRows(null, before)
  const rewound = deriveRows(first, session(prompt("u1"), reply("a1", "Looking."), call("r1"), call("r2"), reply("a2", "Found.")))

  expect(rewound.rows).toHaveLength(4)
  expect([...rewound.turns.keys()]).toEqual(["turn:0"])
})

test("a deriver hands back the same rows for the same transcript and for one whose text alone changed", () => {
  const rows = rowDeriver()
  const before = twoTurns()
  const first = rows(before)

  expect(rows(before)).toBe(first)
  expect(rows({ ...before })).toBe(first)
  expect(rows(reduce(before, [reply("a4", " More.")]))).toBe(first)
  expect(rows(reduce(before, [prompt("u3")]))).not.toBe(first)
})

test("a search reads a row's text, and a group's calls", () => {
  const shown = twoTurns()
  const { rows } = deriveRows(null, shown)

  expect(rowText(rows[1], shown.entities)).toBe("Looking.")
  expect(rowText(rows[2], shown.entities)).toBe("Read 2 files · 2 running file_read r1 file_read r2")
})

test.each<[string, ChatEvent[], [string, number][]]>([
  ["a run of quiet observations stacks into one row", [prompt("u1"), observed("Environment"), observed("Favorites"), observed("Mode")], [["prompt", 1], ["notice-group", 3]]],
  ["one observation alone is a stack of one", [prompt("u1"), observed("Environment"), reply("a1", "Hi.")], [["prompt", 1], ["notice-group", 1], ["reply", 1]]],
  ["a toned observation stands alone and parts the run", [prompt("u1"), observed("Environment"), observed("Engaged", { tone: "autopilot" }), observed("Mode")], [["prompt", 1], ["notice-group", 1], ["notice", 1], ["notice-group", 1]]],
  ["a plain notice parts the run", [prompt("u1"), observed("Environment"), { type: "notice", text: "Noted." }, observed("Mode")], [["prompt", 1], ["notice-group", 1], ["notice", 1], ["notice-group", 1]]],
  ["calls and observations each stack apart", [prompt("u1"), call("r1"), call("r2"), observed("Memory"), observed("Mode"), call("r3")], [["prompt", 1], ["work-group", 2], ["notice-group", 2], ["work-group", 1]]],
  ["a stack never crosses a turn", [prompt("u1"), observed("Environment"), prompt("u2"), observed("Mode")], [["prompt", 1], ["notice-group", 1], ["prompt", 1], ["notice-group", 1]]],
])("%s", (_name, events, rows) => {
  expect(noticeKeys(deriveRows(null, session(...events)))).toEqual(rows)
})

test("a stack keeps its key while a second observation joins it, and a search reads every notice in it", () => {
  const before = session(prompt("u1"), observed("Environment"))
  const first = deriveRows(null, before)
  const after = reduce(before, [observed("Mode")])
  const second = deriveRows(first, after)

  expect(second.rows[1].key).toBe(first.rows[1].key)
  expect(rowIds(second.rows[1]).map((id) => (after.entities[id] as NoticeItem).text)).toEqual(["Environment\nBody", "Mode\nBody"])
  expect(rowText(second.rows[1], after.entities)).toBe("Environment\nBody Mode\nBody")
})

test("a child's own call takes a row of its own conversation", () => {
  const own = session(prompt("u1"), says({ sessionUpdate: "tool_call", toolCallId: "r1", title: "Child: r1", status: "completed", _meta: { caudra: { toolName: "file_read", subagentId: "child", card: GROUPED } } }))

  expect(shape(deriveRows(null, own))).toEqual([["prompt", "user:u1"], ["work-group", ["tool:r1"]]])
})
