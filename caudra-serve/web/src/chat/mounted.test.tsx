import { afterEach, beforeEach, describe, expect, jest, mock, spyOn, test } from "bun:test"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"
import * as reactMarkdown from "react-markdown"

import type { ElicitationSchema, SessionConfigOption } from "@agentclientprotocol/sdk"

import { FormCard, PermissionCard } from "#web/chat/ask-card"
import { SESSION_OPTIONS } from "#web/composer/pickers"
import { SHOWN_CHARS, SHOWN_LINES } from "@/chat/budget"
import { MODEL_OPTION } from "@/acp/wire"
import {
  ChatPane,
  MACHINE_NOTICES,
  omittedNote,
  omittedSettingsNote,
} from "#web/chat/chat-pane"
import { Markdown, WHOLE_PARSE_MS } from "#web/chat/markdown"
import { CLOSED_PLACEHOLDER, closedNotice, HELD_PLACEHOLDER, REOPEN } from "@/headless/composer"
import { MessageList } from "#web/chat/message-list"
import { instanceRow, linkedNode, permission, INSTANCE, LINKED } from "@/chat/machine/fixtures"
import { sessionOn, targetKey } from "@/nodes/routing"
import { LOAD_FULL, readablePreview } from "@/chat/deferred-output"
import { DeferredBody } from "#web/chat/deferred-output"
import { emptySession, reduce } from "@/chat/reducer"
import { ServicesContext } from "@/chat/transcript"
import type { ChatItem, ChatSession, Holder, Readiness } from "@/chat/types"
import type { Draft } from "@/composer/draft"
import { Refused } from "@/lib/api"
import { testNodeId } from "@/test/ids"
import { COARSE_POINTER } from "#web/lib/soft-keyboard"
import type { LinkedNode } from "@/nodes/api"
import {
  HELD_DETAIL,
  heldTitle,
  TAKE_OVER_DETAIL,
  TAKE_OVER_NOW_QUESTION,
  TAKING_OVER,
} from "@/headless/held-session"
import { createAppStore, StoreContext, type AppStore } from "@/store"
import { shownList } from "#web/test/plain-list"
import { LONE_SEAT, seated } from "#web/test/seat"
import { sourceOf } from "@/test/transcript"
import { WAITS_FOR_CONNECTION } from "@/chat/outbox"
import { CANCEL_HELD, EDIT_HELD, MAY_HAVE_BEEN_SENT, RESEND_HELD } from "@/headless/held-prompts"

const SHOW_MORE = '[data-testid="show-more"]'
const REPLIES = [1, 2]
const MORE = "And more after it."
const noted = (reply: number) => `Reply ${reply} cites a source.[^1]\n\n[^1]: The source of reply ${reply}.`
/** How often a streaming reply grows, once a frame. */
const FRAME_MS = 16
const STREAMED_WINDOWS = 6
const SESSION = "s1"
const FOCUSED_SESSION = "s2"
const DIR = "/proj"
const DRAFT = "a prompt typed while the session loads"
const PROMPT = '[data-testid="prompt"]'
const SEND = '[data-testid="send"]'
const HELD_BANNER = '[data-testid="held-banner"]'
const OPEN_HERE = '[data-testid="open-here"]'
const TAKE_OVER = '[data-testid="take-over"]'
const TAKE_OVER_NOW = '[data-testid="take-over-now"]'
const CONFIRM_NOW = '[data-testid="confirm-take-over-now"]'
const KEEP_WAITING = '[data-testid="cancel-take-over-now"]'
const TAKE_OVER_PROGRESS = '[data-testid="take-over-progress"]'
const TAKE_OVER_ERROR = '[data-testid="take-over-error"]'
const KEPT = "The terminal holding this session (pid 4242) did not let go of it within 10 s, so it keeps it."
const GATEWAY_TIMEOUT = 504
const WORKING = '[data-testid="status-activity"][data-activity="working"]'
const STOP = '[data-testid="stop"]'
const CLOSED_BANNER = '[data-testid="closed-session"]'
const REOPEN_BUTTON = '[data-testid="reopen-session"]'
const WORKTREE = "/work/app.worktrees/login"
const HOLDER_PID = 4242
const TITLE = "Explain the build"
const STOOD_IN = "[message, 9.0 MiB, not shown in the browser]"
const OMITTED = '[data-testid="picker-omitted"]'
const OMITTED_COUNT = 41
const CHOICE = "provider/model-0"
const CHOICE_NAME = "Model 0"
const POLICY_DENIED = "Saving a permission rule needs a higher link cap"
const PAUSED = "Remote control is paused in this process"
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

