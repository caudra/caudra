import { expect, test } from "bun:test"

import { createAppStore } from "@/store"
import { MESSAGING } from "@/store/messaging"
import type { Fetch } from "@/store/shell"
import { TEST_PAGE } from "@/test/page"

const TOPIC = "build.failed"
const STATUS = `${MESSAGING}/status`
const SETUP = { facts: { hub: {} } }
const SNAPSHOT = { topics: [], groups: [], participants: [{ topics: [TOPIC, "ci.*"] }], unread: 2, paused: false }

function store(fetch: Fetch) {
  return createAppStore({
    page: TEST_PAGE,
    fetch,
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: flush => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
}

test("a delayed refresh cannot replace a newer snapshot", async () => {
  const gate = Promise.withResolvers<Response>()
  let first = true
  const hub = store(async path => {
    if (path === STATUS) return Response.json(SETUP)
    if (path !== MESSAGING) return Response.json([])
    if (!first) return Response.json(SNAPSHOT)
    first = false
    return gate.promise
  })
  const late = hub.getState().refreshMessaging()
  await hub.getState().refreshMessaging()
  gate.resolve(Response.json({ ...SNAPSHOT, unread: 0 }))
  await late
  expect(hub.getState().messaging.data?.unread).toBe(SNAPSHOT.unread)
  expect(hub.getState().messaging.data?.topics.map(topic => topic.name)).toEqual([TOPIC])
})

test("a split invalidation event refreshes the snapshot once, without consuming external events", async () => {
  const stream = new ReadableStream({ start(controller) {
    for (const part of [": keep-alive\n\n", "event: messaging\nda", "ta: changed\n\n"]) controller.enqueue(new TextEncoder().encode(part))
    controller.close()
  } })
  const paths: string[] = []
  const hub = store(async path => {
    paths.push(path)
    if (path === STATUS) return Response.json(SETUP)
    if (path.endsWith("/events")) return new Response(stream)
    return Response.json(path === MESSAGING ? SNAPSHOT : [])
  })
  await hub.getState().watchMessaging(new AbortController().signal)
  expect(paths).toEqual([`${MESSAGING}/events`, MESSAGING, "/api/agents", STATUS])
})

test("the directory includes every page even when discovery would stop", async () => {
  const hub = store(async path => {
    if (path === STATUS) return Response.json(SETUP)
    if (path === MESSAGING) return Response.json({ ...SNAPSHOT, next: "ins_a" })
    if (path === `${MESSAGING}/participants?after=ins_a`) return Response.json({ participants: [{ topics: ["testing"] }], next: null })
    return Response.json([])
  })
  await hub.getState().refreshMessaging()
  expect(hub.getState().messaging.data?.participants).toHaveLength(2)
})

test("the hub with messaging disabled does not look like an empty fleet", async () => {
  const hub = store(async () => Response.json({ reason: "mail_unavailable" }, { status: 503 }))
  await hub.getState().refreshMessaging()
  expect(hub.getState().messaging.off).toBe(true)
})
