import { expect, spyOn, test } from "bun:test"

import { NO_PREFILL } from "@/chat/prefill"
import { itemsOf } from "@/chat/reducer"
import { createIncognito } from "@/incognito/client"
import { SELF_NODE } from "@/lib/node"
import { RELEASE } from "@/test/spaces"
import { Listeners, type Socket } from "@/transport/socket"

const PLACE = { node: SELF_NODE, cwd: "/project" }
const SECRET = "incognito-canary-29a50bed"
const REPLY = "A private answer"
const TICKET = "private-turn"
const FOLLOW_UP = "What else?"
const TEXT_ONLY = { version: 1 }
const STEPS = { version: 1, versions: [1, 2] }
const CALL = "call-1"
const ITEM = { kind: "user", text: SECRET }
const EFFORT = "high"
const APPROVAL = "approval"

function socket() {
  const listeners = new Listeners()
  const sent: unknown[] = []
  const connection: Socket = {
    readyState: 1,
    binaryType: "arraybuffer",
    send: data => sent.push(JSON.parse(String(data))),
    close: () => listeners.dispatch("close", { code: 1000, reason: "", wasClean: true }),
    addEventListener: listeners.add.bind(listeners),
    removeEventListener: listeners.remove.bind(listeners),
  }
  return {
    connection, sent,
    open: () => listeners.dispatch("open", {}),
    message: (data: unknown) => listeners.dispatch("message", { data: JSON.stringify(data) }),
  }
}

function setup(response?: (signal?: AbortSignal | null) => Promise<Response>, capability: object = TEXT_ONLY) {
  const paths: string[] = []
  const writes: string[] = []
  let opening = Promise.withResolvers<ReturnType<typeof socket>>()
  const chats = createIncognito({
    server: { protocol: "https:", host: "localhost" },
    storage: { getItem: () => null, setItem: (key, value) => writes.push(key + value), removeItem: key => writes.push(key) },
    fetch: async (path, init) => {
      paths.push(path)
      if (response) return response(init?.signal)
      return Response.json(path.endsWith("/ticket") ? { ticket: TICKET } : capability)
    },
    openIncognitoSocket: (ticket, node) => {
      expect(ticket).toBe(TICKET)
      expect(node).toBe(SELF_NODE)
      const s = socket()
      opening.resolve(s)
      return s.connection
    },
  })
  return { chats, paths, writes, opened: async () => {
    const s = await opening.promise
    opening = Promise.withResolvers<ReturnType<typeof socket>>()
    s.open()
    return s
  } }
}

test("an older machine cannot start a saved chat in place of a private one", async () => {
  const { chats, paths } = setup(async () => new Response(null, { status: 404 }))
  expect(await chats.available(SELF_NODE)).toBe(false)
  expect(paths).toEqual(["/api/n/self/incognito?versions"])
})

test("closing while waiting for a ticket aborts the request", () => {
  const ticket = Promise.withResolvers<Response>()
  let aborted = false
  const { chats } = setup(signal => {
    signal?.addEventListener("abort", () => { aborted = true })
    return ticket.promise
  })
  const id = chats.start({ ...PLACE, text: SECRET })
  chats.close(id)
  ticket.resolve(Response.json({ ticket: TICKET }))
  expect(aborted).toBe(true)
  expect(chats.getState()).toEqual({})
})

test("oversized UTF-8 input stays in the draft and is never truncated", () => {
  const { chats, paths } = setup()
  const text = "ü".repeat(32 * 1024 + 1)
  const id = chats.start({ ...PLACE, text })
  expect(chats.getState()[id]?.error).toBeTruthy()
  expect(chats.getState()[id]?.draft).toBe(text)
  expect(paths).toEqual([])
})

test("only complete exchanges cross turns and they never enter storage or the public client snapshot", async () => {
  const { chats, opened, paths, writes } = setup()
  expect(await chats.available(SELF_NODE)).toBe(true)
  const id = chats.start({ ...PLACE, text: SECRET })
  const first = await opened()
  first.message({ type: "text", text: "partial" })
  first.message({ type: "tool", name: "file_read" })
  first.message({ type: "permission", id: "approval", tool: "file_read", detail: "Read README" })
  chats.decide(id, "approval", true)
  chats.decide(id, "approval", true)
  expect(first.sent).toEqual([{ version: 1, cwd: PLACE.cwd, question: SECRET, history: [] }, { type: "permission", id: "approval", allow: true }])
  first.message({ type: "done", answer: REPLY })
  chats.draft(id, FOLLOW_UP)
  chats.send(id)
  const second = await opened()
  expect(second.sent).toEqual([{ version: 1, cwd: PLACE.cwd, question: FOLLOW_UP, history: [{ question: SECRET, answer: REPLY }] }])
  expect(paths).toEqual(["/api/n/self/incognito?versions", "/api/n/self/incognito/ticket", "/api/n/self/incognito/ticket"])
  expect(writes).toEqual([])
  expect(JSON.stringify(chats)).not.toContain(SECRET)
  chats.close(id)
  second.message({ type: "done", answer: REPLY })
  expect(chats.getState()).toEqual({})
})

