import { expect, test } from "bun:test"

import { EVENTS_PATH, type SessionStatus } from "@/events/stream"
import { commissionPath, INBOX_SUMMARY_PATH, type CommissionView, type InboxSummary } from "@/inbox/api"
import { createAppStore, type AppStore } from "@/store"
import type { Fetch } from "@/store/shell"
import { TEST_PAGE } from "@/test/page"
import { until } from "#web/test/owner-agent"

const SHOWN = "com_shown"
const HIDDEN = "com_hidden"
const NOT_FOUND = 404
const ENCODER = new TextEncoder()

function commission(id: string, revision: number): CommissionView {
  return {
    id, requester: "req", assignee: "asg", state: "accepted", approval: "none", deadline_ms: null,
    result: null, reason: null, progress: null, revision, created_ms: 1, updated_ms: 2, text: "Fix the build",
    requester_alias: "lead", assignee_alias: "fixer", notes: [],
  }
}

/** A hub whose page events stream tells the inbox's version as it opens and each time `changed` moves it, and which
 * answers every other path with `answer`. */
abstract class EventsHub {
  paths: string[] = []
  streams = 0
  version = 0
  private stream: ReadableStreamDefaultController<Uint8Array> | null = null

  protected abstract answer(path: string): Promise<Response>

  fetch: Fetch = async (input) => {
    const path = String(input)
    this.paths.push(path)
    if (path !== EVENTS_PATH) return this.answer(path)
    this.streams++
    return new Response(new ReadableStream<Uint8Array>({ start: (opened) => {
      this.stream = opened
      this.tell()
    } }))
  }

  /** Tells the inbox's version again, as a renewed stream does. */
  tell() {
    this.stream!.enqueue(ENCODER.encode(`event: inbox\ndata: {"version":${this.version}}\n\n`))
  }

  changed() {
    this.version++
    this.tell()
  }

  store(): AppStore {
    const store = createAppStore({
      page: TEST_PAGE,
      fetch: this.fetch,
      storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
      openSocket: () => new Promise(() => undefined),
      route: { read: () => null, write: () => undefined },
      schedule: (flush) => queueMicrotask(flush),
      newPromptId: () => crypto.randomUUID(),
      setTimeout: () => () => undefined,
    })
    store.getState().followEvents()
    return store
  }
}

/** A hub that answers each read of a commission with the number of reads so
 * far as its revision, and holds the reads while `gate` is pending. */
class Hub extends EventsHub {
  readonly known = new Set([SHOWN, HIDDEN])
  reads: string[] = []
  gate: Promise<void> | null = null

  protected async answer(path: string) {
    const id = [...this.known].find((known) => commissionPath(known) === path)
    if (id === undefined) return Response.json({ reason: "not_found" }, { status: NOT_FOUND })
    this.reads.push(id)
    const revision = this.reads.length
    await this.gate
    return Response.json(commission(id, revision))
  }
}

/** Lets every answer already on its way land. */
const settled = () => new Promise((resolve) => setTimeout(resolve, 0))

async function shown(hub: Hub, ...ids: string[]): Promise<[AppStore, (() => void)[]]> {
  const store = hub.store()
  const stops = ids.map((id) => store.getState().showCommission(id))
  await until(() => hub.streams === 1 && ids.every((id) => store.getState().commissionViews[id] !== undefined))
  await settled()
  return [store, stops]
}

test("a change the page's events stream tells of reads again only the commissions a card shows", async () => {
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

test("an inbox version the page already heard reads nothing again", async () => {
  const hub = new Hub()
  await shown(hub, SHOWN)
  hub.reads = []

  hub.tell()
  await settled()

  expect(hub.reads).toEqual([])
})

test("the inbox and its cards follow the page's events stream and open no stream of their own", async () => {
  const hub = new Hub()
  const [store, [stopCard]] = await shown(hub, SHOWN)
  const stopInbox = store.getState().followInbox()
  store.getState().followInboxSummary()
  await settled()
  stopCard!()
  stopInbox()

  expect(hub.paths.filter((path) => path.endsWith("/events"))).toEqual([EVENTS_PATH])
})

test("word of a commission while it is read asks for one more read, however often it comes", async () => {
  const hub = new Hub()
  const [store] = await shown(hub, SHOWN)
  hub.reads = []
  let release!: () => void
  hub.gate = new Promise((resolve) => (release = resolve))
  hub.changed()
  await until(() => hub.reads.length === 1)

  store.getState().heardOfCommission(SHOWN)
  store.getState().heardOfCommission(SHOWN)
  release()
  await until(() => store.getState().commissionViews[SHOWN]?.revision === 2)
  await settled()

  expect(hub.reads).toEqual([SHOWN, SHOWN])
})

test("word of a commission no card shows reads nothing", async () => {
  const hub = new Hub()
  const store = hub.store()

  store.getState().heardOfCommission(HIDDEN)
  await settled()

  expect(hub.reads).toEqual([])
})

test("a hub that routes no mail leaves the cards quiet", async () => {
  const hub = new Hub()
  hub.known.clear()
  const store = hub.store()
  store.getState().showCommission(SHOWN)
  await settled()

  expect(store.getState().commissionViews).toEqual({})
  expect(store.getState().inboxError).toBeNull()
})

const SESSION = "ses_waiting"
const SUMMARY: InboxSummary = { held: 0, commission: 0, commission_failed: 0, work_review: 0, budget: 0, approvals: [] }

/** A hub whose summary answers each read with the number of reads so far as `held`, held back while `gate` is
 * pending. */
class SummaryHub extends EventsHub {
  summaries = 0
  summaryStatus = 200
  gate: Promise<void> | null = null

  protected async answer(path: string) {
    if (path !== INBOX_SUMMARY_PATH) return new Promise<Response>(() => undefined)
    const read = ++this.summaries
    await this.gate
    if (this.summaryStatus !== 200) return Response.json({ reason: "not_found" }, { status: this.summaryStatus })
    return Response.json({ ...SUMMARY, held: read })
  }
}

/** A store whose events stream opened and told the inbox's version. */
async function opened(hub: EventsHub): Promise<AppStore> {
  const store = hub.store()
  await until(() => hub.streams === 1)
  await settled()
  return store
}

async function following(hub: SummaryHub): Promise<[AppStore, () => void]> {
  const store = await opened(hub)
  const stop = store.getState().followInboxSummary()
  await until(() => store.getState().inboxSummaryState === "ready")
  return [store, stop]
}

test("the summary is read as it is followed, and a burst of changes reads it once more after the read on its way", async () => {
  const hub = new SummaryHub()
  let release!: () => void
  hub.gate = new Promise((resolve) => (release = resolve))
  const store = await opened(hub)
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
  const store = await opened(hub)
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
  const store = await opened(hub)
  store.getState().followInboxSummary()

  await until(() => store.getState().inboxSummaryState === "unavailable")

  expect(store.getState().inboxSummary).toBeNull()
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

test("the last follower stopping stops reading the summary, and the next one reads it again", async () => {
  const hub = new SummaryHub()
  const [store, stop] = await following(hub)

  stop()
  hub.changed()
  store.setState({ statuses: { [SESSION]: { session: SESSION, state: { blocked: "question" }, subagents: [], more: 0, holder: "server" } } })
  await settled()

  expect(hub.summaries).toBe(1)
  store.getState().followInboxSummary()
  await until(() => hub.summaries === 2)
})