describe("deferred structured output", () => {
  test("previews the first UTF-8 page as text, never as JSON, and loads the rest only when asked", async () => {
    const result = "A complete result with a Unicode character λ.\nThen a second line, and a third page."
    const text = JSON.stringify({ Plain: { text: result } })
    const cuts = [text.indexOf("λ") + 1, text.indexOf("second")]
    const starts = [0, ...cuts].map((cut) => new TextEncoder().encode(text.slice(0, cut)).length)
    const bytes = new TextEncoder().encode(text).length
    const outputPage = mock(async (_id: string, handle: string, start: number) => {
      const index = starts.indexOf(start)
      return { handle, bytes, offset: start, nextOffset: starts[index + 1] ?? null, text: text.slice([0, ...cuts][index], cuts[index]) }
    })
    const { container } = mount(<ServicesContext value={{ outputPage }}><DeferredBody id="call" deferred={{ deferred: true, bytes, handle: "output" }} /></ServicesContext>)
    await act(async () => {})
    expect(outputPage).toHaveBeenCalledTimes(1)
    expect(container.querySelector('[data-testid="deferred-preview"]')?.textContent).toBe("A complete result with a Unicode character λ")
    expect(container.textContent).not.toContain('"Plain"')
    expect(container.querySelector("[data-card-kind]")).toBeNull()
    const load = [...container.querySelectorAll("button")].find((button) => button.textContent === LOAD_FULL)
    await act(async () => { click(load) })
    expect(outputPage.mock.calls.map(([, , start]) => start)).toEqual(starts)
    expect(container.querySelector('[data-card-kind="Plain"]')?.textContent).toContain(result)
    expect(container.querySelector('[data-testid="deferred-preview"]')).toBeNull()
  })

  test.each([
    ['{"Shell":{"model_text":"line one\\nline tw', "line one\nline tw"],
    ['{"Mcp":{"blocks":[{"kind":"text","text":"caf\\u00e9 \\u00', "text\ncafé "],
    ['{"Plain":{"text":"done"},"x":"', "done"],
  ])("a first page %p previews as %p", (page, preview) => {
    expect(readablePreview(page)).toBe(preview)
  })

  test("a changed handle fails visibly instead of appending another call's output", async () => {
    const outputPage = mock(async () => ({ handle: "other", bytes: 2, offset: 0, nextOffset: null, text: "{}" }))
    const { container } = mount(<ServicesContext value={{ outputPage }}><DeferredBody id="call" deferred={{ deferred: true, bytes: 2, handle: "output" }} /></ServicesContext>)
    await act(async () => {})
    expect(container.querySelector('[role="alert"]')?.textContent).toContain("The output changed")
    expect(container.querySelector('[data-card-kind]')).toBeNull()
  })
})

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
    const { container } = mount(seated(<FormCard ask={{ kind: "form", requestId: 1, message: long, schema }} answer={answer} seat={LONE_SEAT} />))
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

