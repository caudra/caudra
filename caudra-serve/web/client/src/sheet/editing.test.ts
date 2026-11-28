import { describe, expect, test } from "bun:test"
import { parser as javascript } from "@lezer/javascript"

import type { CodeCall } from "@/acp/structured"
import { emptySession, reduce } from "@/chat/reducer"
import type { ChatEvent, ChatSession } from "@/chat/types"
import { nodeIdSchema } from "@/lib/node"
import { agentEditing, type SheetFile } from "./editing"

const parser = javascript.configure({ dialect: "ts" })
const SESSION = "s"
const OTHER_SESSION = "other"
const CWD = "/project"
const BOOK = "books/budget.xlsx"
const FILE: SheetFile = { path: `${CWD}/${BOOK}` }
const COPY = `${CWD}/books/budget.edited.xlsx`
const PROMPT = "p"
const CALL = "code"
const BATCH = "batch"
const HASH = "a".repeat(64)
const OTHER_NODE = nodeIdSchema.parse("n".repeat(43))
const SNIPPET = `await sheet.write("${BOOK}", "Q1!A1", \`a,b`

const started: ChatEvent = { type: "turn-started", promptId: PROMPT }
const ended: ChatEvent = { type: "turn-ended", promptId: PROMPT, stopReason: "end_turn", error: null }
const code = (status: "in_progress" | "pending" = "in_progress", caudra: object = { toolName: "code" }): ChatEvent => ({
  type: "update",
  update: { sessionUpdate: "tool_call", toolCallId: CALL, title: "", status, _meta: { caudra } },
})
const drafting = code("pending", { toolName: "code", stage: "drafting", preview: { preview: null, size: null, body: SNIPPET, roster: null, todos: null, patch: null, delegations: [], complete: false } })
const progress = (event: object): ChatEvent => ({ type: "structured", notification: { sessionId: SESSION, runId: 1, event: event as never } })

function sheetCall(tool: string, input: object, status: CodeCall["status"] = "running", path?: string): object {
  const output = path === undefined ? undefined : { Sheet: { action: tool, path, media: { sha256: HASH, bytes: 1 }, sheets: ["Q1"], text: "" } }
  return { server: "sheet", tool, called_as: `sheet.${tool}`, input, status, hosted: { tool: "sheet", effect: "mutating", ...(output ? { output } : {}) } }
}

function session(...events: ChatEvent[]): ChatSession {
  return reduce(emptySession(SESSION, CWD), events)
}

function calling(...calls: object[]): ChatSession {
  return session(started, code(), ...calls.map((call, index) => progress({ type: "code_progress", id: CALL, index, call })))
}

describe("agentEditing", () => {
  test.each<[string, object]>([
    ["a write whose book is a path", sheetCall("write", { book: BOOK, at: "Q1!A1", grid: "a" })],
    ["a set whose book is the handle open returned", sheetCall("set", { book: { path: FILE.path, version: HASH }, cells: {} })],
    ["a format", sheetCall("format", { book: `./${BOOK}`, range: "Q1!A1" })],
    ["a create", sheetCall("create", { path: BOOK })],
    ["a write that answered", sheetCall("write", { book: BOOK }, "success", FILE.path)],
  ])("%s in the running turn edits the workbook", (_name, call) => {
    expect(agentEditing({ [SESSION]: calling(call) }, FILE, parser)).toBe(SESSION)
  })

  test.each<[string, object]>([
    ["refused", sheetCall("write", { book: BOOK }, "refused")],
    ["failed", sheetCall("write", { book: BOOK }, "error")],
    ["only reads", sheetCall("read", { book: BOOK })],
    ["writes another workbook", sheetCall("write", { book: "books/other.xlsx" })],
    ["wrote a copy", sheetCall("write", { book: BOOK }, "success", COPY)],
    ["is another module's", { ...sheetCall("write", { book: BOOK }), server: "files" }],
  ])("a call that %s leaves the workbook alone", (_name, call) => {
    expect(agentEditing({ [SESSION]: calling(call) }, FILE, parser)).toBeNull()
  })

  test("a copy a write made is what the turn edits", () => {
    expect(agentEditing({ [SESSION]: calling(sheetCall("write", { book: BOOK }, "success", COPY)) }, { path: COPY }, parser)).toBe(SESSION)
  })

  test("a write a batch's snippet makes edits the workbook", () => {
    const batch: ChatEvent = { type: "update", update: { sessionUpdate: "tool_call", toolCallId: BATCH, title: "", status: "in_progress", _meta: { caudra: { toolName: "batch" } } } }
    const snippet = { tool: "code", effect: "isolated", summary: "Raise the rent", status: "Running" }
    const running = session(
      started,
      batch,
      progress({ type: "batch_progress", id: BATCH, index: 0, entry: snippet }),
      progress({ type: "code_progress", id: `${BATCH}:0`, index: 0, call: sheetCall("set", { book: BOOK, cells: {} }) })
    )
    expect(agentEditing({ [SESSION]: running }, FILE, parser)).toBe(SESSION)
  })

  test("the turn's end lets the workbook go", () => {
    const write = progress({ type: "code_progress", id: CALL, index: 0, call: sheetCall("write", { book: BOOK }, "success", FILE.path) })
    expect(agentEditing({ [SESSION]: session(started, code(), write, ended) }, FILE, parser)).toBeNull()
  })

  test("a session on another machine edits files of its own", () => {
    const running = calling(sheetCall("write", { book: BOOK }))
    expect(agentEditing({ [OTHER_SESSION]: { ...running, id: OTHER_SESSION, node: OTHER_NODE } }, FILE, parser)).toBeNull()
    expect(agentEditing({ [OTHER_SESSION]: { ...running, id: OTHER_SESSION, node: OTHER_NODE } }, { ...FILE, node: OTHER_NODE }, parser)).toBe(OTHER_SESSION)
  })

  test("a snippet the model is still writing edits the workbook it drafts a write to, once the parser loaded", () => {
    const writing = session(started, drafting)
    expect(agentEditing({ [SESSION]: writing }, FILE, parser)).toBe(SESSION)
    expect(agentEditing({ [SESSION]: writing }, FILE, undefined)).toBeNull()
  })
})