test("every turn asks for the space the chat was started in", async () => {
  const { chats, opened } = setup()
  const id = chats.start({ ...PLACE, space: RELEASE, text: SECRET })
  const first = await opened()
  first.message({ type: "done", answer: REPLY })
  chats.draft(id, FOLLOW_UP)
  chats.send(id)
  const second = await opened()
  expect([...first.sent, ...second.sent]).toMatchObject([{ question: SECRET, space: RELEASE }, { question: FOLLOW_UP, space: RELEASE }])
})

test("disconnect interrupts without replay and late frames cannot overwrite another turn", async () => {
  const { chats, opened, paths } = setup()
  const id = chats.start({ ...PLACE, text: SECRET })
  const a = await opened()
  a.message({ type: "text", text: "partial" })
  chats.draft(id, FOLLOW_UP)
  a.connection.close()
  expect(itemsOf(chats.getState()[id]!.session).at(-1)).toMatchObject({ type: "notice", ended: "error" })
  expect(chats.getState()[id]?.draft).toBe(FOLLOW_UP)
  expect(paths).toHaveLength(1)
  chats.send(id)
  const b = await opened()
  expect(b.sent).toEqual([{ version: 1, cwd: PLACE.cwd, history: [], question: FOLLOW_UP }])
  a.message({ type: "done", answer: SECRET })
  expect(chats.getState()[id]?.running).toBe(true)
  b.message({ type: "done", answer: REPLY })
  expect(itemsOf(chats.getState()[id]!.session).at(-1)).toMatchObject({ type: "message", role: "agent", text: REPLY })
})

test("a machine that answers in steps streams them, skips the ones this page does not know, and gets its turns back whole", async () => {
  const { chats, opened } = setup(undefined, STEPS)
  expect(await chats.available(SELF_NODE)).toBe(true)
  const id = chats.start({ ...PLACE, text: SECRET })
  const first = await opened()
  const [body] = first.sent as { chat: string }[]
  expect(body as object).toEqual({ version: 2, cwd: PLACE.cwd, question: SECRET, items: [], chat: expect.any(String) })
  first.message({ type: "session", update: { sessionUpdate: "tool_call", toolCallId: CALL, title: "Read README", kind: "read", status: "completed" } })
  first.message({ type: "session", update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "A private " } } })
  first.message({ type: "session", update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "answer" } } })
  first.message({ type: "session", update: { sessionUpdate: "plan", entries: [] } })
  first.message({ type: "a-later-step" })
  expect(chats.getState()[id]?.running).toBe(true)
  expect(itemsOf(chats.getState()[id]!.session).map((item) => item.type)).toEqual(["message", "tool", "message"])
  first.message({ type: "done", answer: REPLY, items: [ITEM] })
  const agent = itemsOf(chats.getState()[id]!.session).filter((item) => item.type === "message" && item.role === "agent")
  expect(agent).toMatchObject([{ text: REPLY }])
  chats.draft(id, FOLLOW_UP)
  chats.send(id)
  const second = await opened()
  expect(second.sent).toEqual([{ version: 2, cwd: PLACE.cwd, question: FOLLOW_UP, items: [ITEM], chat: body!.chat }])
})

test("incognito shows estimates only while thinking and sends back only the server's items", async () => {
  const { chats, opened } = setup(undefined, STEPS)
  await chats.available(SELF_NODE)
  const id = chats.start({ ...PLACE, text: SECRET })
  const first = await opened()
  const send = (text: string, thinkingProgress?: object) => first.message({
    type: "session",
    update: { sessionUpdate: "agent_thought_chunk", messageId: "m1", content: { type: "text", text }, _meta: { caudra: { thinkingProgress } } },
  })
  const items = () => itemsOf(chats.getState()[id]!.session).slice(1)
  send("", { estimatedTokens: null })
  send("", { estimatedTokens: 1_350, private: SECRET })
  expect(items()).toMatchObject([{ text: "", thinkingProgress: { estimatedTokens: 1_350 } }])
  expect(JSON.stringify(items())).not.toContain(SECRET)
  send("Read the fixture.")
  send("", { done: true })
  expect(items()).toMatchObject([{ text: "Read the fixture.", thinkingProgress: "done" }])
  expect(items()[0]).not.toHaveProperty("durationMs")
  first.message({ type: "done", answer: REPLY, items: [ITEM] })
  chats.draft(id, FOLLOW_UP)
  chats.send(id)
  const second = await opened()
  expect(second.sent[0]).toEqual({ version: 2, cwd: PLACE.cwd, question: FOLLOW_UP, items: [ITEM], chat: expect.any(String) })
})

