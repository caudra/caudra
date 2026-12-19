import { expect, test } from "bun:test"
import type { AnyMessage, ContentBlock } from "@agentclientprotocol/sdk"

import { TEST_PAGE } from "@/test/page"
import { PLAN_CHOICE_CODE, PLAN_CHOICE_FEATURE, PLAN_CHOICE_KIND } from "@/acp/controls"
import { SILENT } from "@/lib/notifier"
import { MODELS_CHANGED, MODELS_LIST, TURN_ENDED } from "@/acp/wire"
import {
  EMPTY_DRAFT,
  MAX_ATTACHMENT_BYTES,
  MAX_CONTEXT_BYTES,
  MAX_TEXT_BYTES,
  contextAttachment,
  textAttachment,
  type Draft
} from "@/composer/draft"
import { emptySession, itemsOf, reduce } from "@/chat/reducer"
import { insecureOrigin } from "@/test/insecure"
import { CD_ALONE_TEXT, CD_BUSY_TEXT, sendRefusal } from "@/store/composer"
import { promptBlocks } from "@/composer/draft"
import { pasteLabel, type Paste } from "@/composer/pastes"
import {
  COMPOSER_STORAGE,
  ADDED_TO_STASH,
  controlsOf,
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
  const messages: string[] = []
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
  const replies = new Map<string, unknown>()
  let incoming: ReadableStreamDefaultController<AnyMessage>
  let sessions = 0
  const store = createAppStore({
    notify: { ...SILENT, message: (text) => messages.push(text) },
    page: TEST_PAGE,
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
            if (!("method" in frame) || !("id" in frame)) return
            const request = frame as (typeof sent)[number]
            sent.push(request)
            if (request.method === "session/prompt") return
            const result = replies.has(request.method)
              ? replies.get(request.method)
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
    messages,
    refusePlan: (id: number) => incoming.enqueue({ jsonrpc: "2.0", id, error: { code: PLAN_CHOICE_CODE, message: PLAN_CHOICE_KIND, data: { kind: PLAN_CHOICE_KIND } } }),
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

test("inline review pastes survive reload in attachment order while ordinary pastes stay out of storage", () => {
  const { store, saved } = fixture()
  const inline = { ...textAttachment(FIRST), inline: true as const, name: "Review" }
  const quote = contextAttachment({ label: "Reply", text: FOLLOWUP })
  store.getState().setDraft(SESSION, { text: EDITED, attachments: [inline, quote, textAttachment("unsaved paste")] })
  const restored = fixture(saved).store.getState().drafts[SESSION]
  expect(restored.attachments.map((item) => item.kind)).toEqual(["text", "context"])
  expect(restored.attachments[0]).toMatchObject({ name: inline.name, text: FIRST, inline: true })
  expect(promptBlocks(restored)).toEqual(promptBlocks({ text: EDITED, attachments: [inline, quote] }))
})

test("legacy quotes still load and oversized persisted inline pastes are refused", () => {
  const { saved } = fixture()
  saved.setItem(COMPOSER_STORAGE, JSON.stringify({ [SESSION]: { text: FIRST, contexts: [{ label: "Reply", text: FOLLOWUP }], history: [] } }))
  expect(fixture(saved).store.getState().drafts[SESSION].attachments[0]).toMatchObject({ kind: "context", text: FOLLOWUP })
  saved.setItem(COMPOSER_STORAGE, JSON.stringify({ [SESSION]: { text: FIRST, attachments: [{ kind: "text", name: "Review", text: "x".repeat(MAX_TEXT_BYTES), inline: true }], history: [] } }))
  expect(fixture(saved).store.getState().drafts[SESSION]).toBeUndefined()
})

test("a quote joins the draft on a page served over plain HTTP", async () => {
  const { store } = fixture()
  expect(await insecureOrigin(() => store.getState().addContext(SESSION, { label: "Reply", text: FIRST }))).toBe(true)
  expect(store.getState().drafts[SESSION].attachments.map((item) => item.name)).toEqual(["Reply"])
})

test("attachments added together join the draft together or not at all", () => {
  const { store } = fixture()
  const image = (id: string, size: number) =>
    ({ id, kind: "image", name: `${id}.png`, size, mimeType: "image/png", data: "YWJj" }) as const
  const chip = contextAttachment({ label: "Screenshot elements", text: "x".repeat(100) })
  store.getState().setDraft(SESSION, { text: "", attachments: [image("held", MAX_ATTACHMENT_BYTES - 150)] })
  const names = () => store.getState().drafts[SESSION].attachments.map((item) => item.name)
  expect(store.getState().addAttachments(SESSION, [image("shot", 100), chip])).toBe(false)
  expect(names()).toEqual(["held.png"])
  expect(store.getState().addAttachments(SESSION, [image("shot", 40)])).toBe(true)
  expect(names()).toEqual(["held.png", "shot.png"])
})

test("an attachment is replaced in place, unless the draft would be refused or no longer has it", () => {
  const { store } = fixture()
  const image = (id: string, size: number) =>
    ({ id, kind: "image", name: `${id}.png`, size, mimeType: "image/png", data: "YWJj" }) as const
  store.getState().setDraft(SESSION, { text: "", attachments: [image("first", 10), image("second", 10)] })
  const sizes = () => store.getState().drafts[SESSION].attachments.map((item) => [item.id, item.size])
  expect(store.getState().updateAttachment(SESSION, image("first", 20))).toBe(true)
  expect(sizes()).toEqual([["first", 20], ["second", 10]])
  expect(store.getState().updateAttachment(SESSION, image("first", MAX_ATTACHMENT_BYTES))).toBe(false)
  expect(store.getState().updateAttachment(SESSION, image("gone", 5))).toBe(false)
  expect(sizes()).toEqual([["first", 20], ["second", 10]])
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

test("/continue starts a turn without an optimistic message and cannot steer or queue", async () => {
  const { store, prompts, push } = fixture()
  await store.getState().newSession("/project")
  const command = draft("/continue ")
  const submit = () => store.getState().submitDraft(SESSION, command, "queue")
  expect(submit()).toBe(false)
  const availableCommands = [{ name: "continue", description: "Resume", _meta: { caudra: { continuation: true } } }]
  await push("session/update", { sessionId: SESSION, update: { sessionUpdate: "available_commands_update", availableCommands } })
  expect(store.getState().submitDraft(SESSION, draft("/continue extra"), "queue")).toBe(false)
  expect(store.getState().submitDraft(SESSION, { ...command, attachments: [textAttachment(FIRST)] }, "queue")).toBe(false)
  expect(submit()).toBe(true)
  expect(store.getState().sessions[SESSION].turn).not.toBeNull()
  expect(itemsOf(store.getState().sessions[SESSION])).toEqual([])
  expect(submit()).toBe(false)
  expect(store.getState().submitDraft(SESSION, command, "steer")).toBe(false)
  await settled()
  expect(prompts()).toHaveLength(1)
  expect(prompts()[0].params.prompt).toEqual([{ type: "text", text: command.text }])
})

test("an older server's custom /continue still sends a user message", async () => {
  const { store, push } = fixture()
  await store.getState().newSession("/project")
  const availableCommands = [{ name: "continue", description: "Custom", _meta: { caudra: { custom: true } } }]
  await push("session/update", { sessionId: SESSION, update: { sessionUpdate: "available_commands_update", availableCommands } })
  expect(store.getState().submitDraft(SESSION, draft("/continue"), "queue")).toBe(true)
  expect(itemsOf(store.getState().sessions[SESSION])[0]).toMatchObject({ role: "user", text: "/continue" })
})

test("/cd the session offers goes alone while it idles, without an optimistic message", async () => {
  const { store, prompts, push } = fixture()
  await store.getState().newSession("/project")
  const command = draft("/cd src")
  const availableCommands = [{ name: "cd", description: "Change working directory" }]
  await push("session/update", { sessionId: SESSION, update: { sessionUpdate: "available_commands_update", availableCommands } })
  expect(sendRefusal(store.getState(), SESSION, { ...command, attachments: [textAttachment(FIRST)] })).toBe(CD_ALONE_TEXT)
  expect(store.getState().submitDraft(SESSION, command, "queue")).toBe(true)
  expect(itemsOf(store.getState().sessions[SESSION])).toEqual([])
  expect(sendRefusal(store.getState(), SESSION, command)).toBe(CD_BUSY_TEXT)
  expect(store.getState().submitDraft(SESSION, command, "steer")).toBe(false)
  await settled()
  expect(prompts()).toHaveLength(1)
  expect(prompts()[0].params.prompt).toEqual([{ type: "text", text: command.text }])
})

test("/cd a session does not offer is a prompt", async () => {
  const { store } = fixture()
  await store.getState().newSession("/project")
  expect(store.getState().submitDraft(SESSION, draft("/cd src"), "queue")).toBe(true)
  expect(itemsOf(store.getState().sessions[SESSION])[0]).toMatchObject({ role: "user", text: "/cd src" })
})

test("queued prompts go to ACP at once and wait in the server's queue", async () => {
  const { store, prompts, push } = fixture()
  await store.getState().newSession("/project")
  expect(store.getState().submitDraft(SESSION, draft(FIRST), "queue")).toBe(true)
  expect(store.getState().submitDraft(SESSION, draft(FOLLOWUP), "queue")).toBe(true)
  await settled()
  expect(prompts()).toHaveLength(2)
  expect(prompts()[1].params._meta).toMatchObject({
    caudra: { delivery: "queue", messageId: expect.any(String) }
  })
  await store.getState().newSession("/other")
  const firstId = (prompts()[0].params._meta as { promptId: string }).promptId
  await push(TURN_ENDED, { sessionId: SESSION, promptId: firstId, stopReason: "end_turn" })
  expect(prompts()).toHaveLength(2)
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

test("stop leaves the queue to the server rather than resending it", async () => {
  const { store, prompts, push } = fixture()
  await store.getState().newSession("/project")
  store.getState().submitDraft(SESSION, draft(FIRST), "queue")
  store.getState().submitDraft(SESSION, draft(FOLLOWUP), "queue")
  await settled()
  store.getState().stop(SESSION)
  await settled()
  const promptId = (prompts()[0].params._meta as { promptId: string }).promptId
  await push(TURN_ENDED, { sessionId: SESSION, promptId, stopReason: "cancelled" })
  expect(prompts()).toHaveLength(2)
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
  expect(itemsOf(store.getState().sessions[SESSION])[0].key).toBe(`user:${messageId}`)
  expect(itemsOf(replay)[0].key).toBe(itemsOf(store.getState().sessions[SESSION])[0].key)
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
  expect(itemsOf(store.getState().sessions[SESSION])).toEqual([])
  expect(store.getState().drafts[SESSION].text).toBe(FOLLOWUP)
  replies.set("_caudra/session/rewind", { prompt: blocks })
  await store.getState().rewindPrompt(SESSION, meta.caudra.messageId)
  expect(promptBlocks(store.getState().drafts[SESSION])).toEqual(blocks)
})

test("model favourites update across clients", async () => {
  const { store, replies, push, sent } = fixture()
  await store.getState().newSession("/project")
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

test("rewind during a queued edit replaces the composer, not the waiting entry", async () => {
  const { store, replies } = fixture()
  await store.getState().newSession("/project")
  const item = { id: 1, lane: "queue" as const, summary: FOLLOWUP, editing: false, controller: null, messageId: null }
  store.getState().patchControls(SESSION, { queue: { revision: 1, delivery: "separate", items: [item] } })
  await store.getState().editQueued(SESSION, item.id)
  expect(store.getState().drafts[SESSION].text).toBe(FOLLOWUP)
  replies.set("_caudra/session/rewind", { prompt: [{ type: "text", text: FIRST }] })
  await store.getState().rewindPrompt(SESSION, "msg_01h455vb4pex5vsknk084sn02q")
  expect(controlsOf(store.getState(), SESSION)).toMatchObject({ queueEdit: null, queue: { items: [item] } })
  expect(store.getState().drafts[SESSION].text).toBe(FIRST)
})

test.each([false, true])("a Plan refusal returns its draft to the stash and choosing Plan silently takes it back (already removed: %s)", async (removed) => {
  const { store, prompts, messages, refusePlan } = fixture()
  await store.getState().newSession("/project")
  store.getState().patchControls(SESSION, { features: [PLAN_CHOICE_FEATURE] })
  expect(store.getState().submitDraft(SESSION, draft(FIRST), "queue")).toBe(true)
  await settled()
  store.getState().patchControls(SESSION, { queueEdit: { id: 1, messageId: null, stash: draft(FOLLOWUP) } })
  store.getState().setDraft(SESSION, draft(EDITED))
  refusePlan(prompts()[0].id)
  await settled()
  const stash = () => controlsOf(store.getState(), SESSION).queueEdit!.stash
  expect(stash().text).toBe(`${FOLLOWUP}\n${FIRST}`)
  expect(store.getState().drafts[SESSION].text).toBe(EDITED)
  expect(messages).toEqual([ADDED_TO_STASH])
  if (removed) store.getState().updateOutsideDraft(SESSION, () => draft(FOLLOWUP), { quiet: true })
  const before = stash()
  store.getState().choosePlan(SESSION, "queue")
  await settled()
  expect(prompts()).toHaveLength(2)
  expect(stash().text).toBe(FOLLOWUP)
  if (removed) expect(stash()).toBe(before)
  expect(store.getState().drafts[SESSION].text).toBe(EDITED)
  expect(messages).toEqual([ADDED_TO_STASH])
})

const PASTE: Paste = { id: 2, text: "one\ntwo\nthree" }
const ORPHAN: Paste = { id: 1, text: "gone\nfrom\nthe draft" }
const CHIPPED: Draft = { text: `${FIRST} ${pasteLabel(PASTE)}`, attachments: [], pastes: [ORPHAN, PASTE] }
const EXPANDED = `${FIRST} ${PASTE.text}`

test("paste chips survive store creation without the pastes no label shows", () => {
  const { store, saved, memory } = fixture()
  store.getState().setDraft(SESSION, CHIPPED)
  expect(fixture(saved).store.getState().drafts[SESSION]).toEqual({ ...CHIPPED, pastes: [PASTE] })
  expect(memory.get(COMPOSER_STORAGE)).not.toContain("gone")
})

test.each([
  ["missing", undefined],
  ["not a list", "pasted"],
  ["with a bad id", [{ id: "2", text: PASTE.text }]]
])("pastes %s restore the draft with its labels as prose", (_, pastes) => {
  const { saved } = fixture()
  saved.setItem(COMPOSER_STORAGE, JSON.stringify({ [SESSION]: { text: CHIPPED.text, pastes, history: [FIRST] } }))
  const restored = fixture(saved).store.getState()
  expect(promptBlocks(restored.drafts[SESSION])).toEqual([{ type: "text", text: CHIPPED.text }])
  expect(restored.promptHistory[SESSION]).toEqual([FIRST])
})

const HALF: Paste = { id: 1, text: `${"x".repeat(MAX_TEXT_BYTES / 2)}\n\n` }

test.each([
  ["once", `${FIRST} ${pasteLabel(HALF)}`, true],
  ["as often as its chips show it", `${FIRST} ${pasteLabel(HALF)} ${pasteLabel(HALF)}`, false]
])("a saved paste counts toward the text budget %s", (_, text, loads) => {
  const { saved } = fixture()
  saved.setItem(COMPOSER_STORAGE, JSON.stringify({ [SESSION]: { text, pastes: [HALF], history: [] } }))
  expect(fixture(saved).store.getState().drafts[SESSION] !== undefined).toBe(loads)
})

test("a draft whose chips pass the text budget saves its history and its text without them, and says so", async () => {
  const { store, saved } = fixture()
  await store.getState().newSession("/project")
  store.getState().submitDraft(SESSION, draft(FIRST), "queue")
  const text = `${FOLLOWUP} ${pasteLabel(HALF)} ${pasteLabel(HALF)}`
  store.getState().setDraft(SESSION, { text, attachments: [], pastes: [HALF] })

  const restored = fixture(saved).store.getState()
  expect([restored.drafts[SESSION], restored.promptHistory[SESSION]]).toEqual([draft(text), [FIRST]])
  expect(store.getState().draftStorageError).not.toBeNull()
})

test("a draft with chips sends its expanded text with where each chip lies, and remembers the text", async () => {
  const { store, prompts } = fixture()
  await store.getState().newSession("/project")
  expect(store.getState().submitDraft(SESSION, CHIPPED, "queue")).toBe(true)
  await settled()
  const pasteRanges = [{ start: FIRST.length + 1, end: EXPANDED.length }]
  expect(prompts()[0].params.prompt).toEqual([{ type: "text", text: EXPANDED, _meta: { caudra: { pasteRanges } } }])
  expect(store.getState().promptHistory[SESSION]).toEqual([EXPANDED])
})
