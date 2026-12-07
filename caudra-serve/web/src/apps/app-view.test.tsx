import { afterEach, beforeEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"
import type { Window as TestWindow } from "happy-dom"

import { APPS_PATH, type AppSummary } from "@/apps/api"
import { createAppStore, StoreContext } from "@/store"
import { AppView } from "./app-view"

const APP = "todo"
const REVISION = "r1"
const FRAME_URL = "about:blank"
/** Scripts run, and a form's submit event fires; the frame's policy still refuses to send one anywhere. */
const SANDBOX = "allow-scripts allow-forms"

const summary: AppSummary = { name: APP, description: "", revision: REVISION, ui: true, tools: [], shadowed: false, health: "ok", reasons: [], last_run: null, running: null, next_fire: null, paused_triggers: 0 }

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

test("the app's frame runs scripts and fires form submits, and nothing more", async () => {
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
  store.setState({ appsApi: { ...store.getState().appsApi, frameTicket: async () => ({ url: FRAME_URL, frame: "f1" }) } })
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

  const frame = document.querySelector("iframe")
  expect(frame?.getAttribute("src")).toBe(FRAME_URL)
  expect(frame?.getAttribute("sandbox")).toBe(SANDBOX)
})
