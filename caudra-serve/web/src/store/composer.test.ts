import { expect, test } from "bun:test"
import type { AnyMessage, ContentBlock } from "@agentclientprotocol/sdk"

import { MODELS_CHANGED, MODELS_LIST, TURN_ENDED } from "@/acp/wire"
import { EMPTY_DRAFT, MAX_CONTEXT_BYTES, type Draft } from "@/composer/draft"
import { changeQueue, type QueueItem, type QueueChange } from "@/acp/composer"
import { emptySession, reduce } from "@/chat/reducer"
import { promptBlocks } from "@/composer/draft"
import {
  COMPOSER_STORAGE,
  HISTORY_LIMIT,
  createAppStore,
  recall,
  remember,
  type TokenStorage
} from "@/store"

const SESSION = "composer-session"
const OTHER = "other-session"
const FIRST = "First prompt"
const FOLLOWUP = "Follow-up prompt"
const EDITED = "Edited follow-up"
const CATALOG = {
  defaultModel: "p/m",
  models: [{ id: "p/m", name: "Model", provider: "p", contextWindow: 128000, efforts: ["high"], fast: false }]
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
    }
  }
  const sent: { id: number; method: string; params: Record<string, unknown> }[] = []
  let queue: QueueItem[] = []
  const replies = new Map<string, unknown>()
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
          }
        }),
        writable: new WritableStream<AnyMessage>({
          write: (frame) => {
            if (!("method" in frame)) return
            if (frame.method === "session/cancel") {
              queue = []
              incoming.enqueue({
                jsonrpc: "2.0",
                method: "_caudra/queue/changed",
                params: { sessionId: SESSION, items: queue }
              })
            }
            if (!("id" in frame)) return
            const request = frame as (typeof sent)[number]
            sent.push(request)
            if (request.method === "session/prompt") {
              const meta = request.params._meta as { promptId: string; caudra?: { delivery?: string } }
              if (meta.caudra?.delivery === "queue") {
                queue = [
                  ...queue,
                  { promptId: meta.promptId, prompt: request.params.prompt as ContentBlock[] }
                ]
                incoming.enqueue({
                  jsonrpc: "2.0",
                  method: "_caudra/queue/changed",
                  params: { sessionId: SESSION, items: queue }
                })
              }
              return
            }
            if (["edit", "move", "remove"].some((kind) => request.method === `_caudra/queue/${kind}`)) {
              queue = changeQueue(queue, {
                kind: request.method.split("/").at(-1),
                ...request.params
              } as QueueChange)
              incoming.enqueue({
                jsonrpc: "2.0",
                method: "_caudra/queue/changed",
                params: { sessionId: SESSION, items: queue }
              })
            }
            const result = replies.has(request.method)
              ? replies.get(request.method)
              : request.method === "_caudra/queue/list"
                ? { items: queue }
                : request.method === "initialize"
                  ? { protocolVersion: 1, agentCapabilities: {}, _meta: { caudra: CATALOG } }
                  : request.method === "session/new"
                    ? { sessionId: ++sessions === 1 ? SESSION : OTHER }
                    : request.method === MODELS_LIST
                      ? CATALOG
                      : {}
            incoming.enqueue({ jsonrpc: "2.0", id: request.id, result })
          }
        })
      },
      closed: new Promise<number>(() => undefined),
      close: () => undefined
    })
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
    replies,
    push,
    prompts: () => sent.filter((request) => request.method === "session/prompt")
  }
}

test("drafts and history survive store creation but attachments do not enter storage", async () => {
  const { store, saved, memory } = fixture()
  await store.getState().newSession("/project")
  store.getState().submitDraft(SESSION, draft(FIRST), "queue")
  store.getState().setDraft(SESSION, {
    text: FOLLOWUP,
    attachments: [
      { id: "img", kind: "image", name: "private.png", size: 3, mimeType: "image/png", data: "YWJj" }
    ]
  })
  store.getState().setDraft(OTHER, draft(EDITED))
  const restored = fixture(saved).store.getState()
  expect(restored.drafts[SESSION]).toEqual(draft(FOLLOWUP))
  expect(restored.drafts[OTHER]).toEqual(draft(EDITED))
  expect(restored.promptHistory[SESSION]).toEqual([FIRST])
  expect(memory.get(COMPOSER_STORAGE)).not.toContain("YWJj")
})

