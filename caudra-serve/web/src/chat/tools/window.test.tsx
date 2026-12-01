import { afterEach, beforeEach, describe, expect, mock, spyOn, test } from "bun:test"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { SCROLL_INPUT_MS } from "@/chat/follow"
import { FollowOutput } from "#web/chat/follow-output"
import { inCapturedWindow } from "#web/chat/following-window"
import { emptySession, reduce } from "@/chat/reducer"
import { useHeldHeight } from "#web/chat/tools/held-height"
import * as model from "@/chat/tools/model"
import { ToolRow } from "#web/chat/tools/row"
import { FOLLOWING, LiveWindow } from "#web/chat/tools/window"
import { LIVE_OUTPUT, PAUSED, RESUME } from "@/chat/output-box"
import { TranscriptContext, useLiveTail, useShownItem } from "@/chat/transcript"
import type { ChatEvent, ChatSession } from "@/chat/types"
import { liveTranscript } from "@/test/transcript"

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const ID = "run"
const KEY = `tool:${ID}`
const CONTENT_PX = 900
const TALL_PX = 120
const SHORT_PX = 40
const TALLER_PX = 160
const TAIL_BURST = 20
/** Where the reader scrolled a window back to, and how far a finger moves. */
const BACK_PX = 300
const TOUCH_FROM_PX = 400
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function mount(node: ReactNode): HTMLElement {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  act(() => root.render(node))
  return container
}

const printed = (tail: string): ChatEvent => ({ type: "structured", notification: { sessionId: "s", runId: 1, event: { type: "shellOutput", toolCallId: ID, tail, bytes: tail.length } } })
const PROMPT = "p1"
const SHELL_CARD = { collapsed: false, compact: false, write: false, row: false, live: null, label: "Shell", family: "shell", window: true }
const prompted: ChatEvent = { type: "prompt-sent", promptId: PROMPT, text: "Run the tests" }
const windowed: ChatEvent = { type: "update", update: { sessionUpdate: "tool_call", toolCallId: ID, title: "make", status: "in_progress", _meta: { caudra: { toolName: "shell", card: SHELL_CARD } } } }
const settled: ChatEvent = { type: "update", update: { sessionUpdate: "tool_call_update", toolCallId: ID, status: "completed" } }
const replied: ChatEvent = { type: "update", update: { sessionUpdate: "agent_message_chunk", messageId: "after", content: { type: "text", text: "Done." } } }
const usage = {
  type: "structured",
  notification: { sessionId: "s", event: { type: "turnUsage", usage: { input_tokens: 1, output_tokens: 1, cache_creation_input_tokens: 0, cache_read_input_tokens: 0 }, costUsd: null, model: "m", provider: "anthropic" } },
} as ChatEvent
const started: ChatEvent = { type: "update", update: { sessionUpdate: "tool_call", toolCallId: ID, title: "make", status: "in_progress", _meta: { caudra: { toolName: "shell" } } } }

