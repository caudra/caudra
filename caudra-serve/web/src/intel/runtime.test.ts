import { afterEach, expect, mock, test } from "bun:test"
import { pathDiagnostics } from "@/store/intel"
import { WorkbenchError } from "@/workbench/client"
import type { Document } from "@/workbench/model"
import type { IntelClient, IntelSocket } from "./client"
import { IntelRuntime } from "./runtime"
import { inputSchema, type Capabilities, type Diagnostics, type IntelEvent, type IntelInput, type Reply, type Status } from "@/intel/schema"

const PATH = "main.rs"
const TEXT = "fn main() {}"
const EPOCH = "epoch-1"
const STATUS: Status = { state: "ready", coverage: { indexed: 1, skipped: 0, truncated: 0 }, complete: true, generation: 1, watching: true }
const CAPABILITIES: Capabilities = { diagnostics: true, documentSymbols: true, workspaceSymbols: true, definition: true, references: true, hover: true, completion: true, highlights: true, callHierarchy: true }
const REPORT: Diagnostics = { path: PATH, scope: "overlay", revision: 1, truncated: false, items: [{ range: { start: { line: 0, character: 0 }, end: { line: 0, character: 1 } }, severity: "error", message: "missing ;", source: "syntax", code: "missing", exactness: "exact", provider: "graph" }] }
const document = (revision = 1, draft = TEXT, path = PATH): Document => ({ path, draft, revision, snapshot: { kind: "text", contents: TEXT, hash: "hash" }, issue: null, error: null, saving: false })
const reply = (revision = 1, epoch = EPOCH): Reply => ({ kind: "definition", result: [], epoch, revision, indexGeneration: 1, provider: "graph", exactness: "approximate", coverage: STATUS.coverage, stale: false, truncated: false })
const live: IntelRuntime[] = []
afterEach(() => { for (const runtime of live.splice(0)) runtime.stop() })

async function setup(query: IntelClient["query"] = async () => reply(), fileInfo: IntelClient["fileInfo"] = async path => ({ supported: path.endsWith(".rs"), indexed: true })) {
  const frames: IntelInput[] = []
  let receive: (event: IntelEvent) => void = () => undefined
  let closed: () => void = () => undefined
  const socket: IntelSocket = { readyState: 1, send: text => { frames.push(inputSchema.parse(JSON.parse(text))) }, close: mock(() => closed()), addEventListener: (_type, callback) => { closed = callback } }
  const called = mock(query)
  const connected = Promise.withResolvers<void>()
  const runtime = new IntelRuntime({
    fileInfo,
    status: async () => ({ enabled: true, status: STATUS }),
    query: called,
    connect: async listener => { receive = listener; connected.resolve(); return socket },
  }, () => undefined)
  live.push(runtime)
  runtime.syncDocuments({ [PATH]: document() })
  runtime.start()
  await connected.promise
  await Promise.resolve()
  const ready = (epoch = EPOCH) => { receive({ type: "ready", connection: "connection", epoch, status: STATUS, capabilities: CAPABILITIES }); receive({ type: "snapshot", seq: 0, status: STATUS, diagnostics: [] }) }
  ready()
  await Promise.resolve()
  const ack = (revision = 1) => receive({ type: "ack", path: PATH, revision })
  return { runtime, frames, receive: (event: IntelEvent) => receive(event), ready, ack, called, socket }
}

test("queries wait for the current ack and edits coalesce without racing baseRevision", async () => {
  const { runtime, frames, ack, called } = await setup(async (_operation, parameters) => reply(Number(parameters.character)))
  expect(frames).toEqual([{ op: "open", path: PATH, revision: 1, text: TEXT }])
  runtime.syncDocuments({ [PATH]: document(2, `${TEXT}\n`) })
  runtime.syncDocuments({ [PATH]: document(3, `${TEXT}\n\n`) })
  const result = runtime.query("definition", { path: PATH, line: 0, character: 3 })
  expect(called).not.toHaveBeenCalled()
  ack()
  expect(frames.at(-1)).toEqual({ op: "change", path: PATH, baseRevision: 1, revision: 3, text: `${TEXT}\n\n` })
  expect(called).not.toHaveBeenCalled()
  ack(3)
  expect(await result).toEqual(reply(3))
  expect(called.mock.calls[0][1].connection).toBe("connection")
})

test("unsupported open text files never become overlays or disrupt supported files", async () => {
  const { runtime, frames, called } = await setup()
  runtime.syncDocuments({ [PATH]: document(), "notes.txt": document(1, "notes", "notes.txt") })
  runtime.flush()
  await Promise.resolve()
  expect(frames.filter(frame => frame.op === "open").map(frame => frame.path)).toEqual([PATH])
  expect(runtime.state.phase).toBe("connected")
  expect(await runtime.query("document-symbols", { path: "notes.txt" })).toBeNull()
  expect(called).not.toHaveBeenCalled()
})

