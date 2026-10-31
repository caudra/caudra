import { expect, test } from "bun:test"
import type { AnyMessage, ContentBlock } from "@agentclientprotocol/sdk"

import { MODELS_CHANGED, MODELS_LIST, TURN_ENDED } from "@/acp/wire"
import { EMPTY_DRAFT, type Draft } from "@/composer/draft"
import { COMPOSER_STORAGE, HISTORY_LIMIT, createAppStore, recall, remember, type TokenStorage } from "@/store"

const SESSION = "composer-session"
const OTHER = "other-session"
const FIRST = "First prompt"
const FOLLOWUP = "Follow-up prompt"
const EDITED = "Edited follow-up"
const CATALOG = {
  defaultModel: "p/m",
  models: [
    { id: "p/m", name: "Model", provider: "p", contextWindow: 128000, efforts: ["high"], fast: false },
  ],
}
const COMMANDS = [{ name: "compact", description: "Compact the session" }]
const draft = (text: string): Draft => ({ text, attachments: [] })
const settled = () => new Promise<void>((resolve) => setImmediate(resolve))

function fixture(storage?: TokenStorage) {
  const memory = new Map<string, string>()
  const saved: TokenStorage = storage ?? {
    getItem: (key) => memory.get(key) ?? null,
    setItem: (key, value) => {
      memory.set(key, value)
    },
    removeItem: (key) => {
      memory.delete(key)
    },
  }
  const sent: { id: number; method: string; params: Record<string, unknown> }[] = []
  let incoming: ReadableStreamDefaultController<AnyMessage>
  let sessions = 0
  const store = createAppStore({
    storage: saved,
    fetch: async () => Response.json({ ticket: "ticket" }),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
    openSocket: async () => ({
      stream: {
        readable: new ReadableStream<AnyMessage>({
          start: (controller) => {
            incoming = controller
          },
        }),
        writable: new WritableStream<AnyMessage>({
          write: (frame) => {
            if (!("method" in frame) || !("id" in frame)) return
            const request = frame as (typeof sent)[number]
            sent.push(request)
            if (request.method === "session/prompt") return
            const result =
              request.method === "initialize"
                ? { protocolVersion: 1, agentCapabilities: {}, _meta: { caudra: CATALOG } }
                : request.method === "session/new"
                  ? { sessionId: ++sessions === 1 ? SESSION : OTHER }
                  : request.method === MODELS_LIST
                    ? CATALOG
                    : {}
            incoming.enqueue({ jsonrpc: "2.0", id: request.id, result })
          },
        }),
      },
      closed: new Promise<number>(() => undefined),
      close: () => undefined,
    }),
  })
  const push = async (method: string, params: Record<string, unknown>) => {
    incoming.enqueue({ jsonrpc: "2.0", method, params })
    await settled()
  }
  return {
    store,
    memory,
    saved,
    sent,
    push,
    prompts: () => sent.filter((request) => request.method === "session/prompt"),
  }
}

test("drafts and history survive store creation but attachments do not enter storage", async () => {
  const { store, saved, memory } = fixture()
  await store.getState().newSession("/project")
  store.getState().submitDraft(SESSION, draft(FIRST), "queue")
  store.getState().setDraft(SESSION, {
    text: FOLLOWUP,
    attachments: [
      { id: "img", kind: "image", name: "private.png", size: 3, mimeType: "image/png", data: "YWJj" },
    ],
  })
  store.getState().setDraft(OTHER, draft(EDITED))
  const restored = fixture(saved).store.getState()
  expect(restored.drafts[SESSION]).toEqual(draft(FOLLOWUP))
  expect(restored.drafts[OTHER]).toEqual(draft(EDITED))
  expect(restored.promptHistory[SESSION]).toEqual([FIRST])
  expect(memory.get(COMPOSER_STORAGE)).not.toContain("YWJj")
})

test("history deduplicates, bounds entries and recalls in both directions", () => {
  expect(remember([FIRST, FOLLOWUP], FOLLOWUP)).toEqual([FOLLOWUP, FIRST])
  expect(
    remember(
      Array.from({ length: HISTORY_LIMIT }, (_, i) => String(i)),
      FIRST
    )
  ).toHaveLength(HISTORY_LIMIT)
  expect(recall([FOLLOWUP, FIRST], -1, 1)).toEqual({ text: FOLLOWUP, index: 0 })
  expect(recall([FOLLOWUP, FIRST], 0, 1)).toEqual({ text: FIRST, index: 1 })
  expect(recall([FOLLOWUP, FIRST], 0, -1)).toEqual({ text: "", index: -1 })
})

test("unavailable or malformed storage does not prevent composition", () => {
  const { store } = fixture({
    getItem: () => "not json",
    setItem: () => {
      throw new Error("full")
    },
    removeItem: () => undefined,
  })
  store.getState().setDraft(SESSION, draft(FIRST))
  expect(store.getState().drafts[SESSION]).toEqual(draft(FIRST))
  expect(store.getState().draftStorageError).not.toBeNull()
})