describe("a reply drawn again", () => {
  test("appending to a long paragraph parses only its unfinished run", () => {
    const text = "Check **results** with `cargo` now. ".repeat(200)
    const { render } = mount(<Markdown streaming text={text} />)
    const parses = spyOn(reactMarkdown, "default")
    try {
      render(<Markdown streaming text={`${text}More.`} />)
      expect(parses).toHaveBeenCalledTimes(1)
      expect(parses.mock.calls[0]![0].children?.length).toBeLessThan(text.length / 2)
    } finally {
      parses.mockRestore()
    }
  })

  test("large replies displace old parses before the block count fills up", () => {
    const page = (index: number) => <Markdown text={String(index).padEnd(SHOWN_CHARS, "x")} />
    const { render } = mount(page(1))
    render(page(2))
    render(page(3))
    const parses = spyOn(reactMarkdown, "default")
    try {
      render(page(1))
      expect(parses).toHaveBeenCalledTimes(1)
    } finally {
      parses.mockRestore()
    }
  })

  test("parses once, however often its row mounts again, and draws as it did", () => {
    const text = "A **settled** reply.\n\nWith a second paragraph."
    const first = mount(<Markdown text={text} />)
    const drawn = first.container.innerHTML
    const parses = spyOn(reactMarkdown, "default")

    for (const root of mounted.splice(0)) act(() => root.unmount())
    const again = mount(<Markdown text={text} />)

    expect(parses).not.toHaveBeenCalled()
    expect(again.container.innerHTML).toBe(drawn)
    parses.mockRestore()
  })
})

describe("a transcript the reader follows", () => {
  const reply = (text: string): ChatItem[] => [{ type: "message", key: "reply", role: "agent", text }]
  /** Each test reads its own session, since a session's view opens as it was left. */
  let session = 0
  const list = (items: ChatItem[], running = false) => <MessageList transcript={sourceOf(items)} sessionId={`followed-${session}`} running={running} />
  beforeEach(() => void session++)
  const follows = (container: HTMLElement) => container.querySelector('[data-testid="timeline"]')?.getAttribute("data-follow")

  test("ends at the last line when a reply's whole-document parse lands after its last chunk", () => {
    const start = noted(1)
    const { container, render } = mount(list(reply(start)))

    render(list(reply(`${start}\n\n${MORE}`)))
    shownList.scrolls.length = 0
    settle()

    expect(container.textContent).toContain(MORE)
    expect(shownList.scrolls).toContain("end")
  })

  test.each(["pending", "echoed", undefined] as const)("only a newly sent local prompt is held at the top of the view, local=%s", (local) => {
    const before = reply(MORE)
    const { container, render } = mount(list(before))
    const sent: ChatItem = { type: "message", key: "user:message-id", role: "user", text: DRAFT, ...(local ? { local } : {}) }
    const heldAt = () => (shownList.props.anchoredEndSpace as { anchorIndex: number } | undefined)?.anchorIndex
    const held = local ? 1 : undefined

    render(list([...before, sent], true))
    expect(heldAt()).toBe(held)
    render(list([...before, sent, { type: "message", key: "reply-2", role: "agent", text: MORE }], true))
    expect(heldAt()).toBe(held)
    render(list([...before, sent, { type: "message", key: "reply-2", role: "agent", text: MORE }]))

    expect(heldAt()).toBe(held)
    expect(shownList.props.maintainScrollAtEnd).toBe(true)
    expect(follows(container)).toBe("following")
  })

  test("replayed prompts and a rewind to an older local prompt keep following and hold nothing", () => {
    const earlier: ChatItem = { type: "message", key: "user:earlier", role: "user", text: DRAFT, local: "echoed" }
    const replayed: ChatItem = { type: "message", key: "user:replayed", role: "user", text: MORE }
    const { container, render } = mount(list([earlier, replayed]))

    render(list([earlier, replayed, ...reply(MORE)]))
    expect(shownList.props.anchoredEndSpace).toBeUndefined()
    render(list([earlier]))

    expect(shownList.props.anchoredEndSpace).toBeUndefined()
    expect(follows(container)).toBe("following")
  })
})

