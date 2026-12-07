import { afterEach, beforeEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"
import type { Window as TestWindow } from "happy-dom"

import { APPS_PATH, type AppSummary } from "@/apps/api"
import { createAppStore, StoreContext } from "@/store"
import { TAB_RELOADED } from "#web/center/place-tab"
import { AppView, LEFT_PAGE } from "./app-view"
import { OPAQUE_ORIGIN, ready, type ParentMessage } from "./protocol"

const APP = "todo"
const REVISION = "r1"
const STATE_CLOCK = 7
const FRAME_URL = "about:blank"
/** Scripts run, and a form's submit event fires; the frame's policy still refuses to send one anywhere. */
const SANDBOX = "allow-scripts allow-forms"

const summary: AppSummary = { name: APP, description: "", revision: REVISION, ui: true, tools: [], shadowed: false, health: "ok", reasons: [], last_run: null, running: null, changes_at: null, next_fire: null, paused_triggers: 0 }

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []
const settings = (window as unknown as TestWindow).happyDOM.settings
const iframeLoading = settings.enableIframePageLoading

beforeEach(() => {
  settings.enableIframePageLoading = true
})

afterEach(() => {
  settings.enableIframePageLoading = iframeLoading
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

async function mount(frameTicket = async () => ({ url: FRAME_URL, frame: "f1" })) {
  const store = createAppStore({
    fetch: async (requested) => {
      if (requested === APPS_PATH) return Response.json({ apps: [summary] })
      return new Promise<Response>(() => undefined)
    },
    storage: { getItem: () => "device-token", setItem: () => {}, removeItem: () => {} },
    openSocket: () => new Promise(() => {}),
    route: { read: () => null, write: () => {} },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => {},
  })
  store.setState({ appsApi: { ...store.getState().appsApi, frameTicket, releaseFrame: async () => {} } })
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () =>
    root.render(
      <StoreContext.Provider value={store}>
        <AppView app={APP} />
      </StoreContext.Provider>
    )
  )
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 0))
  })
  return store
}

test("the app's frame runs scripts and fires form submits, and nothing more", async () => {
  await mount()

  const frame = document.querySelector("iframe")
  expect(frame?.getAttribute("src")).toBe(FRAME_URL)
  expect(frame?.getAttribute("sandbox")).toBe(SANDBOX)
})

test("the frame hears of a state change once, however often the app's runs move", async () => {
  const store = await mount()
  const sent: ParentMessage[] = []
  const port = { postMessage: (message: ParentMessage) => sent.push(message), close: () => {}, onmessage: null }
  const handshake = Object.assign(new Event("message"), {
    data: ready(),
    origin: OPAQUE_ORIGIN,
    source: document.querySelector("iframe")!.contentWindow,
    ports: [port],
  })
  await act(async () => void window.dispatchEvent(handshake))
  const hear = (state_clock: number, activity_clock: number) =>
    act(() => store.getState().hearAppChange({ app: APP, revision: REVISION, state_clock, activity_clock }))

  await hear(STATE_CLOCK, 1)
  await hear(STATE_CLOCK, 2)
  await hear(STATE_CLOCK + 1, 3)

  expect(sent.flatMap((message) => (message.kind === "changed" ? [message.clock] : []))).toEqual([STATE_CLOCK, STATE_CLOCK + 1])
})

test("a frame that a tab move reloaded starts over on a ticket of its own", async () => {
  const tickets: string[] = []
  await mount(async () => {
    const frame = `f${tickets.length + 1}`
    tickets.push(frame)
    return { url: FRAME_URL, frame }
  })
  const tab = document.querySelector("iframe")!.closest("div")!

  await act(async () => {
    tab.dispatchEvent(new Event(TAB_RELOADED, { bubbles: true }))
    await new Promise((resolve) => setTimeout(resolve, 0))
  })

  expect(tickets).toEqual(["f1", "f2"])
  expect(document.querySelector("iframe")).not.toBeNull()
  expect(document.body.textContent).not.toContain(LEFT_PAGE)
})
