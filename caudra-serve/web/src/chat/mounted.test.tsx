import { afterEach, beforeEach, describe, expect, jest, mock, spyOn, test } from "bun:test"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { ElicitationSchema } from "@agentclientprotocol/sdk"

import { FormCard } from "@/chat/ask-card"
import { SHOWN_LINES } from "@/chat/budget"
import { ChatPane, CLOSED_PLACEHOLDER, closedNotice, HELD_PLACEHOLDER, REOPEN } from "@/chat/chat-pane"
import { Markdown, WHOLE_PARSE_MS } from "@/chat/markdown"
import { MessageList } from "@/chat/message-list"
import { emptySession } from "@/chat/reducer"
import type { ChatItem, Holder, Readiness } from "@/chat/types"
import { HELD_DETAIL, HELD_UNNAMED_DETAIL, heldTitle } from "@/sessions/held-banner"
import { createAppStore, StoreContext, type AppStore } from "@/store"

const SHOW_MORE = '[data-testid="show-more"]'
const REPLIES = [1, 2]
const MORE = "And more after it."
const noted = (reply: number) => `Reply ${reply} cites a source.[^1]\n\n[^1]: The source of reply ${reply}.`
/** How often a streaming reply grows, once a frame. */
const FRAME_MS = 16
const STREAMED_WINDOWS = 6
const SESSION = "s1"
const DIR = "/proj"
const DRAFT = "a prompt typed while the session loads"
const PROMPT = '[data-testid="prompt"]'
const SEND = '[data-testid="send"]'
const HELD_BANNER = '[data-testid="held-banner"]'
const OPEN_HERE = '[data-testid="open-here"]'
const CLOSED_BANNER = '[data-testid="closed-session"]'
const REOPEN_BUTTON = '[data-testid="reopen-session"]'
const WORKTREE = "/work/app.worktrees/login"
const HOLDER_PID = 4242
const TITLE = "Explain the build"
const manyLines = (count: number) => Array.from({ length: count }, (_, index) => `line ${index}`).join("\n")

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const page = window.location.href
const mounted: Root[] = []

/** Renders `node` into the page and returns where, and how to render it again. */
function mount(node: ReactNode): { container: HTMLElement; render: (next: ReactNode) => void } {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  act(() => root.render(node))
  return { container, render: (next) => act(() => root.render(next)) }
}

function click(element: Element | null | undefined) {
  expect(element).toBeInstanceOf(HTMLElement)
  act(() => (element as HTMLElement).click())
}

/** Lets the whole-document parse that follows a stream land. */
function settle() {
  act(() => jest.advanceTimersByTime(WHOLE_PARSE_MS))
}

beforeEach(() => {
  jest.useFakeTimers()
})

afterEach(() => {
  for (const root of mounted.splice(0)) {
    act(() => root.unmount())
  }
  document.body.replaceChildren()
  jest.useRealTimers()
})

describe("a question's form", () => {
  test("showing more of the question and of a field's description sends no answer", () => {
    const answer = mock(() => undefined)
    const long = manyLines(2 * SHOWN_LINES)
    const schema = {
      type: "object",
      properties: { note: { type: "string", description: long } },
    } as ElicitationSchema
    const { container } = mount(<FormCard ask={{ kind: "form", requestId: 1, message: long, schema }} answer={answer} />)
    let submitted = 0
    container.querySelector("form")!.addEventListener("submit", () => submitted++)

    const expanders = [...container.querySelectorAll(SHOW_MORE)]
    for (const expander of expanders) {
      click(expander)
    }

    expect(expanders.length).toBe(2)
    expect(container.querySelectorAll(SHOW_MORE).length).toBe(0)
    expect(submitted).toBe(0)
    expect(answer).not.toHaveBeenCalled()
  })
})

