import { expect, test } from "bun:test"

import { outboxText, type OutboxEntry } from "@/chat/outbox"
import { OtherServer } from "@/connection/diagnosis"
import { createAppStore, INFO_PATH, type AppStore } from "@/store"
import type { PageLocation } from "@/store/connect"

import { forgetWhenSignedOut } from "./forget-offline"

const PAGE: PageLocation = { protocol: "https:", host: "caudra.test", assign: () => undefined }
const SESSION = "s1"
const PROMPT = "Fix the build."
const SNAPSHOT = JSON.stringify({ version: 1, savedAt: 1, listed: [], transcripts: [] })
const UNAUTHORIZED = 401
const OFFLINE = "Network request failed"

const held: OutboxEntry = {
  sessionId: SESSION,
  promptId: "p1",
  messageId: "m1",
  text: PROMPT,
  content: [{ type: "text", text: PROMPT }],
  draft: { text: PROMPT, attachments: [] },
  createdAt: 1,
  sentOn: null,
}

/** A store whose info answers `info`, with a held prompt and a saved copy, and how many times its files were wiped. */
function storeAnswering(info: () => Promise<Response>): { store: AppStore; wiped: () => number } {
  let wipes = 0
  const store = createAppStore({
    fetch: (path) => (path === INFO_PATH ? info() : new Promise(() => undefined)),
    storage: { getItem: () => "token", setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: queueMicrotask,
    newPromptId: () => "prompt",
    setTimeout: () => () => undefined,
    page: PAGE,
    outbox: { read: () => outboxText([held]), write: () => undefined },
    snapshotCache: { read: () => SNAPSHOT, write: () => undefined },
  })
  forgetWhenSignedOut(store, { wipe: () => void wipes++ })
  return { store, wiped: () => wipes }
}

test("a server that refuses the device wipes what the app kept of it, on disk and in memory", async () => {
  const { store, wiped } = storeAnswering(async () => new Response(null, { status: UNAUTHORIZED }))
  expect(store.getState().outbox).toHaveLength(1)
  expect(store.getState().savedCopy).not.toBeNull()

  await store.getState().refresh()

  expect(store.getState().connection).toBe("signed-out")
  expect(wiped()).toBe(1)
  expect(store.getState().outbox).toEqual([])
  expect(store.getState().savedCopy).toBeNull()
})

test.each([
  ["a server the app cannot reach", () => new TypeError(OFFLINE), "unreachable"],
  ["a 401 from an address that did not prove the paired server", () => new OtherServer(), "other-server"],
] as const)("%s keeps what the app kept of it", async (_case, failure, diagnosis) => {
  const { store, wiped } = storeAnswering(() => Promise.reject(failure()))

  await store.getState().refresh()

  expect(store.getState()).toMatchObject({ connection: "unreachable", connectionFailure: diagnosis })
  expect(wiped()).toBe(0)
  expect(store.getState().outbox).toHaveLength(1)
  expect(store.getState().savedCopy).not.toBeNull()
})