describe("a live window", () => {
  function shown(live = true) {
    let session: ChatSession = reduce(emptySession("s", null), [started, printed("line 1\n")])
    const transcript = liveTranscript(session)
    let pageWheels = 0
    let pageDrags = 0
    const container = mount(
      <div onWheel={() => pageWheels++} onTouchMove={() => pageDrags++}>
        <TranscriptContext value={transcript.source}>
          <LiveWindow id={KEY} live={live} empty>
            {null}
          </LiveWindow>
        </TranscriptContext>
      </div>
    )
    const window = container.querySelector<HTMLElement>(`[aria-label="${LIVE_OUTPUT}"]`)!
    if (window) Object.defineProperty(window, "scrollHeight", { configurable: true, get: () => CONTENT_PX })
    const print = (tail: string) => act(() => transcript.set((session = reduce(session, [printed(tail)]))))
    const wheel = (deltaY: number) => act(() => void window.dispatchEvent(new WheelEvent("wheel", { deltaY, bubbles: true })))
    const drag = () => act(() => void window.dispatchEvent(new TouchEvent("touchmove", { bubbles: true })))
    return { container, window, print, wheel, wheels: () => pageWheels, drag, drags: () => pageDrags }
  }

  test("follows what the call prints", () => {
    const { container, window, print } = shown()

    print("line 1\nline 2\n")

    expect(window.textContent).toContain("line 2")
    expect(window.scrollTop).toBe(CONTENT_PX)
    expect(container.textContent).toContain(FOLLOWING)
  })

  test("leaves the wheel to the timeline until the reader clicks or focuses inside", () => {
    const { window, wheel, wheels } = shown()

    wheel(-1)
    expect(wheels()).toBe(1)
    expect(inCapturedWindow(window)).toBe(false)

    act(() => void window.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true })))
    wheel(-1)
    expect(wheels()).toBe(1)
    expect(inCapturedWindow(window)).toBe(true)
  })

  test("leaves a touch drag to the timeline until the reader touches inside, then keeps it", () => {
    const { window, drag, drags } = shown()

    drag()
    expect(drags()).toBe(1)

    act(() => void window.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true })))
    drag()
    expect(drags()).toBe(1)
  })

  test("pauses on what it showed when the reader scrolls back, and resumes on request", () => {
    const { container, window, print, wheel } = shown()
    act(() => window.focus())

    wheel(-1)
    print("line 1\nline 2\n")

    expect(window.textContent).not.toContain("line 2")
    expect(container.textContent).toContain(`${PAUSED} · ${RESUME}`)
    act(() => [...container.querySelectorAll("button")].find((button) => button.textContent === RESUME)!.click())
    expect(window.textContent).toContain("line 2")
    expect(container.textContent).toContain(FOLLOWING)
  })

  test("a key that scrolls back pauses it once focused, and the timeline leaves that key alone", () => {
    const { container, window } = shown()
    act(() => window.focus())

    act(() => void window.dispatchEvent(new KeyboardEvent("keydown", { key: "PageUp", bubbles: true })))

    expect(container.textContent).toContain(PAUSED)
    expect(inCapturedWindow(window)).toBe(true)
  })

  /** A window the reader focused, scrolled back to `top` and paused, while the call printed on. */
  function paused() {
    const view = shown()
    act(() => view.window.focus())
    view.wheel(-1)
    view.window.scrollTop = BACK_PX
    view.print("line 1\nline 2\n")
    const scrolled = (top: number) =>
      act(() => {
        view.window.scrollTop = top
        view.window.dispatchEvent(new Event("scroll"))
      })
    const following = () => view.container.textContent!.includes(FOLLOWING) && view.window.textContent!.includes("line 2")
    return { ...view, scrolled, following }
  }

  const key = (key: string, shiftKey = false) => new KeyboardEvent("keydown", { key, shiftKey, bubbles: true })
  const touch = (type: string, clientY: number) => new TouchEvent(type, { bubbles: true, touches: [{ clientY } as Touch] })
  const TOWARD_THE_END: [string, (window: HTMLElement) => void][] = [
    ["the wheel", (window) => window.dispatchEvent(new WheelEvent("wheel", { deltaY: 1, bubbles: true }))],
    ...["ArrowDown", "PageDown", "End", " "].map((name): [string, (window: HTMLElement) => void] => [`the ${JSON.stringify(name)} key`, (window) => window.dispatchEvent(key(name))]),
    ["a finger", (window) => {
      window.dispatchEvent(touch("touchstart", TOUCH_FROM_PX))
      window.dispatchEvent(touch("touchmove", TOUCH_FROM_PX - BACK_PX))
    }],
    ["its scrollbar", (window) => window.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }))],
  ]

  test.each(TOWARD_THE_END)("scrolled back to its end by %s, it follows again", (_, input) => {
    const { window, scrolled, following } = paused()

    act(() => input(window))
    scrolled(CONTENT_PX - BACK_PX)
    expect(following()).toBe(false)
    scrolled(CONTENT_PX)

    expect(following()).toBe(true)
    expect(window.scrollTop).toBe(CONTENT_PX)
  })

  test("the wheel toward the end of a window paused at its end follows again at once", () => {
    const { window, wheel, scrolled, following } = paused()
    scrolled(CONTENT_PX)

    wheel(1)

    expect(following()).toBe(true)
    expect(window.scrollTop).toBe(CONTENT_PX)
  })

  test("a scroll to its end that the reader did not make leaves it paused", () => {
    const { container, window, scrolled, following } = paused()

    scrolled(CONTENT_PX)
    expect(following()).toBe(false)
    act(() => void window.dispatchEvent(key("ArrowUp")))
    scrolled(CONTENT_PX)
    expect(following()).toBe(false)
    act(() => void window.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true })))
    act(() => void window.ownerDocument.defaultView!.dispatchEvent(new PointerEvent("pointerup")))
    scrolled(CONTENT_PX)
    expect(following()).toBe(false)
    expect(container.textContent).toContain(`${PAUSED} · ${RESUME}`)
  })

  test("a scroll toward the end long after the reader's input leaves it paused, and Shift+Space pauses it", () => {
    const clock = spyOn(performance, "now").mockReturnValue(0)
    try {
      const { window, wheel, scrolled, following } = paused()
      wheel(1)
      clock.mockReturnValue(SCROLL_INPUT_MS + 1)
      scrolled(CONTENT_PX)
      expect(following()).toBe(false)
      act(() => [...window.parentElement!.querySelectorAll("button")].find((button) => button.textContent === RESUME)!.click())
      expect(following()).toBe(true)

      act(() => void window.dispatchEvent(key(" ", true)))
      expect(window.parentElement!.textContent).toContain(PAUSED)
    } finally {
      clock.mockRestore()
    }
  })

  test("a window that is not live takes no focus and captures nothing", () => {
    const { container } = shown(false)

    expect(container.querySelector(`[aria-label="${LIVE_OUTPUT}"]`)).toBeNull()
    expect(container.querySelector("[tabindex]")).toBeNull()
    expect(container.textContent).not.toContain(FOLLOWING)
  })
})