describe("a reply's footnotes", () => {
  test("each mark and its arrow jump within their own reply and never through the address", () => {
    const scrolled: Element[] = []
    const scroll = spyOn(Element.prototype, "scrollIntoView").mockImplementation(function (this: Element) {
      scrolled.push(this)
    })
    const requests = spyOn(globalThis, "fetch")
    let hashChanges = 0
    window.addEventListener("hashchange", () => hashChanges++)
    const { container } = mount(
      REPLIES.map((reply) => (
        <div key={reply} data-reply={reply}>
          <Markdown text={noted(reply)} />
        </div>
      ))
    )

    try {
      for (const reply of REPLIES) {
        const shown = container.querySelector(`[data-reply="${reply}"]`)!
        const mark = shown.querySelector("sup button")
        click(mark)
        const note = scrolled.at(-1)
        click(shown.querySelector("section[data-footnotes] li button"))

        expect(note?.tagName).toBe("LI")
        expect(shown.contains(note!)).toBe(true)
        expect(note?.textContent).toContain(`The source of reply ${reply}.`)
        expect(scrolled.at(-1)).toBe(mark!)
      }
      expect(scrolled.length).toBe(2 * REPLIES.length)
      expect(hashChanges).toBe(0)
      expect(window.location.href).toBe(page)
      expect(requests).not.toHaveBeenCalled()
    } finally {
      scroll.mockRestore()
      requests.mockRestore()
    }
  })

  test("a reply that streams on keeps its footnote ids and shows what came", () => {
    const ids = (container: Element) => [...container.querySelectorAll("[id]")].map((element) => element.id)
    const { container, render } = mount(<Markdown text={noted(1)} />)
    const before = ids(container)

    render(<Markdown text={`${noted(1)}\n\n${MORE}`} />)
    settle()

    expect(before.length).toBeGreaterThan(0)
    expect(ids(container)).toEqual(before)
    expect(container.textContent).toContain(MORE)
  })

  test("a reply that grows every frame, never pausing, shows what came at least once a window", () => {
    const streamed = (frames: number) =>
      `${noted(1)}\n\n${Array.from({ length: frames + 1 }, (_, frame) => `w${frame}`).join(" ")}`
    const { container, render } = mount(<Markdown text={streamed(0)} />)
    const lagFrames = Math.ceil(WHOLE_PARSE_MS / FRAME_MS) + 1
    const frames = Math.ceil((STREAMED_WINDOWS * WHOLE_PARSE_MS) / FRAME_MS)

    for (let frame = 1; frame <= frames; frame++) {
      render(<Markdown text={streamed(frame)} />)
      act(() => jest.advanceTimersByTime(FRAME_MS))
      if (frame > lagFrames) {
        expect(container.textContent).toContain(`w${frame - lagFrames} `)
      }
    }
  })
})

describe("a transcript the reader follows", () => {
  const reply = (text: string): ChatItem[] => [{ type: "message", key: "reply", role: "agent", text }]

  /** Gives `element` a height that grows with its text and a scroll offset
   * the test reads, since the test page lays nothing out. */
  function measured(element: HTMLElement): { top: () => number; height: () => number } {
    let top = 0
    const height = () => element.textContent?.length ?? 0
    Object.defineProperty(element, "scrollHeight", { get: height })
    Object.defineProperty(element, "clientHeight", { get: () => 0 })
    Object.defineProperty(element, "scrollTop", { get: () => top, set: (value: number) => (top = value) })
    return { top: () => top, height }
  }

  test("ends at the last line when a reply's whole-document parse lands after its last chunk", () => {
    const start = noted(1)
    const { container, render } = mount(<MessageList items={reply(start)} />)
    const scroller = measured(container.querySelector<HTMLElement>('[data-testid="message-list"]')!)

    render(<MessageList items={reply(`${start}\n\n${MORE}`)} />)
    settle()

    expect(container.textContent).toContain(MORE)
    expect(scroller.top()).toBe(scroller.height())
  })
})

describe("a session's composer", () => {
  /** A store showing session `SESSION` at `readiness`, whose sends `takes` decides. */
  function sessionStore(readiness: Readiness, takes: (text: string) => boolean): AppStore {
    const store = createAppStore({
      fetch: async () => Response.json({}),
      storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
      openSocket: () => new Promise(() => undefined),
      route: { read: () => null, write: () => undefined },
      schedule: (flush) => queueMicrotask(flush),
      newPromptId: () => crypto.randomUUID(),
      setTimeout: () => () => undefined,
    })
    store.setState({
      chatConnection: "open",
      sessions: { [SESSION]: { ...emptySession(SESSION, DIR), readiness } },
      activeSessionId: SESSION,
      send: takes,
    })
    return store
  }

  function type(container: HTMLElement, text: string) {
    const prompt = container.querySelector<HTMLTextAreaElement>(PROMPT)!
    const setValue = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!
    act(() => {
      setValue.call(prompt, text)
      prompt.dispatchEvent(new Event("input", { bubbles: true }))
    })
  }

  function enter(container: HTMLElement) {
    act(() => {
      container.querySelector(PROMPT)!.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }))
    })
  }

  const prompt = (container: HTMLElement) => container.querySelector<HTMLTextAreaElement>(PROMPT)!.value
  const sendDisabled = (container: HTMLElement) => container.querySelector<HTMLButtonElement>(SEND)!.disabled

  test("sends nothing and keeps the draft while the session loads, then sends it once", () => {
    const send = mock((_: string) => true)
    const store = sessionStore("loading", send)
    const { container } = mount(
      <StoreContext.Provider value={store}>
        <ChatPane intro={null} />
      </StoreContext.Provider>
    )

    type(container, DRAFT)
    enter(container)
    expect(sendDisabled(container)).toBe(true)
    expect(prompt(container)).toBe(DRAFT)
    expect(send).not.toHaveBeenCalled()
    act(() => store.setState({ sessions: { [SESSION]: { ...emptySession(SESSION, DIR), readiness: "ready" } } }))
    expect(sendDisabled(container)).toBe(false)
    enter(container)

    expect(send.mock.calls).toEqual([[DRAFT]])
    expect(prompt(container)).toBe("")
  })

  test("keeps the draft when the store refuses the send", () => {
    const send = mock((_: string) => false)
    const { container } = mount(
      <StoreContext.Provider value={sessionStore("ready", send)}>
        <ChatPane intro={null} />
      </StoreContext.Provider>
    )

    type(container, DRAFT)
    enter(container)

    expect(send.mock.calls).toEqual([[DRAFT]])
    expect(prompt(container)).toBe(DRAFT)
  })
})