test.each([403, 404, 409])("a %s support refusal leaves other diagnostics and the socket intact", async status => {
  const refusedPath = "ignored.rs"
  const reason = "Path is ignored"
  const fileInfo = mock(async (path: string) => {
    if (path === refusedPath) throw new WorkbenchError(status, reason)
    return { supported: true, indexed: true }
  })
  const { runtime, receive, frames, socket } = await setup(undefined, fileInfo)
  receive({ type: "diagnostics", seq: 1, ...REPORT })
  const held = pathDiagnostics(runtime.state, PATH)
  const docs = { [PATH]: document(), [refusedPath]: document(1, TEXT, refusedPath) }
  runtime.syncDocuments(docs)
  runtime.flush()
  await Promise.resolve()
  expect(runtime.state.unavailable[refusedPath]).toBe(reason)
  for (let index = 0; index < 3; index++) { runtime.syncDocuments(docs); runtime.flush() }
  expect(fileInfo.mock.calls.filter(([path]) => path === refusedPath)).toHaveLength(1)
  expect(socket.close).not.toHaveBeenCalled()
  expect(runtime.state.phase).toBe("connected")
  expect(pathDiagnostics(runtime.state, PATH)).toBe(held)
  expect(frames.some(frame => frame.op === "open" && frame.path === refusedPath)).toBe(false)
  runtime.syncDocuments({ ...docs, [refusedPath]: document(2, "changed", refusedPath) })
  runtime.flush()
  await Promise.resolve()
  expect(fileInfo.mock.calls.filter(([path]) => path === refusedPath)).toHaveLength(2)
  receive({ type: "status", seq: 2, status: { ...STATUS, generation: 2 } })
  await Promise.resolve()
  expect(fileInfo.mock.calls.filter(([path]) => path === refusedPath)).toHaveLength(3)
  receive({ type: "status", seq: 3, status: { ...STATUS, generation: 2 } })
  await Promise.resolve()
  expect(fileInfo.mock.calls.filter(([path]) => path === refusedPath)).toHaveLength(3)
  const saved = document(2, "changed", refusedPath)
  saved.snapshot = { kind: "text", contents: saved.draft, hash: "saved" }
  runtime.syncDocuments({ ...docs, [refusedPath]: saved })
  runtime.flush()
  await Promise.resolve()
  expect(fileInfo.mock.calls.filter(([path]) => path === refusedPath)).toHaveLength(4)
})

test("a document error releases its waiter without closing the socket or clearing other reports", async () => {
  const other = "other.rs"
  const reason = "Unsupported language"
  const { runtime, receive, socket, frames } = await setup()
  receive({ type: "diagnostics", seq: 1, ...REPORT })
  const held = pathDiagnostics(runtime.state, PATH)
  runtime.syncDocuments({ [PATH]: document(), [other]: document(1, "draft", other) })
  const waiting = runtime.query("hover", { path: other })
  await Promise.resolve()
  receive({ type: "error", code: "unavailable", message: reason, path: other })
  expect(await waiting).toBeNull()
  expect(runtime.state.unavailable[other]).toBe(reason)
  expect(pathDiagnostics(runtime.state, PATH)).toBe(held)
  expect(socket.close).not.toHaveBeenCalled()
  runtime.flush()
  expect(frames.filter(frame => frame.op === "open" && frame.path === other)).toHaveLength(1)
})

test("workspace queries await every overlay ack, including support lookups and coalesced edits", async () => {
  const other = "other.rs"
  const workspaceReply: Reply = { ...reply(), kind: "workspaceSymbols", revision: undefined, result: [] }
  const { runtime, ack, receive, frames, called } = await setup(async () => workspaceReply)
  runtime.syncDocuments({ [PATH]: document(2, "changed"), [other]: document(1, TEXT, other) })
  const result = runtime.query("workspace-symbols", { query: "main" })
  await Promise.resolve()
  expect(frames.some(frame => frame.op === "open" && frame.path === other)).toBe(true)
  receive({ type: "ack", path: other, revision: 1 })
  expect(called).not.toHaveBeenCalled()
  ack()
  expect(frames.at(-1)).toMatchObject({ op: "change", revision: 2 })
  expect(called).not.toHaveBeenCalled()
  ack(2)
  expect(await result).toEqual(workspaceReply)
})

test.each(["edit", "open", "close"])("workspace replies are dropped after a local %s", async change => {
  const pending = Promise.withResolvers<Reply>()
  const started = Promise.withResolvers<void>()
  const { runtime, ack } = await setup(async () => { started.resolve(); return pending.promise })
  ack()
  const result = runtime.query("workspace-symbols", { query: "main" })
  await started.promise
  runtime.syncDocuments(change === "close" ? {} : change === "open" ? { [PATH]: document(), "other.rs": document(1, TEXT, "other.rs") } : { [PATH]: document(2, "changed") })
  pending.resolve({ ...reply(), kind: "workspaceSymbols", revision: undefined, result: [] })
  expect(await result).toBeNull()
})