describe("a session's composer", () => {
  /** A store showing session `SESSION` at `readiness`, whose sends `takes` decides. */
  function sessionStore(readiness: Readiness, takes: (sessionId: string, text: string, draft?: Draft) => boolean): AppStore {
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

  test.each(["policy_denied", "paused"] as const)("a %s permission refusal leaves controls enabled only while the node permits control", (kind) => {
    const store = sessionStore("ready", () => true)
    const ask = permission()
    const message = kind === "paused" ? PAUSED : POLICY_DENIED
    const instance = instanceRow(INSTANCE)
    const session = reduce({ ...emptySession(SESSION, DIR, LINKED), readiness: "ready" }, [
      { type: "ask", ask },
      { type: "ask-settled", requestId: ask.requestId },
      { type: "ask-refused", requestId: ask.requestId, kind, message },
      { type: "ask", ask },
    ])
    store.setState({
      sessions: { [SESSION]: session },
      nodeChats: { [targetKey(sessionOn(LINKED, SESSION))]: { connection: "open", ended: null, features: [], models: null } },
      nodeListing: { kind: "listed", nodes: [linkedNode([{ ...instance, policy: { ...instance.policy, paused: kind === "paused" } }])] },
    })
    const { container } = mount(
      <StoreContext.Provider value={store}>
        <ChatPane sessionId={SESSION} />
      </StoreContext.Provider>
    )
    const card = container.querySelector('[data-testid="permission-card"]')!
    expect(card).not.toBeNull()
    expect(card.closest("fieldset")!.disabled).toBe(kind === "paused")
    expect(card.querySelectorAll("button")).toHaveLength(1)
    if (kind === "policy_denied") expect(card.textContent).toContain(message)
    else expect(container.textContent).toContain(message)

    act(() => store.setState({ nodeListing: { kind: "listed", nodes: [linkedNode([instance])] } }))
    expect(card.closest("fieldset")!.disabled).toBe(false)
  })

  test("puts the session's options and the chat's status on the one line under the box, and Send at its edge", () => {
    const store = sessionStore("ready", () => true)
    const { container } = mount(
      <StoreContext.Provider value={store}>
        <ChatPane sessionId={SESSION} />
      </StoreContext.Provider>
    )
    const bar = container.querySelector(".composer-bar")!

    expect(bar.querySelector(`[role="group"][aria-label="${SESSION_OPTIONS}"]`)).not.toBeNull()
    expect(bar.querySelector('.composer-status > [data-testid="status-strip"] [data-testid="status-activity"]')).not.toBeNull()
    expect(container.querySelector(`.composer-editor ${SEND}`)).not.toBeNull()
    expect(container.querySelectorAll('[data-testid="status-strip"]')).toHaveLength(1)
  })

  test("sends nothing and keeps the draft while the session loads, then sends it once", () => {
    const send = mock((_session: string, _text: string, _draft?: Draft) => true)
    const store = sessionStore("loading", send)
    const { container } = mount(
      <StoreContext.Provider value={store}>
        <ChatPane sessionId={SESSION} />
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

    expect(send.mock.calls).toEqual([[SESSION, DRAFT, { text: DRAFT, attachments: [] }]])
    expect(prompt(container)).toBe("")
  })

  test("holds a prompt sent while the chat reconnects, and Edit puts it back in the composer", () => {
    const store = sessionStore("ready", () => true)
    const { send } = store.getInitialState()
    act(() => store.setState({ chatConnection: "reconnecting", send }))
    const { container } = mount(
      <StoreContext.Provider value={store}>
        <ChatPane sessionId={SESSION} />
      </StoreContext.Provider>
    )

    type(container, DRAFT)
    expect(sendDisabled(container)).toBe(false)
    enter(container)

    const held = container.querySelector('[data-testid="held-prompts"]')!
    expect(held.textContent).toContain(DRAFT)
    expect(held.textContent).toContain(WAITS_FOR_CONNECTION)
    expect(prompt(container)).toBe("")
    click([...held.querySelectorAll("button")].find((button) => button.textContent === EDIT_HELD))
    expect(container.querySelector('[data-testid="held-prompts"]')).toBeNull()
    expect(prompt(container)).toBe(DRAFT)
  })

  test("a held prompt that may have gone out offers Resend and Cancel, and Resend lets it wait to go out", () => {
    const store = sessionStore("ready", () => true)
    const draft = { text: DRAFT, attachments: [] }
    act(() => store.setState({
      chatConnection: "reconnecting",
      outbox: [{ sessionId: SESSION, promptId: "p1", messageId: "m1", text: DRAFT, content: [{ type: "text", text: DRAFT }], draft, createdAt: 1, sentOn: null, uncertain: true }],
    }))
    const { container } = mount(
      <StoreContext.Provider value={store}>
        <ChatPane sessionId={SESSION} />
      </StoreContext.Provider>
    )
    const held = () => container.querySelector('[data-testid="held-prompts"]')!
    const labels = () => [...held().querySelectorAll("button")].map((button) => button.textContent || button.getAttribute("aria-label"))

    expect(held().textContent).toContain(MAY_HAVE_BEEN_SENT)
    expect(labels()).toEqual([RESEND_HELD, CANCEL_HELD])
    click([...held().querySelectorAll("button")].find((button) => button.textContent === RESEND_HELD))

    expect(held().textContent).toContain(WAITS_FOR_CONNECTION)
    expect(labels()).toEqual([EDIT_HELD, CANCEL_HELD])
  })

  test.each([
    ["keeps_a_raised_keyboard_on_the_prompt", true],
    ["never_raises_a_lowered_keyboard", false]
  ])("send_on_a_touch_screen_%s", (_name, focused) => {
    const media = spyOn(window, "matchMedia").mockImplementation(
      (query) => ({ matches: query === COARSE_POINTER, media: query, addEventListener: () => {}, removeEventListener: () => {} }) as unknown as MediaQueryList
    )
    try {
      const { container } = mount(
        <StoreContext.Provider value={sessionStore("ready", () => true)}>
          <ChatPane sessionId={SESSION} />
        </StoreContext.Provider>
      )
      type(container, DRAFT)
      const field = container.querySelector<HTMLTextAreaElement>(PROMPT)!
      if (focused) act(() => field.focus())
      else act(() => field.blur())
      click(container.querySelector(SEND))

      expect(prompt(container)).toBe("")
      expect(document.activeElement === field).toBe(focused)
    } finally {
      media.mockRestore()
    }
  })

  test("a session on a machine that went offline says so, sends nothing, and keeps the draft until it links again", () => {
    const node = testNodeId("node")
    const linked: LinkedNode = {
      id: node,
      label: "build box",
      kind: "remote",
      online: false,
      instances: [],
      sessions: { total: 1, offline: 1 },
      scopes: [],
      created_at: null,
      last_seen: null,
      revoked_at: null,
    }
    const send = mock((_session: string, _text: string, _draft?: Draft) => true)
    const store = sessionStore("ready", send)
    store.setState({
      sessions: { [SESSION]: { ...emptySession(SESSION, DIR, node), readiness: "ready" } },
      nodeChats: { [node]: { connection: "open", ended: null, features: [], models: null } },
      nodeListing: { kind: "listed", nodes: [linked] },
    })
    const { container } = mount(
      <StoreContext.Provider value={store}>
        <ChatPane sessionId={SESSION} />
      </StoreContext.Provider>
    )

    type(container, DRAFT)
    enter(container)
    expect(container.querySelector('[data-testid="machine-notice"]')?.textContent).toBe(MACHINE_NOTICES.offline)
    expect(sendDisabled(container)).toBe(true)
    expect(send).not.toHaveBeenCalled()
    act(() => store.setState({ nodeListing: { kind: "listed", nodes: [{ ...linked, online: true }] } }))
    enter(container)

    expect(container.querySelector('[data-testid="machine-notice"]')).toBeNull()
    expect(send.mock.calls).toEqual([[SESSION, DRAFT, { text: DRAFT, attachments: [] }]])
  })

  test("keeps the draft when the store refuses the send", () => {
    const send = mock((_session: string, _text: string, _draft?: Draft) => false)
    const { container } = mount(
      <StoreContext.Provider value={sessionStore("ready", send)}>
        <ChatPane sessionId={SESSION} />
      </StoreContext.Provider>
    )

    type(container, DRAFT)
    enter(container)

    expect(send.mock.calls).toEqual([[SESSION, DRAFT, { text: DRAFT, attachments: [] }]])
    expect(prompt(container)).toBe(DRAFT)
  })

  test("a chat beside the focused one sends to and stops its own session", () => {
    const send = mock((_session: string, _text: string, _draft?: Draft) => true)
    const stop = mock((_session: string) => undefined)
    const store = sessionStore("ready", send)
    store.setState({ activeSessionId: FOCUSED_SESSION, stop })
    const { container } = mount(
      <StoreContext.Provider value={store}>
        <ChatPane sessionId={SESSION} />
      </StoreContext.Provider>
    )

    type(container, DRAFT)
    enter(container)
    act(() => store.setState({ sessions: { [SESSION]: { ...emptySession(SESSION, DIR), readiness: "ready", turn: { promptId: null } } } }))
    click(container.querySelector(STOP))

    expect(send.mock.calls).toEqual([[SESSION, DRAFT, { text: DRAFT, attachments: [] }]])
    expect(stop.mock.calls).toEqual([[SESSION]])
  })
})

describe("a session another process holds", () => {
  /** Shows a refused load held by `holder`, and records what it opens. */
  function heldPane(holder: Holder, takeOver: (sessionId: string, when: string) => Promise<void> = async () => undefined, live: Partial<ChatSession> = {}) {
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
      sessions: { [SESSION]: { ...emptySession(SESSION, DIR), title: TITLE, readiness: "held", blockedBy: holder, ...live } },
      activeSessionId: SESSION,
      open,
      takeOver: mock(takeOver),
    })
    const { container } = mount(
      <StoreContext.Provider value={store}>
        <ChatPane sessionId={SESSION} />
      </StoreContext.Provider>
    )
    return { container, open, takeOver: store.getState().takeOver as ReturnType<typeof mock> }
  }

  test.each([
    ["a process it names", HOLDER_PID, HELD_DETAIL],
    ["a process the platform does not name", null, HELD_DETAIL],
  ])("held by %s, it says so, takes no prompt, and opens here again on asking", (_, pid, detail) => {
    const { container, open } = heldPane({ pid, kind: "process", takeOver: false, listed: false })
    const banner = container.querySelector(HELD_BANNER)
    const prompt = container.querySelector<HTMLTextAreaElement>(PROMPT)!

    expect(banner?.textContent).toContain(heldTitle({ pid, kind: "process", takeOver: false, listed: false }))
    expect(banner?.textContent).toContain(detail)
    expect(container.querySelector(TAKE_OVER)).toBeNull()
    expect(container.querySelector(TAKE_OVER_NOW)).toBeNull()
    expect(prompt.disabled).toBe(true)
    expect(prompt.placeholder).toBe(HELD_PLACEHOLDER)
    expect(container.querySelector<HTMLButtonElement>(SEND)!.disabled).toBe(true)
    click(container.querySelector(OPEN_HERE))

    expect(open.mock.calls).toEqual([[{ id: SESSION, cwd: DIR, title: TITLE }]])
  })

  const disabled = (container: HTMLElement, selector: string) => container.querySelector<HTMLButtonElement>(selector)!.disabled

  test("held by a terminal it can ask, Move to server asks it to let go once its turn ends and shows the wait", () => {
    const { container, takeOver } = heldPane({ pid: HOLDER_PID, kind: "tui", takeOver: true, listed: false }, () => new Promise(() => undefined))

    expect(container.querySelector(HELD_BANNER)?.textContent).toContain(TAKE_OVER_DETAIL)
    expect(container.querySelector(TAKE_OVER_PROGRESS)).toBeNull()
    click(container.querySelector(TAKE_OVER))

    expect(takeOver.mock.calls).toEqual([[SESSION, "idle"]])
    expect(container.querySelector(TAKE_OVER_PROGRESS)?.textContent).toBe(TAKING_OVER.idle)
    expect(disabled(container, TAKE_OVER)).toBe(true)
    expect(disabled(container, TAKE_OVER_NOW)).toBe(true)
  })

  test("Move to server now asks first, and only the confirmation stops the terminal's turn", () => {
    const { container, takeOver } = heldPane({ pid: HOLDER_PID, kind: "tui", takeOver: true, listed: false }, () => new Promise(() => undefined))

    click(container.querySelector(TAKE_OVER_NOW))
    expect(container.querySelector(HELD_BANNER)?.textContent).toContain(TAKE_OVER_NOW_QUESTION)
    click(container.querySelector(KEEP_WAITING))
    expect(container.querySelector(CONFIRM_NOW)).toBeNull()
    expect(takeOver).not.toHaveBeenCalled()
    click(container.querySelector(TAKE_OVER_NOW))
    click(container.querySelector(CONFIRM_NOW))

    expect(takeOver.mock.calls).toEqual([[SESSION, "now"]])
    expect(container.querySelector(TAKE_OVER_PROGRESS)?.textContent).toBe(TAKING_OVER.now)
  })

  test("a take-over the terminal refuses shows what the server said, and may be asked again", async () => {
    const { container, takeOver } = heldPane({ pid: HOLDER_PID, kind: "tui", takeOver: true, listed: false }, async () => {
      throw new Refused(KEPT, GATEWAY_TIMEOUT)
    })

    click(container.querySelector(TAKE_OVER))
    await act(async () => undefined)

    expect(container.querySelector(TAKE_OVER_ERROR)?.textContent).toBe(KEPT)
    expect(container.querySelector(TAKE_OVER_PROGRESS)).toBeNull()
    expect(disabled(container, TAKE_OVER)).toBe(false)
    click(container.querySelector(TAKE_OVER))
    expect(takeOver).toHaveBeenCalledTimes(2)
    expect(container.querySelector(TAKE_OVER_ERROR)).toBeNull()
  })

  test("while its holder runs a turn, it shows working but offers no stop", () => {
    const { container } = heldPane({ pid: HOLDER_PID, kind: "tui", takeOver: true, listed: false }, undefined, { turn: { promptId: null } })

    expect(container.querySelector(WORKING)).not.toBeNull()
    expect(container.querySelector(STOP)).toBeNull()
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
        <ChatPane sessionId={SESSION} />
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

describe("a form that stands in for one too long to show", () => {
  const schema = { type: "object", properties: {} } as ElicitationSchema

  test("offers only to decline, and an enter that would submit sends nothing", () => {
    const answer = mock((_: unknown, __: unknown) => undefined)
    const { container } = mount(
      seated(<FormCard ask={{ kind: "form", requestId: 1, message: STOOD_IN, schema, replaced: true }} answer={answer} seat={LONE_SEAT} />)
    )

    act(() => {
      container.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }))
    })
    expect(answer).not.toHaveBeenCalled()
    expect(container.querySelector('button[type="submit"]')).toBeNull()
    click(container.querySelector('button[type="button"]'))

    expect(answer.mock.calls).toEqual([[1, { action: "decline" }]])
  })
})

describe("a permission request that stands in for one too long to show", () => {
  const options = [
    { optionId: "allow_once", name: "Allow once", kind: "allow_once" as const },
    { optionId: "allow_always", name: "Allow always", kind: "allow_always" as const },
    { optionId: "reject_once", name: "Reject once", kind: "reject_once" as const },
    { optionId: "reject_always", name: "Reject always", kind: "reject_always" as const },
  ]
  const toolCall = { toolCallId: "c", title: STOOD_IN }

  function card(replaced: boolean) {
    const answer = mock((_: unknown, __: unknown) => undefined)
    const { container } = mount(
      <PermissionCard ask={{ kind: "permission", requestId: 1, toolCall, options, replaced }} answer={answer} />
    )
    const buttons = [...container.querySelectorAll("button")]
    return { answer, buttons, labels: buttons.map((button) => button.textContent) }
  }

  test("offers only its rejections and a dismissal, which answers cancelled", () => {
    const { answer, buttons, labels } = card(true)

    expect(labels).toEqual(["Reject once", "Reject always", "Dismiss"])
    click(buttons.at(-1))
    expect(answer.mock.calls).toEqual([[1, { outcome: { outcome: "cancelled" } }]])
  })

  test("one shown whole offers every option", () => {
    expect(card(false).labels).toEqual(options.map((option) => option.name))
  })
})

describe("a picker whose list the host cut short", () => {
  type SelectChoices = Extract<SessionConfigOption, { type: "select" }>["options"]

  /** A select opened under fake timers leaves the page's later tests
   * waiting on timers that never fire. */
  beforeEach(() => {
    jest.useRealTimers()
  })

  function pickerPane(options: SelectChoices, meta: Record<string, unknown>) {
    const store = createAppStore({
      fetch: async () => Response.json({}),
      storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
      openSocket: () => new Promise(() => undefined),
      route: { read: () => null, write: () => undefined },
      schedule: (flush) => queueMicrotask(flush),
      newPromptId: () => crypto.randomUUID(),
      setTimeout: () => () => undefined,
    })
    const option = {
      id: MODEL_OPTION,
      name: "Model",
      type: "select",
      currentValue: CHOICE,
      options,
      _meta: meta,
    } as SessionConfigOption
    store.setState({
      chatConnection: "open",
      sessions: { [SESSION]: { ...emptySession(SESSION, DIR), readiness: "ready", configOptions: [option] } },
      activeSessionId: SESSION,
    })
    const { container } = mount(
      <StoreContext.Provider value={store}>
        <ChatPane sessionId={SESSION} />
      </StoreContext.Provider>
    )
    const trigger = container.querySelector(`[data-testid="picker-${MODEL_OPTION}"]`)!
    act(() => {
      trigger.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }))
    })
  }

  test("a list of settings cut short says how many more it held", () => {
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
      sessions: { [SESSION]: { ...emptySession(SESSION, DIR), readiness: "ready", configOmitted: OMITTED_COUNT } },
      activeSessionId: SESSION,
    })

    const { container } = mount(
      <StoreContext.Provider value={store}>
        <ChatPane sessionId={SESSION} />
      </StoreContext.Provider>
    )

    expect(container.querySelector('[data-testid="settings-omitted"]')?.getAttribute("title")).toBe(
      omittedSettingsNote(OMITTED_COUNT)
    )
  })

  const notes = () => [...document.body.querySelectorAll(OMITTED)].map((note) => note.textContent)
  const offered = () => [...document.body.querySelectorAll('[role="option"]')].map((choice) => choice.textContent)
  const counted = (omitted: number) => ({ caudra: { omitted } })

  test.each([
    ["a flat list", [{ value: CHOICE, name: CHOICE_NAME }], counted(OMITTED_COUNT), [omittedNote(OMITTED_COUNT, false)], [CHOICE_NAME]],
    [
      "a grouped list, within a group and of the groups",
      [{ group: "g", name: "Group", options: [{ value: CHOICE, name: CHOICE_NAME }], _meta: counted(OMITTED_COUNT) }],
      counted(1),
      [omittedNote(OMITTED_COUNT, false), omittedNote(1, true)],
      [CHOICE_NAME],
    ],
    ["a list with no choice left", [], counted(OMITTED_COUNT), [omittedNote(OMITTED_COUNT, false)], []],
  ])("in %s, says how many more it held, offering none of them", (_, options, meta, said, choices) => {
    pickerPane(options as SelectChoices, meta)

    expect(notes()).toEqual(said)
    expect(offered()).toEqual(choices)
  })
})