describe("a session another process holds", () => {
  /** Shows session `SESSION` read-only, held by `holder`, and records what it opens. */
  function heldPane(holder: Holder) {
    const store = createAppStore({
      fetch: async () => Response.json({}),
      storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
      openSocket: () => new Promise(() => undefined),
      route: { read: () => null, write: () => undefined },
      schedule: (flush) => queueMicrotask(flush),
      newPromptId: () => crypto.randomUUID(),
      setTimeout: () => () => undefined,
    })
    const open = mock((_: unknown) => undefined)
    store.setState({
      chatConnection: "open",
      sessions: { [SESSION]: { ...emptySession(SESSION, DIR), title: TITLE, readiness: "held", heldBy: holder } },
      activeSessionId: SESSION,
      open,
    })
    const { container } = mount(
      <StoreContext.Provider value={store}>
        <ChatPane intro={null} />
      </StoreContext.Provider>
    )
    return { container, open }
  }

  test.each([
    ["a process it names", HOLDER_PID, HELD_DETAIL],
    ["a process the platform does not name", null, HELD_UNNAMED_DETAIL],
  ])("held by %s, it says so, takes no prompt, and opens here again on asking", (_, pid, detail) => {
    const { container, open } = heldPane({ pid })
    const banner = container.querySelector(HELD_BANNER)
    const prompt = container.querySelector<HTMLTextAreaElement>(PROMPT)!

    expect(banner?.textContent).toContain(heldTitle({ pid }))
    expect(banner?.textContent).toContain(detail)
    expect(prompt.disabled).toBe(true)
    expect(prompt.placeholder).toBe(HELD_PLACEHOLDER)
    expect(container.querySelector<HTMLButtonElement>(SEND)!.disabled).toBe(true)
    click(container.querySelector(OPEN_HERE))

    expect(open.mock.calls).toEqual([[{ id: SESSION, cwd: DIR, title: TITLE }]])
  })
})

describe("a session the server closed for a worktree removal", () => {
  /** Shows session `SESSION` with `readiness`, closed once for `WORKTREE`,
   * and records each reopen. */
  function closedPane(readiness: Readiness) {
    const store = createAppStore({
      fetch: async () => Response.json({}),
      storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
      openSocket: () => new Promise(() => undefined),
      route: { read: () => null, write: () => undefined },
      schedule: (flush) => queueMicrotask(flush),
      newPromptId: () => crypto.randomUUID(),
      setTimeout: () => () => undefined,
    })
    const reopen = mock(() => undefined)
    store.setState({
      chatConnection: "open",
      sessions: { [SESSION]: { ...emptySession(SESSION, WORKTREE), readiness, closedFor: WORKTREE } },
      activeSessionId: SESSION,
      reopen,
    })
    const { container } = mount(
      <StoreContext.Provider value={store}>
        <ChatPane intro={null} />
      </StoreContext.Provider>
    )
    return { container, reopen }
  }

  test("says why it closed, takes no prompt, and Reopen is the way back", () => {
    const { container, reopen } = closedPane("closed")
    const prompt = container.querySelector<HTMLTextAreaElement>(PROMPT)!
    const banner = container.querySelector(CLOSED_BANNER)

    expect(banner?.textContent).toContain(closedNotice(WORKTREE))
    expect(container.querySelector(REOPEN_BUTTON)?.textContent).toBe(REOPEN)
    expect(prompt.disabled).toBe(true)
    expect(prompt.placeholder).toBe(CLOSED_PLACEHOLDER)
    expect(container.querySelector<HTMLButtonElement>(SEND)!.disabled).toBe(true)
    click(container.querySelector(REOPEN_BUTTON))

    expect(reopen).toHaveBeenCalledTimes(1)
  })

  test("while it loads again, it shows no banner and the prompt waits for the load", () => {
    const { container } = closedPane("loading")
    const prompt = container.querySelector<HTMLTextAreaElement>(PROMPT)!

    expect(container.querySelector(CLOSED_BANNER)).toBeNull()
    expect(prompt.disabled).toBe(false)
    expect(prompt.placeholder).not.toBe(CLOSED_PLACEHOLDER)
  })
})
