import { describe, expect, test } from "bun:test"
import type { AnyMessage, SessionNotification } from "@agentclientprotocol/sdk"
import { renderToStaticMarkup } from "react-dom/server"

import type { AcpSocket } from "@/acp/socket"
import { CLIENT_CAPABILITIES } from "@/acp/wire"
import { MessageList } from "#web/chat/message-list"
import { emptySession, itemsOf, reduce } from "@/chat/reducer"
import { fixedTranscript } from "@/chat/transcript"
import type { ChatSession, ToolCallState } from "@/chat/types"
import { createAppStore, type AppStore, type TokenStorage } from "@/store"

/** What a second tab saw while the first prompted, recorded from `caudra serve`
 * with the fake provider: the tab attaches with `session/load`, the first tab's
 * prompt runs an approval-gated shell call, and the first tab allows it. */
const RECORDING = new URL("./fixtures/second-tab.jsonl", import.meta.url)
const SETTLE_TIMEOUT_MS = 2000
const STATUS_RANK: Record<ToolCallState["wire"]["status"], number> = { pending: 0, in_progress: 1, completed: 2, failed: 2 }
const TICKET = "ticket"

interface Recorded {
  dir: "in" | "out"
  frame: Record<string, unknown> & { id?: number | string; method?: string }
}

async function recording(file = RECORDING): Promise<Recorded[]> {
  const text = await Bun.file(file).text()
  return text
    .split("\n")
    .filter((line) => line.trim() !== "")
    .map((line) => JSON.parse(line) as Recorded)
}

function loadOf(frames: Recorded[]): { sessionId: string; cwd: string } {
  const load = frames.find(({ dir, frame }) => dir === "out" && frame.method === "session/load")
  return load!.frame.params as { sessionId: string; cwd: string }
}

function sessionIdOf(frames: Recorded[]): string {
  return loadOf(frames).sessionId
}

/**
 * Plays the agent's side of the recording: each request the page sends gets
 * the frames the recorded agent sent after the same request, up to the next
 * one, with the response renumbered to the page's id. The session list,
 * which the recording predates, names the session where it was loaded.
 */
function replayAgent(frames: Recorded[]): { socket: AcpSocket; sent: AnyMessage[] } {
  const sent: AnyMessage[] = []
  const requests = frames.flatMap((entry, index) =>
    entry.dir === "out" && entry.frame.method !== undefined && entry.frame.id !== undefined
      ? [{ index, frame: entry.frame }]
      : []
  )
  let controller!: ReadableStreamDefaultController<AnyMessage>
  const readable = new ReadableStream<AnyMessage>({ start: (opened) => void (controller = opened) })
  const writable = new WritableStream<AnyMessage>({
    write(message) {
      sent.push(message)
      if (!("method" in message) || !("id" in message)) {
        return
      }
      if (message.method === "session/list") {
        const result = { sessions: [loadOf(frames)], nextCursor: null }
        controller.enqueue({ jsonrpc: "2.0", id: message.id, result } as AnyMessage)
        return
      }
      const at = requests.findIndex(({ frame }) => frame.method === message.method)
      if (at === -1) {
        return
      }
      const [{ index, frame: recorded }] = requests.splice(at, 1)
      const end = requests[0]?.index ?? frames.length
      for (const { dir, frame } of frames.slice(index + 1, end)) {
        if (dir !== "in") {
          continue
        }
        const answers = !("method" in frame) && frame.id === recorded.id
        controller.enqueue((answers ? { ...frame, id: message.id } : frame) as AnyMessage)
      }
    },
  })
  return {
    socket: { stream: { readable, writable }, closed: new Promise(() => undefined), close: () => undefined },
    sent,
  }
}

function memoryStorage(): TokenStorage {
  const items = new Map<string, string>()
  return {
    getItem: (key) => items.get(key) ?? null,
    setItem: (key, value) => void items.set(key, value),
    removeItem: (key) => void items.delete(key),
  }
}