function Tail() {
  return useLiveTail(KEY)
}

describe("a running call's row", () => {
  test("draws again when the call changes, never for what it prints, which only its window reads", () => {
    let session: ChatSession = reduce(emptySession("s", null), [started])
    const transcript = liveTranscript(session)
    const publish = (event: ChatEvent) => act(() => transcript.set((session = reduce(session, [event]))))
    let rowDraws = 0
    function Row() {
      rowDraws++
      useShownItem(KEY)
      return null
    }
    const container = mount(
      <TranscriptContext value={transcript.source}>
        <Row />
        <Tail />
      </TranscriptContext>
    )
    const drawn = rowDraws

    publish(printed("line 1\n"))
    publish(printed("line 1\nline 2\n"))
    expect(container.textContent).toBe("line 1\nline 2\n")
    expect(rowDraws).toBe(drawn)

    publish(settled)
    expect(rowDraws).toBe(drawn + 1)
  })
})

describe("a running call's header", () => {
  test("is not drawn again for what the call prints", async () => {
    let session: ChatSession = reduce(emptySession("s", null), [prompted, windowed])
    const transcript = liveTranscript(session)
    const publish = (event: ChatEvent) => act(() => transcript.set((session = reduce(session, [event]))))
    const container = mount(
      <TranscriptContext value={transcript.source}>
        <ToolRow id={KEY} />
      </TranscriptContext>
    )
    const headers = spyOn(model, "headerOf")
    try {
      for (let line = 1; line <= TAIL_BURST; line++) publish(printed(`line ${line}\n`))
      await act(() => new Promise<void>((resolve) => requestAnimationFrame(() => resolve())))

      expect(container.textContent).toContain(`line ${TAIL_BURST}`)
      expect(headers).toHaveBeenCalledTimes(0)
      publish(settled)
      expect(headers).toHaveBeenCalledTimes(1)
    } finally {
      headers.mockRestore()
    }
  })
})