test("quotes join the draft once, survive store creation and are refused past their limit", () => {
  const { store, saved } = fixture()
  const reply = { label: "Reply", text: FIRST, source: { kind: "selection" as const } }
  const file = { label: "src/a.ts:2", text: FOLLOWUP, source: { kind: "file" as const, uri: "src/a.ts", line: 2 } }
  expect(store.getState().addContext(SESSION, reply)).toBe(true)
  expect(store.getState().addContext(SESSION, reply)).toBe(true)
  expect(store.getState().addContext(SESSION, file)).toBe(true)
  expect(store.getState().addContext(SESSION, { label: "Reply", text: " \n" })).toBe(false)
  expect(store.getState().addContext(SESSION, { label: "Reply", text: "a".repeat(MAX_CONTEXT_BYTES + 1) })).toBe(false)
  const quotes = (state: ReturnType<typeof store.getState>) =>
    state.drafts[SESSION].attachments.map((item) =>
      item.kind === "context" ? { label: item.name, text: item.text, source: item.source } : null
    )
  expect(quotes(store.getState())).toEqual([reply, file])
  expect(quotes(fixture(saved).store.getState())).toEqual([reply, file])
  expect(store.getState().draftStorageError).toBeNull()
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
    removeItem: () => undefined
  })
  store.getState().setDraft(SESSION, draft(FIRST))
  expect(store.getState().drafts[SESSION]).toEqual(draft(FIRST))
  expect(store.getState().draftStorageError).not.toBeNull()
})

test("a full history budget keeps the current draft instead of dropping the session", () => {
  const { store, saved } = fixture()
  store.setState({
    promptHistory: {
      [SESSION]: Array.from({ length: HISTORY_LIMIT }, (_, index) => `${index}${"界".repeat(30_000)}`)
    }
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
    update: { sessionUpdate: "available_commands_update", availableCommands: COMMANDS }
  })
  expect(store.getState().commands[SESSION]).toEqual(COMMANDS)
  await push(MODELS_CHANGED, { ...CATALOG, models: [] })
  expect(store.getState().modelCatalog?.models).toEqual([])
  await store.getState().refreshModels()
  expect(store.getState().modelCatalog).toEqual(CATALOG)
})

test("queued prompts go to ACP at once and edits reconcile with the shared queue", async () => {
  const { store, prompts, push } = fixture()
  await store.getState().newSession("/project")
  expect(store.getState().submitDraft(SESSION, draft(FIRST), "queue")).toBe(true)
  expect(store.getState().submitDraft(SESSION, draft(FOLLOWUP), "queue")).toBe(true)
  expect(store.getState().submitDraft(SESSION, draft("Remove me"), "queue")).toBe(true)
  await settled()
  const [edit, remove] = store.getState().queuedPrompts[SESSION]
  await store
    .getState()
    .mutateQueue(SESSION, { kind: "edit", promptId: edit.promptId, prompt: [{ type: "text", text: EDITED }] })
  await store.getState().mutateQueue(SESSION, { kind: "remove", promptId: remove.promptId })
  expect(prompts()).toHaveLength(3)
  expect(prompts()[1].params._meta).toMatchObject({
    caudra: { delivery: "queue", messageId: expect.any(String) }
  })
  expect(store.getState().queuedPrompts[SESSION]).toEqual([
    { ...edit, prompt: [{ type: "text", text: EDITED }] }
  ])
  await store.getState().newSession("/other")
  const firstId = (prompts()[0].params._meta as { promptId: string }).promptId
  await push(TURN_ENDED, { sessionId: SESSION, promptId: firstId, stopReason: "end_turn" })
  expect(prompts()).toHaveLength(3)
  await push("_caudra/queue/changed", { sessionId: SESSION, items: [] })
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
    data: "YWJj"
  }
  store.getState().submitDraft(SESSION, { text: FOLLOWUP, attachments: [image] }, "steer")
  await settled()
  expect(prompts()).toHaveLength(2)
  expect(prompts()[1].params._meta).toMatchObject({ caudra: { delivery: "steer" } })
  expect(prompts()[1].params.prompt as ContentBlock[]).toContainEqual({
    type: "image",
    data: image.data,
    mimeType: image.mimeType
  })
  expect(store.getState().sessions[SESSION].turn).toEqual(turn)
  expect(store.getState().drafts[SESSION]).toEqual(EMPTY_DRAFT)
})

