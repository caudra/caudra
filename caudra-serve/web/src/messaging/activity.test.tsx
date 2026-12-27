import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { createAppStore, StoreContext } from "@/store"
import { MESSAGING, OWNER, type Snapshot, type Trace } from "@/store/messaging"
import { TEST_PAGE } from "@/test/page"
import { Routed } from "#web/test/router"
import { Messages } from "./messages"

const INSTANCE = "ins_old"
const REPLACEMENT = "ins_new"
const NAME = "peer_ci"
const TEXT = "The deployment is waiting"
const SEQ = 18
const DETAIL = `${MESSAGING}/activity/${SEQ}`
const REPLY = "Reply privately"
const TRACE: Trace = {
  message: { seq: SEQ, kind: "direct", sender: "Builder", sender_session: INSTANCE, sender_handle: NAME, created_ms: 1, unread: true,
    node: "machine", node_label: "Laptop", statuses: ["delivered"], topic: null, replies: 0, root_seq: null, parent_seq: null, skipped: 0 },
  deliveries: [{ recipient_session: OWNER, recipient_name: null, recipient_handle: null, status: "delivered", reason: null, updated_ms: 1 }],
  text: TEXT, work: [], thread: [],
}
let root: Root
globalThis.IS_REACT_ACT_ENVIRONMENT = true

afterEach(() => {
  act(() => root.unmount())
  document.body.replaceChildren()
})

async function open(instance: string) {
  const writes: string[] = []
  const activity = { items: [TRACE.message], next: null }
  const data: Snapshot = {
    participants: [{ instance, node: "machine", machine: "Laptop", name: "Builder", session: "session", agent: null, handle: NAME,
      topics: [], groups: [], broadcasts: false, control: false, inbound: "hold", revision: "first" }],
    groups: [], topics: [], paused: false, agents: [], machines: [], unread: 1, activity,
  }
  const store = createAppStore({
    page: TEST_PAGE,
    fetch: async (path, init) => {
      if (init?.method === "POST") writes.push(path)
      return Response.json(path === DETAIL ? TRACE : activity)
    },
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: flush => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  const noop = () => undefined
  const container = document.createElement("div")
  document.body.append(container)
  root = createRoot(container)
  await act(async () => root.render(<StoreContext.Provider value={store}><Routed>
    <Messages data={data} search={{ view: "inbox", box: "messages", seq: SEQ }} go={noop} newTopic={noop} refresh={noop} compose={(_, target) => writes.push(String(target))} />
  </Routed></StoreContext.Provider>))
  return writes
}

function action(label: string) {
  return Array.from(document.querySelectorAll("button")).find(button => button.textContent === label)
}

test("opening a reply changes no approval or unread state until explicitly marked read", async () => {
  const writes = await open(INSTANCE)
  expect(document.body.textContent).toContain(TEXT)
  expect(writes).toEqual([])
  await act(async () => action("Mark read")?.click())
  await act(async () => action(REPLY)?.click())
  expect(writes).toEqual([`${DETAIL}/read`, INSTANCE])
})

test("an identical name on a replacement registration cannot take a private reply", async () => {
  await open(REPLACEMENT)
  expect(document.body.textContent).toContain("no longer reachable")
  expect(action(REPLY)).toBeUndefined()
})
