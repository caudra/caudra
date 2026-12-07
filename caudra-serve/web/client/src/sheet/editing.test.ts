import { describe, expect, test } from "bun:test"
import { parser as javascript } from "@lezer/javascript"

import type { CodeCall } from "@/acp/structured"
import { emptySession, reduce } from "@/chat/reducer"
import type { ChatEvent, ChatSession } from "@/chat/types"
import { SELF_NODE } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import { saveEditors } from "@/media/editors"
import { agentDrawing, agentEditing, agentWrites, takenWith, type SheetFile } from "./editing"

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
const OTHER_NODE = testNodeId("other_node")
const SNIPPET = `await sheet.write("${BOOK}", "Q1!A1", \`a,b`
const DRAWING = "docs/flow.excalidraw"
const DRAWING_FILE: SheetFile = { path: `${CWD}/${DRAWING}` }
const OTHER_HASH = "b".repeat(64)
const LINK = "links/flow.excalidraw"
const ELEMENT = "box"
const LATER_HASH = "c".repeat(64)

const started: ChatEvent = { type: "turn-started", promptId: PROMPT }
const ended: ChatEvent = { type: "turn-ended", promptId: PROMPT, stopReason: "end_turn", error: null }
const code = (status: "in_progress" | "pending" = "in_progress", caudra: object = { toolName: "code" }): ChatEvent => ({
  type: "update",
  update: { sessionUpdate: "tool_call", toolCallId: CALL, title: "", status, _meta: { caudra } },
})
const draftingBody = (body: string) => code("pending", { toolName: "code", stage: "drafting", preview: { preview: null, size: null, body, roster: null, todos: null, patch: null, delegations: [], complete: false } })
const drafting = draftingBody(SNIPPET)
const finished: ChatEvent = { type: "update", update: { sessionUpdate: "tool_call_update", toolCallId: CALL, status: "completed" } }
const progress = (event: object): ChatEvent => ({ type: "structured", notification: { sessionId: SESSION, runId: 1, event: event as never } })

function sheetCall(tool: string, input: object, status: CodeCall["status"] = "running", path?: string): object {
  const output = path === undefined ? undefined : { Sheet: { action: tool, path, media: { sha256: HASH, bytes: 1 }, sheets: ["Q1"], text: "" } }
  return { server: "sheet", tool, called_as: `sheet.${tool}`, input, status, hosted: { tool: "sheet", effect: "mutating", ...(output ? { output } : {}) } }
}

function drawingCall(tool: string, status: CodeCall["status"] = "running", hash?: string, updated = [ELEMENT]): object {
  const output = hash === undefined ? undefined : { Drawing: { action: tool, path: DRAWING_FILE.path, media: { sha256: hash, bytes: 1 }, ...(updated.length > 0 ? { updated } : {}), text: "" } }
  return { ...drawingCallAt(DRAWING, status), tool, called_as: `drawing.${tool}`, hosted: { tool: "drawing", effect: "mutating", ...(output ? { output } : {}) } }
}