describe("a held height", () => {
  const observed: ResizeObserverCallback[] = []
  const disconnect = mock(() => undefined)
  const NativeObserver = globalThis.ResizeObserver
  let height = TALL_PX
  const resized = () => act(() => observed.at(-1)!([], {} as ResizeObserver))
  const measured = (element: HTMLElement) => void (element.getBoundingClientRect = () => ({ height }) as DOMRect)

  beforeEach(() => {
    observed.length = 0
    disconnect.mockClear()
    height = TALL_PX
    globalThis.ResizeObserver = class {
      constructor(callback: ResizeObserverCallback) {
        observed.push(callback)
      }
      observe() {}
      unobserve() {}
      disconnect = disconnect
    }
  })
  afterEach(() => {
    globalThis.ResizeObserver = NativeObserver
  })

  test("holds the tallest height while running and lets go once when it settles", () => {
    const follow = mock(() => undefined)
    function Held({ running }: { running: boolean }) {
      return <div ref={useHeldHeight(running)} data-testid="held" />
    }
    const container = document.createElement("div")
    document.body.append(container)
    const root = createRoot(container)
    mounted.push(root)
    const draw = (running: boolean) => act(() => root.render(<FollowOutput value={follow}><Held running={running} /></FollowOutput>))
    draw(true)
    const element = container.querySelector<HTMLElement>('[data-testid="held"]')!
    measured(element)

    resized()
    expect(element.style.minHeight).toBe(`${TALL_PX}px`)
    height = SHORT_PX
    resized()
    expect(element.style.minHeight).toBe(`${TALL_PX}px`)
    height = TALLER_PX
    resized()
    expect(element.style.minHeight).toBe(`${TALLER_PX}px`)

    const followed = follow.mock.calls.length
    draw(false)
    expect(element.style.minHeight).toBe("")
    expect(disconnect).toHaveBeenCalledTimes(1)
    expect(follow.mock.calls.length).toBe(followed + 1)
    draw(false)
    expect(disconnect).toHaveBeenCalledTimes(1)
    expect(observed).toHaveLength(1)
  })

  describe("on a call's row", () => {
    function shownRow(events: ChatEvent[]) {
      let session: ChatSession = reduce(emptySession("s", null), events)
      const transcript = liveTranscript(session)
      const container = mount(
        <TranscriptContext value={transcript.source}>
          <ToolRow id={KEY} />
        </TranscriptContext>
      )
      const body = container.querySelector<HTMLElement>(".tool-body")!
      measured(body)
      resized()
      expect(body.style.minHeight).toBe(`${TALL_PX}px`)
      height = SHORT_PX
      const publish = (event: ChatEvent) => act(() => transcript.set((session = reduce(session, [event]))))
      return { body, publish }
    }

    test("keeps its height after it settles for as long as it is the last row", () => {
      const { body, publish } = shownRow([prompted, windowed, printed("line 1\n")])

      publish(settled)
      resized()
      expect(body.style.minHeight).toBe(`${TALL_PX}px`)

      publish(usage)
      expect(body.style.minHeight).toBe(`${TALL_PX}px`)

      publish(replied)
      expect(body.style.minHeight).toBe("")
    })

    test("keeps the frame and the padding of its window once it settles", () => {
      const { body, publish } = shownRow([prompted, windowed, printed("line 1\n")])
      const card = body.closest<HTMLElement>('[data-testid="tool-card"]')!
      expect(card.dataset.tier).toBe("window")

      publish(settled)

      expect(card.dataset.tier).toBe("card")
      expect(card.querySelector(".tool-body")).toBe(body)
    })

    test("lets go of the height of a run left behind once a new run starts under its id, and holds the new run's own", () => {
      const early: ChatEvent = { type: "update", update: { sessionUpdate: "tool_call", toolCallId: ID, title: "make", status: "in_progress", _meta: { caudra: { toolName: "shell", card: SHELL_CARD, provenance: "early" } } } }
      const left: ChatEvent = { type: "update", update: { sessionUpdate: "tool_call_update", toolCallId: ID, status: "failed", _meta: { caudra: { outcome: "cancelled", provenance: "abandoned", abandoned: { reason: "stream_reset", finished: false } } } } }
      const writtenAgain: ChatEvent = { type: "update", update: { sessionUpdate: "tool_call", toolCallId: ID, title: "make", _meta: { caudra: { toolName: "shell", card: SHELL_CARD, provenance: null, abandoned: null, outcome: null, stage: "drafting" } } } }
      const { body, publish } = shownRow([prompted, early, printed("line 1\n")])

      publish(left)
      expect(body.style.minHeight).toBe(`${TALL_PX}px`)

      publish(writtenAgain)
      expect(body.isConnected).toBe(true)
      expect(body.style.minHeight).toBe("")
      resized()
      expect(body.style.minHeight).toBe(`${SHORT_PX}px`)
    })

    test("holds nothing once a call under a later row is left without an end", () => {
      const { body, publish } = shownRow([prompted, windowed, replied])

      publish({ type: "turn-ended", promptId: PROMPT, stopReason: "cancelled", error: null })

      expect(body.style.minHeight).toBe("")
    })
  })
})
