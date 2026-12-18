import { expect, test } from "bun:test"

import type { SessionStatus } from "@/events/stream"
import { commissionPath, INBOX_EVENTS_PATH, INBOX_SUMMARY_PATH, type CommissionView, type InboxSummary } from "@/inbox/api"
import { createAppStore, type AppStore } from "@/store"
import { RECONNECT_FIRST_MS, SUMMARY_FALLBACK_MS } from "@/store/inbox"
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

const SESSION = "ses_waiting"
const SUMMARY: InboxSummary = { held: 0, commission: 0, commission_failed: 0, work_review: 0, approvals: [] }

/** A hub whose summary answers each read with the number of reads so far as `held`, held back while `gate` is
 * pending, and whose events stream says it changed as it opens and fails to open while `down`. Timers wait in
 * `timers` until a test runs them. */
class SummaryHub {
  summaries = 0
  streams = 0
  down = false
  summaryStatus = 200
  gate: Promise<void> | null = null
  timers: { run: () => void; ms: number }[] = []
  private stream: ReadableStreamDefaultController<Uint8Array> | null = null

  fetch: Fetch = async (input) => {
    const path = String(input)
    if (path === INBOX_EVENTS_PATH) {
      this.streams++
      if (this.down) throw new TypeError("offline")
      return new Response(new ReadableStream<Uint8Array>({ start: (opened) => {
        this.stream = opened
        opened.enqueue(ENCODER.encode(CHANGED))
      } }))
    }
    if (path === INBOX_SUMMARY_PATH) {
      const read = ++this.summaries
      await this.gate
      if (this.summaryStatus !== 200) return Response.json({ reason: "not_found" }, { status: this.summaryStatus })
      return Response.json({ ...SUMMARY, held: read })
    }
    return new Promise<Response>(() => undefined)
  }

  changed() {
    this.stream!.enqueue(ENCODER.encode(CHANGED))
  }

  drop() {
    this.stream!.error(new TypeError("dropped"))
  }

  /** Runs the timers waiting for `ms`. */
  elapse(ms: number) {
    const due = this.timers.filter((timer) => timer.ms === ms)
    this.timers = this.timers.filter((timer) => timer.ms !== ms)
    for (const timer of due) timer.run()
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
      setTimeout: (run, ms) => {
        const timer = { run, ms }
        this.timers.push(timer)
        return () => void (this.timers = this.timers.filter((waiting) => waiting !== timer))
      },
    })
  }
}

async function following(hub: SummaryHub): Promise<[AppStore, () => void]> {
  const store = hub.store()
  const stop = store.getState().followInboxSummary()
  await until(() => store.getState().inboxSummaryState === "ready")
  return [store, stop]
}

test("the summary is read as the stream opens, and a burst of changes reads it once more after the read on its way", async () => {
  const hub = new SummaryHub()
  let release!: () => void
  hub.gate = new Promise((resolve) => (release = resolve))
  const store = hub.store()
  store.getState().followInboxSummary()
  await until(() => hub.summaries === 1)

  hub.changed()
  hub.changed()
  hub.changed()
  await settled()
  release()
  await until(() => store.getState().inboxSummary?.held === 2)
  await settled()

  expect(hub.summaries).toBe(2)
  expect(store.getState().inboxSummaryState).toBe("ready")
})

test("a summary read before a clear is dropped when it lands", async () => {
  const hub = new SummaryHub()
  let release!: () => void
  hub.gate = new Promise((resolve) => (release = resolve))
  const store = hub.store()
  store.getState().followInboxSummary()
  await until(() => hub.summaries === 1)

  store.getState().clearInboxSummary()
  release()
  await settled()

  expect(store.getState().inboxSummary).toBeNull()
  expect(store.getState().inboxSummaryState).toBe("checking")
})

test("a hub that serves no summary says so rather than counting nothing", async () => {
  const hub = new SummaryHub()
  hub.summaryStatus = NOT_FOUND
  const store = hub.store()
  store.getState().followInboxSummary()

  await until(() => store.getState().inboxSummaryState === "unavailable")

  expect(store.getState().inboxSummary).toBeNull()
})

test("a lost stream opens again after a growing wait, and the summary is read now and then until it does", async () => {
  const hub = new SummaryHub()
  const [store] = await following(hub)
  hub.down = true

  hub.drop()
  await until(() => hub.timers.some((timer) => timer.ms === RECONNECT_FIRST_MS))
  hub.elapse(RECONNECT_FIRST_MS)
  await until(() => hub.timers.some((timer) => timer.ms === RECONNECT_FIRST_MS * 2))
  expect(hub.streams).toBe(2)

  hub.elapse(SUMMARY_FALLBACK_MS)
  await until(() => store.getState().inboxSummary?.held === 2)

  hub.down = false
  hub.elapse(RECONNECT_FIRST_MS * 2)
  await until(() => store.getState().inboxSummary?.held === 3)
  expect(hub.streams).toBe(3)
})

test("a session starting or stopping to wait reads the summary without word from the stream", async () => {
  const hub = new SummaryHub()
  const [store] = await following(hub)
  const status = (state: SessionStatus["state"]): SessionStatus => ({ session: SESSION, state, subagents: [], more: 0, holder: "server" })

  store.setState({ statuses: { [SESSION]: status("working") } })
  await settled()
  expect(hub.summaries).toBe(1)

  store.setState({ statuses: { [SESSION]: status({ blocked: "permission" }) } })
  await until(() => hub.summaries === 2)
  store.setState({ statuses: { [SESSION]: status("idle") } })
  await until(() => hub.summaries === 3)
})

test("the last follower stopping closes the stream and stops reading the summary", async () => {
  const hub = new SummaryHub()
  const [store, stop] = await following(hub)

  stop()
  store.setState({ statuses: { [SESSION]: { session: SESSION, state: { blocked: "question" }, subagents: [], more: 0, holder: "server" } } })
  await settled()

  expect(hub.summaries).toBe(1)
  expect(hub.timers).toEqual([])
  store.getState().followInboxSummary()
  await until(() => hub.streams === 2)
})