test.each<[string, (turn: ReturnType<typeof socket>, chats: ReturnType<typeof createIncognito>, id: string) => void]>([
  ["its answer", (turn) => turn.message({ type: "done", answer: REPLY })],
  ["an error", (turn) => turn.message({ type: "error", message: "The provider failed" })],
  ["Stop", (_turn, chats, id) => chats.stop(id)],
])("each request shows its prefill until the response begins, and %s clears it", async (_name, end) => {
  const now = spyOn(Date, "now").mockReturnValue(0)
  const { chats, opened } = setup(undefined, STEPS)
  await chats.available(SELF_NODE)
  const id = chats.start({ ...PLACE, text: SECRET })
  const turn = await opened()
  const prefill = () => chats.getState()[id]!.session.prefill
  const read = (processed: number, at: number, total = 4_000) => {
    now.mockReturnValue(at)
    turn.message({ type: "event", notification: { sessionId: "incognito", runId: null, eventId: `event-${at}`, event: { type: "prompt_progress", processed, total, cache: 0 } } })
  }
  const session = (update: object) => turn.message({ type: "session", update })
  read(0, 0)
  expect(prefill()).toMatchObject({ progress: { processed: 0, total: 4_000 }, rate: { perSecond: null } })
  read(1_000, 500)
  expect(prefill()).toMatchObject({ progress: { processed: 1_000, total: 4_000 }, rate: { perSecond: 2_000 } })
  read(0, 600, 0)
  expect(prefill()).toBe(NO_PREFILL)
  session({ sessionUpdate: "agent_thought_chunk", messageId: "m1", content: { type: "text", text: "Reading." } })
  turn.message({ type: "usage", input: 1, output: 1, cost: null })
  session({ sessionUpdate: "tool_call", toolCallId: CALL, title: "Read README", kind: "read", status: "completed" })
  read(2_000, 1_000)
  expect(prefill()).toMatchObject({ progress: { processed: 2_000 }, rate: { perSecond: null } })
  end(turn, chats, id)
  expect(prefill()).toBe(NO_PREFILL)
  now.mockRestore()
})

test("a machine that offers YOLO hears the switch mid-turn, settles prompts, and runs the next turn at the chosen effort", async () => {
  const { chats, opened } = setup(undefined, { ...STEPS, yolo: true })
  expect(await chats.available(SELF_NODE)).toBe(true)
  const id = chats.start({ ...PLACE, text: SECRET, effort: EFFORT })
  const first = await opened()
  expect(first.sent[0]).toMatchObject({ version: 2, effort: EFFORT })
  expect(first.sent[0]).not.toHaveProperty("yolo")
  first.message({ type: "permission", id: APPROVAL, tool: "file_read", detail: "Read README" })
  chats.yolo(id, true)
  expect(first.sent.at(-1)).toEqual({ type: "yolo", on: true })
  first.message({ type: "settled", id: APPROVAL })
  expect(chats.getState()[id]?.permissions).toEqual([])
  first.message({ type: "done", answer: REPLY })
  chats.draft(id, FOLLOW_UP)
  chats.send(id)
  const second = await opened()
  expect(second.sent[0]).toMatchObject({ effort: EFFORT, yolo: true })
})

test("a switch made before the machine has the question reaches it right after, and one made after the turn never does", async () => {
  const { chats, opened } = setup(undefined, { ...STEPS, yolo: true })
  await chats.available(SELF_NODE)
  const id = chats.start({ ...PLACE, text: SECRET })
  chats.yolo(id, true)
  const first = await opened()
  expect(first.sent).toEqual([expect.not.objectContaining({ yolo: true }), { type: "yolo", on: true }])
  first.message({ type: "done", answer: REPLY })
  chats.yolo(id, false)
  expect(first.sent).toHaveLength(2)
})

test("a machine from before chat options answers in steps without the chosen effort", async () => {
  const { chats, opened } = setup(undefined, STEPS)
  await chats.available(SELF_NODE)
  expect(chats.takesOptions(SELF_NODE)).toBe(false)
  chats.start({ ...PLACE, text: SECRET, effort: EFFORT })
  const first = await opened()
  expect(first.sent[0]).toMatchObject({ version: 2 })
  expect(first.sent[0]).not.toHaveProperty("effort")
})

test("a machine that withholds YOLO never hears the switch", async () => {
  const { chats, opened } = setup(undefined, { ...STEPS, yolo: false })
  await chats.available(SELF_NODE)
  const id = chats.start({ ...PLACE, text: SECRET })
  const first = await opened()
  chats.yolo(id, true)
  expect(chats.getState()[id]?.yolo).toBe(false)
  expect(first.sent).toHaveLength(1)
})

test("suspend keeps two drafts but sign-out clears them and pending requests", async () => {
  const { chats, opened } = setup()
  const one = chats.start({ ...PLACE, text: SECRET })
  const active = await opened()
  const two = chats.start({ ...PLACE, text: REPLY, sends: false })
  chats.draft(one, FOLLOW_UP)
  chats.interruptAll()
  expect(chats.getState()[one]?.running).toBe(false)
  expect(chats.getState()[one]?.draft).toBe(FOLLOW_UP)
  expect(chats.getState()[two]?.draft).toBe(REPLY)
  chats.discardAll()
  active.message({ type: "text", text: SECRET })
  expect(chats.getState()).toEqual({})
})