function attachedStore(frames: Recorded[]): { store: AppStore; sent: AnyMessage[] } {
  const agent = replayAgent(frames)
  const store = createAppStore({
    fetch: async () => Response.json({ ticket: TICKET }),
    storage: memoryStorage(),
    openSocket: async () => agent.socket,
    route: { read: () => sessionIdOf(frames), write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  return { store, sent: agent.sent }
}

async function until(store: AppStore, done: (session: ChatSession) => boolean): Promise<ChatSession> {
  const deadline = Date.now() + SETTLE_TIMEOUT_MS
  for (;;) {
    const { activeSessionId, sessions } = store.getState()
    const session = activeSessionId === null ? undefined : sessions[activeSessionId]
    if (session && done(session)) {
      return session
    }
    if (Date.now() > deadline) {
      throw new Error(`the replay did not settle: ${JSON.stringify(session, null, 2)}`)
    }
    await new Promise((resolve) => setTimeout(resolve, 0))
  }
}

const turnOver = (session: ChatSession) =>
  itemsOf(session).some((item) => item.type === "message" && item.role === "agent") &&
  session.turn === null &&
  itemsOf(session).some((item) => item.type === "tool" && item.call.execution === "succeeded")

async function replay(frames: Recorded[]) {
  const { store, sent } = attachedStore(frames)
  const asked: string[] = []
  const shown: (ToolCallState | null)[] = []
  store.subscribe(({ activeSessionId, sessions }) => {
    const session = activeSessionId === null ? undefined : sessions[activeSessionId]
    for (const ask of session?.asks ?? []) {
      asked.push(ask.kind)
    }
    shown.push(session ? toolOf(session) : null)
  })
  store.getState().resume()
  const session = await until(store, turnOver)
  return { session, asked, shown, sent, markup: renderToStaticMarkup(<MessageList transcript={fixedTranscript(session)} />) }
}

function toolOf(session: ChatSession): ToolCallState | null {
  const tool = itemsOf(session).find((item) => item.type === "tool")
  return tool?.type === "tool" ? tool.call : null
}

function updatesOf(frames: Recorded[]): SessionNotification[] {
  return frames.flatMap(({ dir, frame }) =>
    dir === "in" && frame.method === "session/update" ? [frame.params as unknown as SessionNotification] : []
  )
}

/** The tool card after each recorded update, folded one at a time. */
function toolSteps(frames: Recorded[]): (ToolCallState | null)[] {
  let session = emptySession(sessionIdOf(frames), null)
  return updatesOf(frames).map(({ update }) => {
    session = reduce(session, [{ type: "update", update }])
    return toolOf(session)
  })
}

/** Once the card has shown a status, its input, or its title, no later state
 * takes it back: an update kept aside for its call must never go missing,
 * not even until the next update repeats it. */
function expectNothingLost(states: (ToolCallState | null)[]) {
  let rank = -1
  let hadInput = false
  let hadTitle = false
  for (const call of states) {
    if (call === null) {
      expect(rank).toBe(-1)
      continue
    }
    expect(STATUS_RANK[call.wire.status]).toBeGreaterThanOrEqual(rank)
    rank = STATUS_RANK[call.wire.status]
    hadInput ||= call.rawInput !== undefined
    hadTitle ||= call.title !== ""
    expect(call.rawInput !== undefined).toBe(hadInput)
    expect(call.title !== "").toBe(hadTitle)
  }
}

/** Moves the first update of the first tool call ahead of the call, as when a
 * tab attaches between the two. */
function updateFirst(frames: Recorded[]): Recorded[] {
  const isUpdate = (kind: string) => (entry: Recorded) =>
    entry.dir === "in" &&
    entry.frame.method === "session/update" &&
    (entry.frame.params as { update: { sessionUpdate: string } }).update.sessionUpdate === kind
  const call = frames.findIndex(isUpdate("tool_call"))
  const update = frames.findIndex(isUpdate("tool_call_update"))
  expect(call).toBeGreaterThan(-1)
  expect(update).toBeGreaterThan(call)
  const reordered = frames.slice()
  const [moved] = reordered.splice(update, 1)
  reordered.splice(call, 0, moved!)
  return reordered
}

describe("a recorded second tab", () => {
  test("cold replay places decisions as their hosts arrive, even when the session hides them", async () => {
    const frames = await recording(new URL("./fixtures/decisions-replay.jsonl", import.meta.url))
    const { store } = attachedStore(frames)
    store.getState().resume()
    const session = await until(store, s => s.readiness === "ready")
    expect(itemsOf(session).map(item => [item.key, item.decisions?.map(d => [d.subject, d.chip])])).toEqual([
      ["user:prompt", [["turn", "recalled"]]],
      ["tool:root", [["root", "would rerank"], ["root:0", "may write"]]],
      ["agent:reply", undefined],
    ])
    expect(store.getState().sessionControls[session.id]?.showDecisions).toBe(false)
  })
  test("renders the prompt, the reply, and the finished shell card, and ends idle", async () => {
    const { session, markup } = await replay(await recording())

    expect(itemsOf(session).map((item) => item.type)).toContain("tool")
    expect(markup).toContain('data-testid="user-message"')
    expect(markup).toContain('data-testid="agent-message"')
    expect(markup).toContain('data-tool="shell"')
    expect(markup).toContain('data-status="succeeded"')
    expect(session.turn).toBeNull()
  })

  test("shows the approval the first tab answered, then clears it", async () => {
    const { session, asked } = await replay(await recording())

    expect(asked).toContain("permission")
    expect(session.asks).toEqual([])
  })

  test("a tool update arriving before its call renders the same card", async () => {
    const frames = await recording()
    const inOrder = await replay(frames)

    const overtaken = await replay(updateFirst(frames))

    expect(overtaken.markup).toBe(inOrder.markup)
    const tools = itemsOf(overtaken.session).filter((item) => item.type === "tool")
    expect(tools.every((item) => item.early === null)).toBe(true)
    expectNothingLost(inOrder.shown)
    expectNothingLost(overtaken.shown)
  })

  test("every step of an overtaken call keeps what its updates said", async () => {
    const frames = await recording()
    const inOrder = toolSteps(frames)
    const overtaken = toolSteps(updateFirst(frames))

    expectNothingLost(inOrder)
    expectNothingLost(overtaken)
    const announced = overtaken.findIndex((call) => call !== null && call.title === "touch made-by-tool" && call.kind === "execute")
    expect(overtaken[announced]).toMatchObject({ execution: "running", rawInput: expect.anything() })
    expect(overtaken.at(-1)).toEqual(inOrder.at(-1)!)
  })

  test("attaches with the page's capabilities and reloads the session it names", async () => {
    const frames = await recording()
    const { sent } = await replay(frames)

    const methods = sent.flatMap((message) => ("method" in message ? [message.method] : []))
    expect(methods.slice(0, 3)).toEqual(["initialize", "session/list", "session/load"])
    const initialize = sent[0] as { params: { clientCapabilities: unknown } }
    expect(initialize.params.clientCapabilities).toEqual(CLIENT_CAPABILITIES)
    const load = sent.find((message) => "method" in message && message.method === "session/load")
    expect((load as { params: { sessionId: string } }).params.sessionId).toBe(sessionIdOf(frames))
  })
})
