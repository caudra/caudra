import { expect, test } from "bun:test"
import { act } from "react"
import { createRoot } from "react-dom/client"
import type { Window as TestWindow } from "happy-dom"
import DomView, { type DomViewConnection } from "./dom-view"
import type { ClientMessage } from "./schema"
import type { DomMessage, ToFrame } from "./dom-messages"

const TARGET = { doc: "d", generation: 2, node: 7, fx: 0.5, fy: 0.5 }
const INPUT = { type: "input", input: { kind: "focus", target: TARGET } } as const
const BATCH: DomMessage = { type: "domBatch", doc: "d", generation: 2, events: [] }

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
    expect(received.at(-1)).toEqual({ type: "state", enabled: false, selection: "" })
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