test("a full history budget keeps the current draft instead of dropping the session", () => {
  const { store, saved } = fixture()
  store.setState({
    promptHistory: {
      [SESSION]: Array.from({ length: HISTORY_LIMIT }, (_, index) => `${index}${"界".repeat(30_000)}`),
    },
  })
  store.getState().setDraft(SESSION, draft(FIRST))
  const restored = fixture(saved).store.getState()
  expect(restored.drafts[SESSION]).toEqual(draft(FIRST))
  expect(restored.promptHistory[SESSION].length).toBeGreaterThan(0)
  expect(restored.promptHistory[SESSION].length).toBeLessThan(HISTORY_LIMIT)
  expect(store.getState().draftStorageError).toBeNull()
})

test("commands and model updates arrive through ACP", async () => {
  const { store, push } = fixture()
  await store.getState().newSession("/project")
  expect(store.getState().modelCatalog).toEqual(CATALOG)
  await push("session/update", {
    sessionId: SESSION,
    update: { sessionUpdate: "available_commands_update", availableCommands: COMMANDS },
  })
  expect(store.getState().commands[SESSION]).toEqual(COMMANDS)
  await push(MODELS_CHANGED, { ...CATALOG, models: [] })
  expect(store.getState().modelCatalog?.models).toEqual([])
  await store.getState().refreshModels()
  expect(store.getState().modelCatalog).toEqual(CATALOG)
})

test("queue edits and removals affect what reaches ACP after the turn, even in a background session", async () => {
  const { store, prompts, push } = fixture()
  await store.getState().newSession("/project")
  expect(store.getState().submitDraft(SESSION, draft(FIRST), "queue")).toBe(true)
  expect(store.getState().submitDraft(SESSION, draft(FOLLOWUP), "queue")).toBe(true)
  expect(store.getState().submitDraft(SESSION, draft("Remove me"), "queue")).toBe(true)
  const [edit, remove] = store.getState().queuedPrompts[SESSION]
  expect(store.getState().editQueued(SESSION, edit.id, EDITED)).toBe(true)
  store.getState().removeQueued(SESSION, remove.id)
  await settled()
  expect(prompts()).toHaveLength(1)
  await store.getState().newSession("/other")
  const firstId = (prompts()[0].params._meta as { promptId: string }).promptId
  await push(TURN_ENDED, { sessionId: SESSION, promptId: firstId, stopReason: "end_turn" })
  expect(prompts()).toHaveLength(2)
  expect(prompts()[1].params.sessionId).toBe(SESSION)
  expect(prompts()[1].params.prompt).toEqual([{ type: "text", text: EDITED }])
  expect(store.getState().queuedPrompts[SESSION]).toEqual([])
  expect(store.getState().activeSessionId).toBe(OTHER)
})

test("steering sends content blocks immediately and keeps the existing turn", async () => {
  const { store, prompts } = fixture()
  await store.getState().newSession("/project")
  store.getState().submitDraft(SESSION, draft(FIRST), "queue")
  const turn = store.getState().sessions[SESSION].turn
  const image = {
    id: "image",
    kind: "image" as const,
    name: "image.png",
    size: 3,
    mimeType: "image/png",
    data: "YWJj",
  }
  store.getState().submitDraft(SESSION, { text: FOLLOWUP, attachments: [image] }, "steer")
  await settled()
  expect(prompts()).toHaveLength(2)
  expect(prompts()[1].params._meta).toMatchObject({ caudra: { delivery: "steer" } })
  expect(prompts()[1].params.prompt as ContentBlock[]).toContainEqual({
    type: "image",
    data: image.data,
    mimeType: image.mimeType,
  })
  expect(store.getState().sessions[SESSION].turn).toEqual(turn)
  expect(store.getState().drafts[SESSION]).toEqual(EMPTY_DRAFT)
})

test("a turn ending during a queue edit waits for the saved edit", async () => {
  const { store, prompts, push } = fixture()
  await store.getState().newSession("/project")
  store.getState().submitDraft(SESSION, draft(FIRST), "queue")
  store.getState().submitDraft(SESSION, draft(FOLLOWUP), "queue")
  const item = store.getState().queuedPrompts[SESSION][0]
  store.getState().setQueuedEdit(SESSION, item.id, EDITED)
  await settled()
  const promptId = (prompts()[0].params._meta as { promptId: string }).promptId
  await push(TURN_ENDED, { sessionId: SESSION, promptId, stopReason: "end_turn" })
  expect(prompts()).toHaveLength(1)
  store.getState().editQueued(SESSION, item.id, EDITED)
  await settled()
  expect(prompts()).toHaveLength(2)
  expect(prompts()[1].params.prompt).toEqual([{ type: "text", text: EDITED }])
})

test("stop pauses queued work until explicitly resumed", async () => {
  const { store, prompts, push } = fixture()
  await store.getState().newSession("/project")
  store.getState().submitDraft(SESSION, draft(FIRST), "queue")
  store.getState().submitDraft(SESSION, draft(FOLLOWUP), "queue")
  store.getState().stop()
  await settled()
  const promptId = (prompts()[0].params._meta as { promptId: string }).promptId
  await push(TURN_ENDED, { sessionId: SESSION, promptId, stopReason: "cancelled" })
  expect(prompts()).toHaveLength(1)
  expect(store.getState().pausedQueues[SESSION]).toBe(true)
  store.getState().resumeQueue(SESSION)
  await settled()
  expect(prompts()).toHaveLength(2)
  expect(prompts()[1].params.prompt).toEqual([{ type: "text", text: FOLLOWUP }])
})
