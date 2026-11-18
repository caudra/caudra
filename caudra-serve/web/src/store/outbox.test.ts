import { expect, test } from "bun:test"

import { OUTBOX_BYTES, OUTBOX_FULL, type StoredText } from "@/chat/outbox"
import { emptySession } from "@/chat/reducer"
import { createAppStore, sendRefusal, type AppStore } from "@/store"
import { OUTBOX_UNSAVED } from "@/store/chat-runtime"
import { TEST_PAGE } from "@/test/page"

const SESSION = "s1"
const DISK_FULL = "No space left on device"
const PROMPT = "Fix the build."
const IMAGE_BYTES = Math.floor(OUTBOX_BYTES / 4.4)

function memoryFile(): StoredText & { writes: string[] } {
  const writes: string[] = []
  return { writes, read: () => writes.at(-1) ?? null, write: (text) => void writes.push(text) }
}

function quietStore(outbox: StoredText): AppStore {
  return createAppStore({
    fetch: () => new Promise(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: queueMicrotask,
    newPromptId: () => "prompt",
    setTimeout: () => () => undefined,
    page: TEST_PAGE,
    outbox,
  })
}

test("a prompt sent before the chat connects is saved before the page shows it, and a new store holds it again", () => {
  const file = memoryFile()
  const store = quietStore(file)
  store.getState().openSaved({ ...emptySession(SESSION, "/proj"), readiness: "ready" })
  let shownWhenSaved = -1
  file.write = (text) => {
    shownWhenSaved = store.getState().outbox.length
    file.writes.push(text)
  }

  expect(store.getState().submitDraft(SESSION, { text: PROMPT, attachments: [] }, "queue")).toBe(true)

  expect(shownWhenSaved).toBe(0)
  expect(store.getState().outbox.map((entry) => entry.text)).toEqual([PROMPT])
  expect(store.getState().drafts[SESSION]?.text).toBe("")
  expect(quietStore(file).getState().outbox).toMatchObject([{ sessionId: SESSION, text: PROMPT, sentOn: null }])
})

test("a prompt past what the outbox holds is refused and stays in the composer", () => {
  const store = quietStore(memoryFile())
  store.getState().openSaved({ ...emptySession(SESSION, "/proj"), readiness: "ready" })
  const image = (id: string) => ({ id, name: "shot.png", size: IMAGE_BYTES, kind: "image" as const, mimeType: "image/png", data: "a".repeat(IMAGE_BYTES) })
  const draft = (id: string) => ({ text: PROMPT, attachments: [image(id)] })
  for (const id of ["1", "2", "3", "4"]) expect(store.getState().submitDraft(SESSION, draft(id), "queue")).toBe(true)

  expect(sendRefusal(store.getState(), SESSION, draft("5"))).toBe(OUTBOX_FULL)
  expect(store.getState().submitDraft(SESSION, draft("5"), "queue")).toBe(false)
  expect(store.getState().outbox).toHaveLength(4)
})

test("a prompt the device cannot save is not taken: it stays in the composer and the store says why", () => {
  const file = memoryFile()
  file.write = () => {
    throw new Error(DISK_FULL)
  }
  const store = quietStore(file)
  store.getState().openSaved({ ...emptySession(SESSION, "/proj"), readiness: "ready" })
  store.getState().setDraft(SESSION, { text: PROMPT, attachments: [] })

  expect(store.getState().submitDraft(SESSION, { text: PROMPT, attachments: [] }, "queue")).toBe(false)

  expect(store.getState().outbox).toEqual([])
  expect(store.getState().drafts[SESSION]?.text).toBe(PROMPT)
  expect(store.getState().outboxError).toBe(OUTBOX_UNSAVED)
})

test.each(["editHeld", "cancelHeld"] as const)("%s the device cannot save keeps the waiting prompt, and the next saved change clears the error", (action) => {
  const file = memoryFile()
  const store = quietStore(file)
  store.getState().openSaved({ ...emptySession(SESSION, "/proj"), readiness: "ready" })
  store.getState().submitDraft(SESSION, { text: PROMPT, attachments: [] }, "queue")
  const write = file.write
  file.write = () => {
    throw new Error(DISK_FULL)
  }

  store.getState()[action](store.getState().outbox[0]!.messageId)

  expect(store.getState().outbox.map((entry) => entry.text)).toEqual([PROMPT])
  expect(store.getState().drafts[SESSION]?.text).toBe("")
  expect(store.getState().outboxError).toBe(OUTBOX_UNSAVED)
  file.write = write
  store.getState()[action](store.getState().outbox[0]!.messageId)
  expect(store.getState().outbox).toEqual([])
  expect(store.getState().outboxError).toBeNull()
})

test("Edit puts a waiting prompt back in the composer", () => {
  const store = quietStore(memoryFile())
  store.getState().openSaved({ ...emptySession(SESSION, "/proj"), readiness: "ready" })
  store.getState().submitDraft(SESSION, { text: PROMPT, attachments: [] }, "queue")

  store.getState().editHeld(store.getState().outbox[0]!.messageId)

  expect(store.getState().outbox).toEqual([])
  expect(store.getState().drafts[SESSION]?.text).toBe(PROMPT)
})