test("edits invalidate a waiting query, and cancellation releases an ack waiter", async () => {
  const { runtime, called } = await setup()
  const waiting = runtime.query("hover", { path: PATH, line: 0, character: 0 })
  runtime.syncDocuments({ [PATH]: document(2, "changed") })
  expect(await waiting).toBeNull()
  const cancel = new AbortController()
  const cancelled = runtime.query("hover", { path: PATH }, { signal: cancel.signal })
  cancel.abort()
  expect(await cancelled).toBeNull()
  expect(called).not.toHaveBeenCalled()
})

test.each(["revision", "epoch", "request", "generation", "cancel"])("drops a late reply after a %s change", async change => {
  const pending = Promise.withResolvers<Reply>()
  const started = Promise.withResolvers<void>()
  const { runtime, ack, receive } = await setup(async () => { started.resolve(); return pending.promise })
  ack()
  const cancel = new AbortController()
  const first = runtime.query("definition", { path: PATH }, { signal: cancel.signal })
  await started.promise
  let second: Promise<Reply | null> | undefined
  if (change === "revision") runtime.syncDocuments({ [PATH]: document(2, "changed") })
  if (change === "epoch") runtime.stop()
  if (change === "request") second = runtime.query("definition", { path: PATH })
  if (change === "generation") receive({ type: "status", seq: 1, status: { ...STATUS, generation: 2 } })
  if (change === "cancel") cancel.abort()
  pending.resolve(reply())
  expect(await first).toBeNull()
  if (second) expect(await second).toEqual(reply())
})

test("a sequence gap clears diagnostics until a snapshot, and stale revisions never return", async () => {
  const { runtime, receive, frames } = await setup()
  receive({ type: "diagnostics", seq: 1, ...REPORT })
  expect(pathDiagnostics(runtime.state, PATH)).toMatchObject(REPORT)
  receive({ type: "status", seq: 3, status: STATUS })
  expect(runtime.state.diagnostics).toEqual({})
  expect(frames.at(-1)).toEqual({ op: "resync" })
  runtime.syncDocuments({ [PATH]: document(2, "changed") })
  receive({ type: "snapshot", seq: 4, status: STATUS, diagnostics: [REPORT, { ...REPORT, scope: "disk", revision: undefined }] })
  expect(pathDiagnostics(runtime.state, PATH)).toBeUndefined()
  receive({ type: "diagnostics", seq: 5, ...REPORT, revision: 2, items: [] })
  expect(pathDiagnostics(runtime.state, PATH)?.items).toEqual([])
})

test("reconnecting clears squiggles, reopens drafts, and ignores the old epoch", async () => {
  const { runtime, receive, frames, ready, ack } = await setup()
  receive({ type: "diagnostics", seq: 1, ...REPORT })
  runtime.stop()
  expect(runtime.state.diagnostics).toEqual({})
  runtime.start()
  await Promise.resolve()
  await Promise.resolve()
  ready("epoch-2")
  expect(frames.filter(frame => frame.op === "open")).toHaveLength(2)
  ack()
  expect(await runtime.query("definition", { path: PATH })).toBeNull()
})

test("limits count UTF-8 bytes, prioritize drafts, and close before opening at capacity", async () => {
  const { runtime, frames, ack, receive } = await setup()
  ack()
  const documents = Object.fromEntries(Array.from({ length: 17 }, (_, index) => { const path = `file-${index}.rs`; return [path, document(1, TEXT, path)] }))
  documents["huge.rs"] = document(1, "界".repeat(1_500_000), "huge.rs")
  runtime.syncDocuments(documents)
  runtime.flush()
  await Promise.resolve()
  await Promise.resolve()
  expect(frames.filter(frame => frame.op === "open" && frame.path !== PATH)).toHaveLength(16)
  expect(frames.some(frame => frame.op === "open" && frame.path === "huge.rs")).toBe(false)
  receive({ type: "snapshot", seq: 1, status: STATUS, diagnostics: Object.keys(documents).map(path => ({ ...REPORT, path, scope: "disk", revision: undefined })) })
  expect(pathDiagnostics(runtime.state, "file-16.rs")?.scope).toBe("disk")
  expect(pathDiagnostics(runtime.state, "file-15.rs")).toBeUndefined()
  expect(pathDiagnostics(runtime.state, "huge.rs")).toBeUndefined()
  expect(runtime.state.unavailable["huge.rs"]).toContain("4 MiB")
  const before = frames.length
  documents["file-16.rs"] = document(2, "dirty", "file-16.rs")
  runtime.syncDocuments(documents)
  runtime.flush()
  await Promise.resolve()
  expect(frames[before]).toEqual({ op: "close", path: "file-15.rs" })
  expect(frames[before + 1]).toMatchObject({ op: "open", path: "file-16.rs" })
  expect(pathDiagnostics(runtime.state, "file-15.rs")?.scope).toBe("disk")
  expect(pathDiagnostics(runtime.state, "file-16.rs")).toBeUndefined()
  expect(runtime.state.unavailable["file-16.rs"]).toBeUndefined()
})