/** A `drawing.update` of the drawing the path `path` names, with no answer yet. */
function drawingCallAt(path: string, status: CodeCall["status"]): object {
  return { server: "drawing", tool: "update", called_as: "drawing.update", input: { path }, status, hosted: { tool: "drawing", effect: "mutating" } }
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
  ])("%s under way edits the workbook", (_name, call) => {
    expect(agentEditing({ [SESSION]: calling(call) }, FILE, parser)).toBe(SESSION)
  })

  test("a sheet call lets the workbook go once it answered, though its snippet goes on, until the snippet's next write", () => {
    const write = (index: number, status: CodeCall["status"], path?: string) => progress({ type: "code_progress", id: CALL, index, call: sheetCall("write", { book: BOOK }, status, path) })
    const sessions = (...events: ChatEvent[]) => ({ [SESSION]: session(started, code(), ...events) })
    expect(agentEditing(sessions(write(0, "success", FILE.path)), FILE, parser)).toBeNull()
    expect(agentEditing(sessions(write(0, "success", FILE.path), write(1, "running")), FILE, parser)).toBe(SESSION)
    expect(agentEditing(sessions(write(0, "success", FILE.path), write(1, "success", FILE.path), finished), FILE, parser)).toBeNull()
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

describe("agentDrawing", () => {
  test.each(["create", "add", "update", "delete"])("a %s under way writes the drawing", (tool) => {
    expect(agentDrawing({ [SESSION]: calling(drawingCall(tool)) }, DRAWING_FILE, parser)).toBe(SESSION)
  })

  test("a drawing call lets the drawing go once it answered, though its snippet goes on, until the snippet's next write", () => {
    const write = (index: number, status: CodeCall["status"], hash?: string) => progress({ type: "code_progress", id: CALL, index, call: drawingCall("update", status, hash) })
    const sessions = (...events: ChatEvent[]) => ({ [SESSION]: session(started, code(), ...events) })
    expect(agentDrawing(sessions(write(0, "running")), DRAWING_FILE, parser)).toBe(SESSION)
    expect(agentDrawing(sessions(write(0, "success", HASH)), DRAWING_FILE, parser)).toBeNull()
    expect(agentDrawing(sessions(write(0, "success", HASH), write(1, "running")), DRAWING_FILE, parser)).toBe(SESSION)
    expect(agentDrawing(sessions(write(0, "success", HASH), write(1, "success", OTHER_HASH), finished), DRAWING_FILE, parser)).toBeNull()
  })

  test("a call that names a link to the drawing writes it once the server told where the link leads, and another file never", async () => {
    const linked = drawingCallAt(LINK, "running")
    expect(agentDrawing({ [SESSION]: calling(linked) }, DRAWING_FILE, parser)).toBeNull()
    await saveEditors(SELF_NODE, [DRAWING_FILE.path, `${CWD}/${LINK}`], { named: `${CWD}/${LINK}`, file: DRAWING_FILE.path })

    expect(agentDrawing({ [SESSION]: calling(linked) }, DRAWING_FILE, parser)).toBe(SESSION)
    expect(agentDrawing({ [SESSION]: calling(drawingCallAt("docs/other.excalidraw", "running")) }, DRAWING_FILE, parser)).toBeNull()
  })

  test.each<[string, object]>([
    ["only reads", drawingCall("read")],
    ["only checks the slides", drawingCall("slides")],
    ["was refused", drawingCall("update", "refused")],
    ["is a sheet call", sheetCall("write", { book: DRAWING })],
  ])("a call that %s leaves the drawing alone", (_name, call) => {
    expect(agentDrawing({ [SESSION]: calling(call) }, DRAWING_FILE, parser)).toBeNull()
  })

  test("a snippet the model is still writing writes the drawing it names, once the parser loaded", () => {
    const writing = session(started, draftingBody(`await drawing.update("${DRAWING}", "check"`))
    expect(agentDrawing({ [SESSION]: writing }, DRAWING_FILE, parser)).toBe(SESSION)
    expect(agentDrawing({ [SESSION]: writing }, DRAWING_FILE, undefined)).toBeNull()
  })
})

describe("agentWrites", () => {
  const write = progress({ type: "code_progress", id: CALL, index: 0, call: drawingCall("update", "success", HASH) })
  const versions = (shown: ChatSession, file: SheetFile) => [...agentWrites({ [SESSION]: shown }, file).values()]

  test("a version a drawing call of the latest turn left is the agent's, after the turn too", () => {
    expect(versions(session(started, code(), write, finished, ended), DRAWING_FILE)).toEqual([HASH])
  })

  test.each<[string, ChatSession, SheetFile]>([
    ["another file", session(started, code(), write), { path: `${CWD}/other.excalidraw` }],
    ["a session on another machine", { ...session(started, code(), write), node: OTHER_NODE }, DRAWING_FILE],
  ])("%s holds no version of the agent's", (_name, shown, file) => {
    expect(versions(shown, file)).toEqual([])
  })

  test.each<[string, object, string[]]>([
    ["an edit that changed no element leaves no version", drawingCall("update", "success", HASH, []), []],
    ["a drawing it created is its version, though it holds no element", drawingCall("create", "success", HASH, []), [HASH]],
  ])("%s", (_name, call, expected) => {
    expect(versions(session(started, code(), progress({ type: "code_progress", id: CALL, index: 0, call })), DRAWING_FILE)).toEqual(expected)
  })
})

describe("takenWith", () => {
  const calls = (sessionId: string, ...hashes: string[]): ChatSession => ({
    ...session(started, code(), ...hashes.map((hash, index) => progress({ type: "code_progress", id: CALL, index, call: drawingCall("update", "success", hash) }))),
    id: sessionId,
  })

  test("a write the editor takes takes its session's earlier writes of the file along, and another session's never", () => {
    const writes = agentWrites({ [SESSION]: calls(SESSION, HASH, LATER_HASH), [OTHER_SESSION]: calls(OTHER_SESSION, HASH) }, DRAWING_FILE)
    const [earlier, later, other] = [...writes.keys()]

    expect(takenWith(writes, [later])).toEqual([earlier, later])
    expect(takenWith(writes, [earlier])).toEqual([earlier])
    expect(takenWith(writes, [other])).toEqual([other])
  })
})
