import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { createAppStore, StoreContext } from "@/store"
import { MESSAGING, type Participant, type Snapshot, type Trace } from "@/store/messaging"
import { TEST_PAGE } from "@/test/page"
import { Routed } from "#web/test/router"
import { MapView } from "./map"
import {
  CANVAS_FAILED, CHANGE_MEMBERSHIP, DELIVERY_LABELS, gone, LIST_LABEL, NO_MATCHES, POST_TOPIC, ROUTING_NOW, SEARCH_MAP, SHOW_EVERYTHING, SHOW_SESSIONS,
} from "./map-words"
import { NO_CONTROL } from "./memberships"
import type { Audience, MessagingSearch } from "./model"

const TOPIC = "ci.failures"
const WILDCARD = "ci.**"
const SEQ = 12
const HUB = "node-hub"
const LAPTOP = "node-laptop"
const EDITOR_TITLE = "Change memberships"
const LIVE: Participant = {
  node: HUB, machine: "Hub", instance: "ins_build", session: "s_build", name: "build", handle: "peer_build",
  topics: [TOPIC], groups: [], broadcasts: false, agent: null, inbound: "auto", revision: "r1", control: true,
}
const WATCHER: Participant = { ...LIVE, node: LAPTOP, machine: "Laptop", instance: "ins_watch", session: "s_watch", name: "watch", topics: [WILDCARD], control: false }
const DATA: Snapshot = {
  participants: [LIVE, WATCHER], agents: [], groups: [], unread: 0, paused: false, activity: { items: [], next: null },
  topics: [{ name: TOPIC, description: "", archived: false, revision: 1, count: 2, latest_ms: 1 }],
  machines: [{ node: HUB, machine: "Hub", online: true, mail: true }, { node: LAPTOP, machine: "Laptop", online: true, mail: true }],
}
const TRACE: Trace = {
  message: { seq: SEQ, created_ms: 1, kind: "topic", topic: TOPIC, sender: "build", sender_session: LIVE.session, sender_handle: LIVE.handle, statuses: ["held"],
    unread: false, node: HUB, node_label: "Hub", replies: 0, skipped: 0, root_seq: null, parent_seq: null },
  text: "Build failed",
  deliveries: [{ recipient_session: WATCHER.session, recipient_name: WATCHER.name, recipient_handle: null, status: "held", reason: null, updated_ms: 1 }],
  thread: [],
  work: [],
}
globalThis.IS_REACT_ACT_ENVIRONMENT = true
let root: Root

afterEach(async () => {
  await act(async () => root.unmount())
  document.body.replaceChildren()
})

async function open(search: MessagingSearch) {
  const moves: MessagingSearch[] = []
  const composed: [Audience | undefined, string | undefined][] = []
  const store = createAppStore({
    page: TEST_PAGE,
    fetch: async path => (String(path) === `${MESSAGING}/activity/${SEQ}` ? Response.json(TRACE) : new Promise<Response>(() => undefined)),
    storage: { getItem: () => "device", setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: flush => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  const noop = () => undefined
  root = createRoot(document.body.appendChild(document.createElement("div")))
  await act(async () => root.render(<StoreContext.Provider value={store}><Routed>
    <MapView data={DATA} search={search} go={change => moves.push(change)} compose={(kind, target) => composed.push([kind, target])} newTopic={noop} refresh={noop} />
  </Routed></StoreContext.Provider>))
  await act(async () => { await import("./map-render").catch(() => undefined) })
  return { moves, composed }
}

const list = () => document.querySelector(`nav[aria-label="${LIST_LABEL}"]`)!
const button = (text: string, scope: ParentNode = document) => [...scope.querySelectorAll("button")].find(item => item.textContent?.includes(text) || item.getAttribute("aria-label")?.startsWith(text))

test("a map that cannot draw keeps the list, its links and their membership editor", async () => {
  await open({ view: "map", topic: TOPIC })

  expect(document.body.textContent).toContain(CANVAS_FAILED)
  await act(async () => button(`→ ${LIVE.name}`, list())!.click())
  expect(document.querySelector("aside")?.textContent).toContain(`${LIVE.name} subscribes to ${TOPIC} exactly.`)
  await act(async () => button(CHANGE_MEMBERSHIP)!.click())
  expect(document.body.textContent).toContain(EDITOR_TITLE)
})

test("a read-only session's link explains why it cannot change", async () => {
  await open({ view: "map", topic: TOPIC })

  await act(async () => button(`→ ${WATCHER.name}`, list())!.click())
  expect(document.querySelector("aside")?.textContent).toContain(NO_CONTROL)
  expect(button(CHANGE_MEMBERSHIP)).toBeUndefined()
})

test("selecting a topic offers its actions through the same compose flow", async () => {
  const { composed } = await open({ view: "map", topic: TOPIC })

  await act(async () => button(POST_TOPIC)!.click())
  expect(composed).toEqual([["topic", TOPIC]])
})

test("arrow keys move between the list's items", async () => {
  await open({ view: "map", topic: TOPIC })
  const items = [...list().querySelectorAll<HTMLElement>("[data-map-item]")]
  items[0].focus()

  await act(async () => items[0].dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })))
  expect(document.activeElement).toBe(items[1])
})

test("machines start collapsed and expand on demand", async () => {
  await open({ view: "map" })

  expect(button(`→ ${LIVE.name}`, list())).toBeUndefined()
  await act(async () => button(`${SHOW_SESSIONS}: Hub`, list())!.click())
  expect(list().textContent).toContain(LIVE.name)
})

test("searching narrows the list and says when nothing matches", async () => {
  await open({ view: "map" })
  const input = document.querySelector<HTMLInputElement>(`input[aria-label="${SEARCH_MAP}"]`)!
  const type = (value: string) => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, value)
    input.dispatchEvent(new Event("input", { bubbles: true }))
  }

  await act(async () => type("lapt"))
  expect([...list().querySelectorAll("[data-map-item]")].map(item => item.textContent)).toEqual([expect.stringContaining("Laptop")])
  await act(async () => type("nothing-like-this"))
  expect(list().textContent).toContain(NO_MATCHES)
})

test("a focus the hub no longer has says so and offers the whole map", async () => {
  const { moves } = await open({ view: "map", participant: "ins_gone" })

  expect(document.body.textContent).toContain(gone("ins_gone"))
  await act(async () => button(SHOW_EVERYTHING)!.click())
  expect(moves).toEqual([{ topic: undefined, participant: undefined, group: undefined }])
})

test("a trace shows each recorded receipt and leads back to routing", async () => {
  const { moves } = await open({ view: "map", seq: SEQ })

  expect(list().textContent).toContain(`${WATCHER.name}Recipient · ${DELIVERY_LABELS.held}`)
  await act(async () => button(ROUTING_NOW)!.click())
  expect(moves).toEqual([{ seq: undefined }])
})
