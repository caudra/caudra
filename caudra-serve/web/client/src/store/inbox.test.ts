import { expect, test } from "bun:test"

import { commissionPath, INBOX_EVENTS_PATH, type CommissionView } from "@/inbox/api"
import { createAppStore, type AppStore } from "@/store"
import type { Fetch } from "@/store/shell"
import { TEST_PAGE } from "@/test/page"
import { until } from "#web/test/owner-agent"

const SHOWN = "com_shown"
const HIDDEN = "com_hidden"
const CHANGED = 'event: inbox\ndata: {"version":1}\n\n'
const NOT_FOUND = 404
const ENCODER = new TextEncoder()

function commission(id: string, revision: number): CommissionView {
  return {
    id, requester: "req", assignee: "asg", state: "accepted", approval: "none", deadline_ms: null,
    result: null, reason: null, progress: null, revision, created_ms: 1, updated_ms: 2, text: "Fix the build",
    requester_alias: "lead", assignee_alias: "fixer", notes: [],
  }
}

/** A hub that answers each read of a commission with the number of reads so
 * far as its revision, and holds the reads while `gate` is pending. */
class Hub {
  readonly known = new Set([SHOWN, HIDDEN])
  routes = true
  reads: string[] = []
  streams = 0
  gate: Promise<void> | null = null
  private stream: ReadableStreamDefaultController<Uint8Array> | null = null

  fetch: Fetch = async (input) => {
    const path = String(input)
    if (path === INBOX_EVENTS_PATH) {
      this.streams++
      if (!this.routes) return Response.json({ reason: "not_found" }, { status: NOT_FOUND })
      return new Response(new ReadableStream<Uint8Array>({ start: (opened) => void (this.stream = opened) }))
    }
    const id = [...this.known].find((known) => commissionPath(known) === path)
    if (id === undefined) return Response.json({ reason: "not_found" }, { status: NOT_FOUND })
    this.reads.push(id)
    const revision = this.reads.length
    await this.gate
    return Response.json(commission(id, revision))
  }

  changed() {
    this.stream!.enqueue(ENCODER.encode(CHANGED))
  }

  store(): AppStore {
    return createAppStore({
      page: TEST_PAGE,
      fetch: this.fetch,
      storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
      openSocket: () => new Promise(() => undefined),
      route: { read: () => null, write: () => undefined },
      schedule: (flush) => queueMicrotask(flush),
      newPromptId: () => crypto.randomUUID(),
      setTimeout: () => () => undefined,
    })
  }
}

/** Lets every answer already on its way land. */
const settled = () => new Promise((resolve) => setTimeout(resolve, 0))

async function shown(hub: Hub, ...ids: string[]): Promise<[AppStore, (() => void)[]]> {
  const store = hub.store()
  const stops = ids.map((id) => store.getState().showCommission(id))
  await until(() => hub.streams === 1 && ids.every((id) => store.getState().commissionViews[id] !== undefined))
  return [store, stops]
}

test("a change the hub tells of reads again only the commissions a card shows", async () => {
  const hub = new Hub()
  const [store, [stopHidden]] = await shown(hub, HIDDEN, SHOWN)
  stopHidden!()
  hub.reads = []

  hub.changed()
  await until(() => hub.reads.length > 0)
  await settled()

  expect(hub.reads).toEqual([SHOWN])
  expect(store.getState().commissionViews[SHOWN]?.revision).toBe(1)
})

test("word of a commission while it is read asks for one more read, however often it comes", async () => {
  const hub = new Hub()
  const [store] = await shown(hub, SHOWN)
  let release!: () => void
  hub.gate = new Promise((resolve) => (release = resolve))
  hub.changed()
  await until(() => hub.reads.length === 2)

  store.getState().heardOfCommission(SHOWN)
  store.getState().heardOfCommission(SHOWN)
  release()
  await until(() => store.getState().commissionViews[SHOWN]?.revision === 3)
  await settled()

  expect(hub.reads).toEqual([SHOWN, SHOWN, SHOWN])
})

test("word of a commission no card shows reads nothing", async () => {
  const hub = new Hub()
  const store = hub.store()

  store.getState().heardOfCommission(HIDDEN)
  await settled()

  expect(hub.reads).toEqual([])
})

test("the cards and the inbox share one stream of the hub's changes, which closes once neither wants it", async () => {
  const hub = new Hub()
  const [store, [stopCard]] = await shown(hub, SHOWN)
  const stopInbox = store.getState().followInbox()
  stopCard!()
  stopInbox()
  stopInbox()
  expect(hub.streams).toBe(1)

  const stopAgain = store.getState().showCommission(SHOWN)
  await until(() => hub.streams === 2)
  stopAgain()
})

test("a hub that routes no mail leaves the cards quiet", async () => {
  const hub = new Hub()
  hub.known.clear()
  hub.routes = false
  const store = hub.store()
  store.getState().showCommission(SHOWN)
  await until(() => hub.streams === 1)
  await settled()

  store.getState().showCommission(HIDDEN)
  await settled()

  expect(hub.streams).toBe(1)
  expect(store.getState().commissionViews).toEqual({})
  expect(store.getState().inboxError).toBeNull()
})
