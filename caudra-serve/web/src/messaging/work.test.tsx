import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { createAppStore, StoreContext } from "@/store"
import type { Snapshot, WorkGroup } from "@/store/messaging"
import type { Fetch } from "@/store/shell"
import { TEST_PAGE } from "@/test/page"
import { toastNotifier } from "#web/lib/toast"
import { Routed } from "#web/test/router"
import type { MessagingSearch } from "./model"
import { Work } from "./work"

const GROUP: WorkGroup = {
  name: "workers", patterns: ["ci.*"], paused: false, created_ms: 10,
  policy: { max_attempts: 3, max_backlog: 50, concurrency: 2 },
  counts: { pending: 1, active: 0, paused: 0, failed: 1, completed: 0, cancelled: 0 },
}
const DATA: Snapshot = {
  groups: [GROUP], participants: [], agents: [], machines: [], topics: [], activity: { items: [], next: null }, unread: 0, paused: false,
}
const ITEM = { name: "blue-sky", topic: "ci.failed", seq: 10, state: "failed", attempts: 0, max_attempts: 3, changed: 2, created_ms: 10 }
const PATH = `/api/messaging/work/${ITEM.name}`
const ATTEMPT = { attempt: 1, owner: { name: "Builder", session: "session-1" }, started_ms: 10, ended_ms: 20, outcome: "failed" }
globalThis.IS_REACT_ACT_ENVIRONMENT = true
let root: Root
let container: HTMLDivElement

afterEach(() => {
  act(() => root.unmount())
  container.remove()
})

async function mount(fetch: Fetch, search: MessagingSearch = { group: GROUP.name, status: "failed" }) {
  const store = createAppStore({
    page: TEST_PAGE, fetch,
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    notify: toastNotifier,
    route: { read: () => null, write: () => undefined },
    schedule: flush => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  store.setState({ followInbox: () => () => {}, refreshCommissions: async () => {}, commissionListing: { items: [], next: null } })
  container = document.createElement("div")
  document.body.append(container)
  root = createRoot(container)
  const navigation: MessagingSearch[] = []
  await act(async () => {
    root.render(<StoreContext.Provider value={store}><Routed>
      <Work data={DATA} search={search} go={change => navigation.push(change)} compose={() => {}} newTopic={() => {}} refresh={() => {}} />
    </Routed></StoreContext.Provider>)
  })
  return { store, navigation }
}

function button(text: string) {
  const found = [...document.querySelectorAll("button")].find(button => button.textContent?.includes(text))
  if (!found) throw new Error(`Missing button: ${text}`)
  return found
}

async function click(text: string) {
  await act(async () => button(text).click())
}

test("backlog blocks group deletion and retry requires reviewing past claims, even after the counter reset", async () => {
  const writes: unknown[] = []
  await mount(async (input, init) => {
    if (init?.body) {
      writes.push([String(input), JSON.parse(String(init.body))])
      return Response.json({ ...ITEM, state: "pending" })
    }
    if (String(input) === PATH) return Response.json({ item: ITEM, attempts: [ATTEMPT] })
    expect(String(input)).toBe("/api/messaging/work?group=workers&status=failed")
    return Response.json({ items: [ITEM], next: null })
  })
  expect(button("Delete group").disabled).toBe(true)
  await click(ITEM.name)
  expect(document.body.textContent).toContain(ATTEMPT.owner.name)
  await click("Retry item")
  expect(document.body.textContent).toContain("Retrying may repeat its effects")
  expect(writes).toEqual([])
  await click("Confirm retry")
  expect(writes).toEqual([[`${PATH}/retry`, { changed: ITEM.changed }]])
})

test("pausing a group explains the continuing backlog before sending its current settings", async () => {
  const writes: unknown[] = []
  await mount(async (input, init) => {
    if (init?.body) writes.push([String(input), init.method, JSON.parse(String(init.body))])
    return Response.json({ items: [], next: null })
  })
  await click("Pause group")
  expect(document.body.textContent).toContain("still queues matching posts")
  expect(writes).toEqual([])
  const form = document.querySelector("[role=dialog] form")
  if (!(form instanceof HTMLFormElement)) throw new Error("Missing group editor")
  await act(async () => form.requestSubmit())
  expect(writes).toEqual([[`/api/messaging/groups/${GROUP.name}`, "PATCH", { expected: GROUP, change: { paused: true } }]])
})

test("a refreshed work item cannot inherit an open confirmation", async () => {
  let changed = ITEM.changed
  const { store } = await mount(async input => Response.json(String(input) === PATH
    ? { item: { ...ITEM, changed }, attempts: [] }
    : { items: [ITEM], next: null }))
  await click(ITEM.name)
  await click("Retry item")
  changed++
  await act(async () => store.setState(state => ({ messaging: { ...state.messaging, updated: state.messaging.updated + 1 } })))
  expect(button("Confirm retry").disabled).toBe(true)
})

test("a missing selection stays explicit and can return to the group list without fetching another queue", async () => {
  const reads: string[] = []
  const { navigation } = await mount(async input => { reads.push(String(input)); return Response.json({}) }, { group: "removed" })
  expect(container.textContent).toContain("removed is no longer available")
  await click("Back")
  expect(navigation).toEqual([{ group: undefined, status: undefined }])
  expect(reads).toEqual([])
})