test("queue snapshots from another tab replace optimistic edits and a stale failure cannot restore removed work", async () => {
  const { store, push } = fixture()
  await store.getState().newSession("/project")
  store.getState().submitDraft(SESSION, draft(FIRST), "queue")
  store.getState().submitDraft(SESSION, draft(FOLLOWUP), "queue")
  await settled()
  const item = store.getState().queuedPrompts[SESSION][0]
  let reject!: (reason: Error) => void
  store.setState({
    changeServerQueue: () =>
      new Promise((_, fail) => {
        reject = fail
      }),
    refreshQueue: async () => undefined
  })
  const pending = store
    .getState()
    .mutateQueue(SESSION, { kind: "edit", promptId: item.promptId, prompt: [{ type: "text", text: EDITED }] })
  expect(store.getState().queuedPrompts[SESSION][0].prompt).toEqual([{ type: "text", text: EDITED }])
  await push("_caudra/queue/changed", { sessionId: SESSION, items: [] })
  const refusal = "The prompt has already started."
  reject(new Error(refusal))
  await expect(pending).rejects.toThrow(refusal)
  expect(store.getState().queuedPrompts[SESSION]).toEqual([])
})

test("stop clears the server queue rather than leaving a resumable local queue", async () => {
  const { store, prompts, push } = fixture()
  await store.getState().newSession("/project")
  store.getState().submitDraft(SESSION, draft(FIRST), "queue")
  store.getState().submitDraft(SESSION, draft(FOLLOWUP), "queue")
  await settled()
  expect(store.getState().queuedPrompts[SESSION]).toHaveLength(1)
  store.getState().stop()
  await settled()
  const promptId = (prompts()[0].params._meta as { promptId: string }).promptId
  await push(TURN_ENDED, { sessionId: SESSION, promptId, stopReason: "cancelled" })
  expect(prompts()).toHaveLength(2)
  expect(store.getState().queuedPrompts[SESSION]).toEqual([])
})

test("sent prompts and their replay use the same message key for Edit", async () => {
  const { store, prompts } = fixture()
  await store.getState().newSession("/project")
  store.getState().submitDraft(SESSION, draft(FIRST), "queue")
  await settled()
  const { messageId } = (prompts()[0].params._meta as { caudra: { messageId: string } }).caudra
  const replay = reduce(emptySession(SESSION, "/project"), [
    {
      type: "update",
      update: { sessionUpdate: "user_message_chunk", content: { type: "text", text: FIRST }, messageId }
    }
  ])
  expect(store.getState().sessions[SESSION].items[0].key).toBe(`user:${messageId}`)
  expect(replay.items[0].key).toBe(store.getState().sessions[SESSION].items[0].key)
})

test("rewind removes the shared timeline tail and refills only the requesting tab's draft", async () => {
  const { store, prompts, replies, push } = fixture()
  await store.getState().newSession("/project")
  store.getState().submitDraft(SESSION, draft(FIRST), "queue")
  await settled()
  const meta = prompts()[0].params._meta as { promptId: string; caudra: { messageId: string } }
  await push(TURN_ENDED, { sessionId: SESSION, promptId: meta.promptId, stopReason: "end_turn" })
  const blocks: ContentBlock[] = [
    { type: "text", text: FIRST },
    { type: "image", data: "YWJj", mimeType: "image/png" },
    { type: "resource_link", uri: "file:///project/main.rs", name: "main.rs" }
  ]
  store.getState().setDraft(SESSION, draft(FOLLOWUP))
  await push("_caudra/session/rewound", { sessionId: SESSION, messageId: meta.caudra.messageId })
  expect(store.getState().sessions[SESSION].items).toEqual([])
  expect(store.getState().drafts[SESSION].text).toBe(FOLLOWUP)
  replies.set("_caudra/session/rewind", { prompt: blocks })
  await store.getState().rewindPrompt(SESSION, meta.caudra.messageId)
  expect(promptBlocks(store.getState().drafts[SESSION])).toEqual(blocks)
})

test("refresh lists the server queue and model favourites update across clients", async () => {
  const { store, replies, push, sent } = fixture()
  await store.getState().newSession("/project")
  const items: QueueItem[] = [{ promptId: "queued", prompt: [{ type: "text", text: FOLLOWUP }] }]
  replies.set("_caudra/queue/list", { items })
  await store.getState().refreshQueue(SESSION)
  await settled()
  expect(store.getState().queuedPrompts[SESSION]).toEqual(items)
  const starred = { ...CATALOG, models: [{ ...CATALOG.models[0], favorite: true }] }
  replies.set("_caudra/models/favorite", starred)
  await store.getState().favoriteModel("p/m", true)
  expect(sent.find((request) => request.method === "_caudra/models/favorite")?.params).toEqual({
    modelId: "p/m",
    favorite: true
  })
  expect(store.getState().modelCatalog).toEqual(starred)
  await push(MODELS_CHANGED, CATALOG)
  expect(store.getState().modelCatalog).toEqual(CATALOG)
})
