import { afterEach, beforeEach, describe, expect, mock, test } from "bun:test"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { CHANGES_FEATURE } from "@/acp/changes"
import { TurnChanges } from "@/changes/turn-changes"
import { MessageList } from "@/chat/message-list"
import { sourceOf } from "@/test/transcript"
import { NEAR_MARGIN, useNear } from "@/chat/near"
import type { ChatItem } from "@/chat/types"
import { createAppStore, StoreContext } from "@/store"

const SESSION = "s1"
const MESSAGE = "m0"
const TURNS = 2
const PROBE = "[data-near]"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

class FakeObserver {
  static live = new Set<FakeObserver>()
  targets: Element[] = []
  callback: IntersectionObserverCallback
  options: IntersectionObserverInit
  constructor(callback: IntersectionObserverCallback, options: IntersectionObserverInit = {}) {
    this.callback = callback
    this.options = options
    FakeObserver.live.add(this)
  }
  observe(target: Element) {
    this.targets.push(target)
  }
  disconnect() {
    FakeObserver.live.delete(this)
  }
  report(isIntersecting: boolean) {
    const entries = this.targets.map((target) => ({ target, isIntersecting }) as IntersectionObserverEntry)
    act(() => this.callback(entries, this as unknown as IntersectionObserver))
  }
}

const native = globalThis.IntersectionObserver
const mounted: Root[] = []

function mount(node: ReactNode): HTMLElement {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  act(() => root.render(node))
  return container
}

function Probe() {
  const { ref, near } = useNear()
  return <div ref={ref} data-near={near} />
}

const prompts = (count: number): ChatItem[] =>
  Array.from({ length: count }, (_, index) => ({
    type: "message",
    key: `user:m${index}`,
    role: "user",
    text: `Prompt ${index}`
  }))

beforeEach(() => {
  FakeObserver.live.clear()
  globalThis.IntersectionObserver = FakeObserver as unknown as typeof IntersectionObserver
})

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  globalThis.IntersectionObserver = native
})

describe("near the visible timeline", () => {
  test("a timeline measures nearness against its own scroller", () => {
    const container = mount(
      <MessageList transcript={sourceOf(prompts(TURNS))} sessionId={SESSION} turnFooter={() => <Probe />} />
    )
    const scroller = container.querySelector('[data-testid="message-list"]')
    expect(
      [...FakeObserver.live].map(({ options }) => ({
        timeline: options.root === scroller,
        margin: options.rootMargin
      }))
    ).toEqual(Array.from({ length: TURNS }, () => ({ timeline: true, margin: NEAR_MARGIN })))
  })

  test("outside a timeline the viewport is the root", () => {
    const container = mount(<Probe />)
    const [observer] = FakeObserver.live
    expect({ viewport: observer.options.root === null, margin: observer.options.rootMargin }).toEqual({
      viewport: true,
      margin: NEAR_MARGIN
    })
    observer.report(true)
    expect(container.querySelector(PROBE)?.getAttribute("data-near")).toBe("true")
    observer.report(false)
    expect(container.querySelector(PROBE)?.getAttribute("data-near")).toBe("false")
  })

  test("a turn's changed files load once its row comes near", () => {
    const store = createAppStore({
      fetch: async () => Response.json({}),
      storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
      openSocket: () => new Promise(() => undefined),
      route: { read: () => null, write: () => undefined },
      schedule: (flush) => queueMicrotask(flush),
      newPromptId: () => crypto.randomUUID(),
      setTimeout: () => () => undefined
    })
    const loadChanges = mock(async () => undefined)
    store.setState({ serverFeatures: [CHANGES_FEATURE], loadChanges })
    mount(
      <StoreContext value={store}>
        <TurnChanges sessionId={SESSION} messageId={MESSAGE} />
      </StoreContext>
    )
    const [observer] = FakeObserver.live
    expect(loadChanges).not.toHaveBeenCalled()
    observer.report(true)
    expect(loadChanges).toHaveBeenCalledTimes(1)
    expect(loadChanges).toHaveBeenCalledWith(SESSION)
  })
})
