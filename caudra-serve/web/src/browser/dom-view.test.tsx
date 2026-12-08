import { expect, test } from "bun:test"
import { act } from "react"
import { createRoot } from "react-dom/client"
import type { Window as TestWindow } from "happy-dom"
import DomView, { type DomViewConnection } from "./dom-view"
import type { ClientMessage } from "@/browser/schema"
import type { DomMessage, ToFrame } from "./dom-messages"

const SESSION_TITLE = "Fix the login form"

const TARGET = { doc: "d", generation: 2, node: 7, fx: 0.5, fy: 0.5 }
const INPUT = { type: "input", input: { kind: "focus", target: TARGET } } as const
const BATCH: DomMessage = { type: "domBatch", doc: "d", generation: 2, events: [] }
const HOVER_BOX = { x: 10, y: 20, width: 80, height: 20, margin: [0, 0, 4, 0], padding: [2, 4, 2, 4] }
const MAX_ATTEMPTS = 20
const NOT_FOUND = "the menu item never appeared"

test("the mounted DOM bridge waits for ready, preserves order, gates ownership, and unsubscribes", async () => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true
  const settings = (window as unknown as TestWindow).happyDOM.settings
  const iframeLoading = settings.enableIframePageLoading
  settings.enableIframePageLoading = true
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  const sent: ClientMessage[] = []
  const received: ToFrame[] = []
  let listener: ((message: DomMessage) => void) | null = null
  let tickets = 0
  const dom: DomViewConnection = {
    capability: "cap",
    frameTicket: async () => {
      tickets++
      return "about:blank"
    },
    subscribe: (next) => {
      listener = next
      next(BATCH)
      return () => {
        listener = null
      }
    },
    fallback: () => {
      throw new Error("Unexpected fallback")
    }
  }
  const send = (message: ClientMessage) => {
    sent.push(message)
  }
  const render = async (enabled: boolean) =>
    act(async () => {
      root.render(
        <DomView
          dom={{ ...dom }}
          send={send}
          ack={send}
          enabled={enabled}
          selection=""
          cursor={null}
          subscribe={() => () => {}}
        />
      )
    })
  try {
    await render(true)
    const frame = container.querySelector("iframe")!
    expect(frame.getAttribute("sandbox")).toBe("allow-scripts")
    const frameWindow = {
      postMessage: (message: ToFrame) => received.push(message)
    } as unknown as Window
    Object.defineProperty(frame, "contentWindow", { value: frameWindow })
    const receive = (data: unknown, source: Window = frameWindow) => {
      const event = new MessageEvent("message", { data })
      Object.defineProperty(event, "source", { value: source })
      act(() => window.dispatchEvent(event))
    }
    expect(received).toEqual([])
    receive({ type: "ready" }, window)
    expect(received).toEqual([])
    receive({ type: "ready" })
    expect(received[0]).toEqual(BATCH)
    receive(INPUT, window)
    receive({ ...INPUT, unexpected: true })
    expect(sent).toEqual([])
    receive(INPUT)
    receive(INPUT)
    expect(sent).toEqual([
      { type: "domInput", seq: 1, input: INPUT.input },
      { type: "domInput", seq: 2, input: INPUT.input }
    ])
    await render(false)
    receive(INPUT)
    expect(sent).toHaveLength(2)
    expect(received.at(-1)).toEqual({
      type: "state",
      enabled: false,
      selection: "",
      grabbing: false
    })
    expect(tickets).toBe(1)
    expect(listener).not.toBeNull()
    act(() => root.unmount())
    expect(listener).toBeNull()
    receive(INPUT)
    expect(sent).toHaveLength(2)
  } finally {
    act(() => root.unmount())
    container.remove()
    settings.enableIframePageLoading = iframeLoading
  }
})

test("the DOM bridge grabs on a pick, highlights only while grabbing, and grabs from the menu", async () => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true
  const settings = (window as unknown as TestWindow).happyDOM.settings
  const iframeLoading = settings.enableIframePageLoading
  settings.enableIframePageLoading = true
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  const sent: ClientMessage[] = []
  const picks: boolean[] = []
  let canceled = 0
  const send = (message: ClientMessage) => {
    sent.push(message)
  }
  const dom: DomViewConnection = {
    capability: "cap",
    frameTicket: async () => "about:blank",
    subscribe: () => () => {},
    fallback: () => {}
  }
  const render = (on: boolean) =>
    act(async () => {
      root.render(
        <DomView
          dom={dom}
          send={send}
          ack={send}
          enabled={false}
          selection=""
          cursor={null}
          subscribe={() => () => {}}
          grab={{ on, pick: (keep) => picks.push(keep), cancel: () => canceled++ }}
          quote={() => {}}
          target={SESSION_TITLE}
        />
      )
    })
  try {
    await render(true)
    const frame = container.querySelector("iframe")!
    const frameWindow = { postMessage: () => {} } as unknown as Window
    Object.defineProperty(frame, "contentWindow", { value: frameWindow })
    const receive = (data: unknown) => {
      const event = new MessageEvent("message", { data })
      Object.defineProperty(event, "source", { value: frameWindow })
      act(() => window.dispatchEvent(event))
    }
    const highlight = () => container.querySelector("[data-testid=browser-dom-highlight]")
    receive({ type: "ready" })
    receive({ type: "hover", box: HOVER_BOX, label: "button#save 80×20" })
    expect(highlight()?.textContent).toBe("button#save 80×20")
    receive({ type: "pick", target: TARGET, keep: true })
    receive({ type: "grabCancel" })
    expect(sent).toEqual([{ type: "domGrab", target: TARGET }])
    expect(picks).toEqual([true])
    expect(canceled).toBe(1)
    await render(false)
    expect(highlight()).toBeNull()
    receive({ type: "pick", target: TARGET, keep: false })
    expect(sent).toHaveLength(1)
    receive({ type: "menu", x: 5, y: 6, target: TARGET, link: null, text: "Save", selection: "" })
    const item = await waitFor(() =>
      Array.from(document.querySelectorAll("[role=menuitem]")).find(
        (node) => node.textContent === `Add element to ${SESSION_TITLE}`
      )
    )
    act(() => {
      item.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }))
      item.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, key: "Enter" }))
    })
    expect(sent).toEqual([
      { type: "domGrab", target: TARGET },
      { type: "domGrab", target: TARGET }
    ])
  } finally {
    act(() => root.unmount())
    container.remove()
    settings.enableIframePageLoading = iframeLoading
  }
})

async function waitFor<T>(find: () => T | undefined): Promise<T> {
  for (let attempt = 0; attempt < MAX_ATTEMPTS; attempt++) {
    const found = find()
    if (found) return found
    await act(async () => {})
  }
  throw new Error(NOT_FOUND)
}
