import { afterEach, beforeEach, describe, expect, jest, spyOn, test } from "bun:test"
import type { SessionUpdate } from "@agentclientprotocol/sdk"
import { readFileSync } from "node:fs"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"
import { createPortal } from "react-dom"

import { ChatPane } from "#web/chat/chat-pane"
import { setDensity, type Density } from "#web/chat/density"
import { JUMP_TO_LATEST as JUMP } from "@/chat/follow"
import { FIND_LANE, MessageList, type EarlierPage } from "#web/chat/message-list"
import { EARLIER_FAILED, LOADING_EARLIER, TRY_AGAIN } from "@/chat/children/words"
import { CLOSE_FIND } from "@/chat/navigation"
import { CALL_UNAVAILABLE, FINDING_CALL, SHOWING_CALL } from "@/chat/reveal"
import { ASSISTANT_LABEL, compileReview } from "@/chat/review"
import { THINKING_LABEL, THOUGHT_LABEL } from "@/chat/reasoning-summary"
import { TODO_TOOL } from "@/chat/todos/model"
import { ARGUMENTS_CHANGED } from "@/chat/tools/model"
import { ALL_ABANDONED } from "@/chat/tools/summary"
import { emptySession, reduce } from "@/chat/reducer"
import { ServicesContext, usePicked, useSessionTranscript, type TranscriptSource } from "@/chat/transcript"
import type { ChatEvent, ChatSession } from "@/chat/types"
import { createAppStore, StoreContext, type AppStore } from "@/store"
import { fakeIntersections, FakeObserver, restoreIntersections } from "#web/test/intersection"
import { shownList } from "#web/test/plain-list"
import { liveTranscript } from "@/test/transcript"

const SESSION = "s1"
const DIR = "/proj"
const BURST = 40
const SPACE_LEFT_PX = 120
const VIEW_TOP_PX = 100
const MORE_THAN_A_VIEW = 80
const SCROLL_HEIGHT_PX = 1_000
const SCROLL_VIEW_PX = 100
const SCROLL_READING_PX = 800
const FRACTIONAL_END_PX = SCROLL_HEIGHT_PX - SCROLL_VIEW_PX - 0.7
const TIMELINE = '[data-testid="timeline"]'
const OPEN_CARD = { collapsed: false, compact: false, write: false, row: true, live: null, label: "Running" }
const READ_CARD = { collapsed: true, compact: false, write: false, row: true, live: null, label: "Read", family: "file_read" }
const SHELL_CARD = { collapsed: false, compact: false, write: false, row: false, live: null, label: "Shell", family: "shell", window: true }
const SHELL_FIXTURE = JSON.parse(readFileSync(new URL("./fixtures/structured/Shell.json", import.meta.url), "utf8"))
const TOOL_CARD = '[data-testid="tool-card"]'
const WORK_GROUP = '[data-testid="work-group"]'
const NOTICE = '[data-testid="notice"]'
const TURN_ERROR = "The provider closed the stream"

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

function mount(node: ReactNode): HTMLElement {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  act(() => root.render(node))
  return container
}

function says(update: SessionUpdate): ChatEvent {
  return { type: "update", update }
}

const prompt = (id: string): ChatEvent => says({ sessionUpdate: "user_message_chunk", messageId: id, content: { type: "text", text: `Prompt ${id}` } })
const reply = (id: string, text: string): ChatEvent => says({ sessionUpdate: "agent_message_chunk", messageId: id, content: { type: "text", text } })
const call = (id: string): ChatEvent =>
  says({ sessionUpdate: "tool_call", toolCallId: id, title: id, status: "in_progress", _meta: { caudra: { toolName: "python_execution", card: OPEN_CARD } } })
const done = (id: string): ChatEvent => says({ sessionUpdate: "tool_call_update", toolCallId: id, status: "completed" })
const read = (id: string): ChatEvent =>
  says({ sessionUpdate: "tool_call", toolCallId: id, title: id, status: "in_progress", _meta: { caudra: { toolName: "file_read", card: READ_CARD } } })
const shell = (id: string): ChatEvent =>
  says({ sessionUpdate: "tool_call", toolCallId: id, title: id, status: "in_progress", _meta: { caudra: { toolName: "shell", card: SHELL_CARD } } })
const printed = (id: string, tail: string): ChatEvent => ({ type: "structured", notification: { sessionId: SESSION, runId: 1, event: { type: "shellOutput", toolCallId: id, tail, bytes: tail.length } } })
const exited = (id: string): ChatEvent =>
  says({ sessionUpdate: "tool_call_update", toolCallId: id, status: "completed", _meta: { caudra: { output: { Shell: { ...SHELL_FIXTURE.output.Shell, exit_code: 1 } } } } })

const abandoned = (id: string, status: "completed" | "failed", finished: boolean): ChatEvent =>
  says({
    sessionUpdate: "tool_call_update",
    toolCallId: id,
    status,
    _meta: { caudra: { provenance: "abandoned", abandoned: { reason: finished ? "not_claimed" : "stream_reset", finished }, ...(finished ? {} : { outcome: "cancelled" }) } },
  })

const cancelled = (id: string): ChatEvent => says({ sessionUpdate: "tool_call_update", toolCallId: id, status: "failed", _meta: { caudra: { outcome: "cancelled" } } })

const revised = (id: string): ChatEvent =>
  says({ sessionUpdate: "tool_call_update", toolCallId: id, status: "completed", _meta: { caudra: { provenance: "adopted", revised: true } } })

/** A turn with a reply, two calls still running, and a second reply. */
function working(): ChatSession {
  return reduce({ ...emptySession(SESSION, DIR), readiness: "ready" }, [prompt("u1"), reply("a1", "Looking."), call("c1"), call("c2"), reply("a2", "So far")])
}

const nextFrame = () => act(() => new Promise<void>((resolve) => requestAnimationFrame(() => resolve())))

/** What React committed inside each row, and how often the list drew, since the last call. */
function committed(): { list: number; rows: Record<string, number> } {
  const seen = { list: shownList.renders, rows: shownList.commits }
  shownList.renders = 0
  shownList.commits = {}
  return seen
}

/** A store that never hears from a server. */
function quietStore(): AppStore {
  return createAppStore({
    fetch: () => new Promise(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
}

beforeEach(() => {
  shownList.scrolls.length = 0
})

test("a local prompt without a saved message id renders its review by role", () => {
  const text = compileReview([{ label: ASSISTANT_LABEL, quote: "Earlier reply", comment: "Clarify this." }])
  const session = reduce(emptySession(SESSION, DIR), [{ type: "prompt-sent", promptId: "local-review", text }])
  const container = mount(<MessageList transcript={liveTranscript(session).source} sessionId="local-review" />)
  expect(container.querySelector('[data-row-key="prompt:local-review"] [data-testid="review-card"]')?.textContent).toContain("Clarify this.")
})

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

describe("what a change to the transcript draws again", () => {
  test("readers share one subscription and skip other conversations", () => {
    const store = quietStore()
    const a = working()
    store.setState({ sessions: { [SESSION]: a } })
    const subscribe = spyOn(store, "subscribe")
    let reads = 0
    function Readers() {
      const source = useSessionTranscript(SESSION)
      const count = usePicked(source, transcript => {
        reads++
        return Object.keys(transcript.entities).length
      })
      const last = usePicked(source, transcript => Object.keys(transcript.entities).at(-1))
      return <output>{count}:{last}</output>
    }
    const host = mount(<StoreContext value={store}><Readers /></StoreContext>)
    expect(subscribe).toHaveBeenCalledTimes(1)
    const before = reads
    act(() => store.setState({ sessions: { [SESSION]: a, other: emptySession("other", DIR) } }))
    expect(reads).toBe(before)
    act(() => store.setState({ sessions: { [SESSION]: reduce(a, [reply("more", "Latest")]) } }))
    expect(host.textContent).toBe("6:agent:more")
    act(() => store.setState({ sessions: {} }))
    expect(host.textContent).toBe("0:")
  })

  function shown(session: ChatSession): { store: AppStore; container: HTMLElement } {
    const store = quietStore()
    store.setState({ chatConnection: "open", sessions: { [SESSION]: session }, activeSessionId: SESSION })
    const container = mount(
      <StoreContext value={store}>
        <ChatPane sessionId={SESSION} />
      </StoreContext>
    )
    committed()
    return { store, container }
  }

  function publish(store: AppStore, events: ChatEvent[]) {
    act(() => store.setState({ sessions: { [SESSION]: reduce(store.getState().sessions[SESSION]!, events) } }))
  }

  test("a burst of text commits the message it streams into, and neither the list nor any other row", () => {
    const { store, container } = shown(working())

    for (let chunk = 0; chunk < BURST; chunk++) publish(store, [reply("a2", ` word${chunk}`)])

    expect(container.textContent).toContain(`word${BURST - 1}`)
    expect(committed()).toEqual({ list: 0, rows: { "agent:a2": BURST } })
  })

  test.each([
    ["long paragraph", "Text. ".repeat(700), 100],
    ["reply with several paragraphs", "A short paragraph. ".repeat(36) + "\n\nNext", 50],
    ["footnote", "Reply.[^1]\n\n[^1]: Source.\n\nParagraph", 150],
  ] as const)("a live %s paints a burst together, then shows its final chunk without waiting", (_, start, interval) => {
    jest.useFakeTimers()
    try {
      const { store, container } = shown(reduce(working(), [{ type: "turn-started", promptId: "p1" }, reply("live", start)]))
      const burst = Array.from({ length: BURST }, (_, i) => ` word${i}`)
      for (const word of burst) publish(store, [reply("live", word)])
      expect(committed()).toEqual({ list: 0, rows: {} })
      act(() => jest.advanceTimersByTime(interval))
      expect(container.textContent).toContain(burst.join("").trim())
      expect(committed()).toEqual({ list: 0, rows: { "agent:live": 1 } })
      publish(store, [reply("live", " **done**")])
      publish(store, [{ type: "turn-ended", promptId: "p1", stopReason: "end_turn", error: null }])
      expect(container.textContent).toContain(`${burst.join("").trim()} done`)
    } finally {
      jest.useRealTimers()
    }
  })

  test("a continuous reply keeps painting without a gap between chunks", () => {
    jest.useFakeTimers()
    try {
      const { store, container } = shown(reduce(working(), [{ type: "turn-started", promptId: "p1" }, reply("live", "Long reply. ".repeat(36))]))
      const tickMs = 10
      const ticksPerPaint = 5
      for (let i = 1; i <= BURST; i++) {
        publish(store, [reply("live", ` word${i}`)])
        act(() => jest.advanceTimersByTime(tickMs))
        if (i % ticksPerPaint === 0) expect(container.textContent).toContain(`word${i}`)
      }
    } finally {
      jest.useRealTimers()
    }
  })

  test("a hidden page skips live reply paints and catches up on return, even with a pending paint", () => {
    const hidden = Object.getOwnPropertyDescriptor(document, "hidden")
    const hide = (value: boolean) => {
      Object.defineProperty(document, "hidden", { configurable: true, value })
      act(() => void document.dispatchEvent(new Event("visibilitychange")))
    }
    jest.useFakeTimers()
    try {
      const { store, container } = shown(reduce(working(), [{ type: "turn-started", promptId: "p1" }, reply("live", "Already here. ".repeat(32))]))
      publish(store, [reply("live", "Before hiding.")])
      hide(true)
      publish(store, [reply("live", " While hidden.")])
      act(() => jest.advanceTimersByTime(200))
      expect(container.textContent).not.toContain("While hidden.")
      hide(false)
      expect(container.textContent).toContain("Before hiding. While hidden.")
      hide(true)
      publish(store, [reply("live", " **Finished.**"), { type: "turn-ended", promptId: "p1", stopReason: "end_turn", error: null }])
      expect(container.textContent).not.toContain("Finished.")
      expect(container.textContent).toContain("While hidden.")
      hide(false)
      expect(container.querySelector("[data-testid=agent-message] strong")?.textContent).toBe("Finished.")
      expect(container.querySelector(".markdown[data-streaming]")).toBeNull()
    } finally {
      if (hidden) Object.defineProperty(document, "hidden", hidden)
      else Reflect.deleteProperty(document, "hidden")
      jest.useRealTimers()
    }
  })

  test("a call that settles commits its own card, and no other call's", () => {
    const { store, container } = shown(working())

    publish(store, [done("c1")])

    expect([...container.querySelectorAll('[data-testid="tool-card"]')].map((card) => card.getAttribute("data-status"))).toEqual(["succeeded", "running"])
    expect(committed()).toEqual({ list: 0, rows: { "tool:c1": 1 } })
  })

  test("output streaming into one box commits that row once a frame, and no other box", async () => {
    const { store, container } = shown(reduce({ ...emptySession(SESSION, DIR), readiness: "ready" }, [prompt("u1"), shell("x1"), reply("a1", "Between."), shell("x2")]))
    await nextFrame()
    const rows = committed().rows

    for (let chunk = 0; chunk < BURST; chunk++) publish(store, [printed("x1", `line ${chunk}\n`)])
    await nextFrame()

    expect(container.querySelector('[data-tool="shell"] [data-testid="output-box"]')?.textContent).toContain(`line ${BURST - 1}`)
    expect(rows).toEqual({})
    expect(committed()).toEqual({ list: 0, rows: { "work:tool:x1": 1 } })
  })

  test("a call keeps its node when a second call joins its run", () => {
    const { store, container } = shown(reduce({ ...emptySession(SESSION, DIR), readiness: "ready" }, [prompt("u1"), read("r1")]))
    const first = container.querySelector(TOOL_CARD)

    publish(store, [read("r2")])

    expect(container.querySelectorAll(TOOL_CARD)).toHaveLength(2)
    expect(container.querySelector(TOOL_CARD)).toBe(first)
  })

  test("a folded run still shows a command that exited non-zero", () => {
    const events: ChatEvent[] = [prompt("u1"), { type: "turn-started", promptId: "p1" }, read("f1"), done("f1"), shell("x1"), exited("x1"), read("f2"), done("f2"), { type: "turn-ended", promptId: "p1", stopReason: "end_turn", error: null }]
    const { container } = shown(reduce({ ...emptySession(SESSION, DIR), readiness: "ready" }, events))
    const group = container.querySelector(WORK_GROUP)!

    expect(group.querySelector("[aria-expanded]")?.getAttribute("aria-expanded")).toBe("false")
    expect([...group.querySelectorAll(TOOL_CARD)].map((card) => card.getAttribute("data-tool"))).toEqual(["shell"])
  })

  test("a folded run still shows every call left behind, finished or not, and counts them without calling them failed", () => {
    const events: ChatEvent[] = [
      prompt("u1"),
      { type: "turn-started", promptId: "p1" },
      read("f1"),
      done("f1"),
      shell("x1"),
      abandoned("x1", "completed", true),
      shell("x2"),
      abandoned("x2", "failed", false),
      { type: "turn-ended", promptId: "p1", stopReason: "end_turn", error: null },
    ]
    const { container } = shown(reduce({ ...emptySession(SESSION, DIR), readiness: "ready" }, events))
    const group = container.querySelector(WORK_GROUP)!

    expect(group.querySelector("[aria-expanded]")?.getAttribute("aria-expanded")).toBe("false")
    expect([...group.querySelectorAll(TOOL_CARD)].map((card) => card.getAttribute("data-provenance"))).toEqual(["abandoned", "abandoned"])
    expect(group.querySelector(".tool-summary")?.textContent).toBe("Read 1 file and ran 2 commands · 2 abandoned")
    expect(group.querySelector(".tool-header")?.hasAttribute("data-tone")).toBe(false)
  })

  test("a folded run still shows a cancelled call, and does not call it failed", () => {
    const events: ChatEvent[] = [prompt("u1"), { type: "turn-started", promptId: "p1" }, read("f1"), done("f1"), read("f2"), cancelled("f2"), read("f3"), done("f3"), { type: "turn-ended", promptId: "p1", stopReason: "cancelled", error: null }]
    const { container } = shown(reduce({ ...emptySession(SESSION, DIR), readiness: "ready" }, events))
    const group = container.querySelector(WORK_GROUP)!

    expect(group.querySelector("[aria-expanded]")?.getAttribute("aria-expanded")).toBe("false")
    expect([...group.querySelectorAll(TOOL_CARD)].map((card) => card.getAttribute("data-status"))).toEqual(["cancelled"])
    expect(group.querySelector(".tool-header")?.hasAttribute("data-tone")).toBe(false)
  })

  test("a folded run still shows a call that ran with arguments the response then changed", () => {
    const events: ChatEvent[] = [prompt("u1"), { type: "turn-started", promptId: "p1" }, read("f1"), done("f1"), shell("x1"), revised("x1"), read("f2"), done("f2"), { type: "turn-ended", promptId: "p1", stopReason: "end_turn", error: null }]
    const { container } = shown(reduce({ ...emptySession(SESSION, DIR), readiness: "ready" }, events))
    const group = container.querySelector(WORK_GROUP)!

    expect(group.querySelector("[aria-expanded]")?.getAttribute("aria-expanded")).toBe("false")
    expect([...group.querySelectorAll(TOOL_CARD)].map((card) => card.querySelector(".tool-qualifier")?.textContent)).toEqual([ARGUMENTS_CHANGED])
  })

  test("a folded run whose every call was left behind draws the dash, not a check", () => {
    const events: ChatEvent[] = [
      prompt("u1"),
      { type: "turn-started", promptId: "p1" },
      shell("x1"),
      abandoned("x1", "completed", true),
      shell("x2"),
      abandoned("x2", "failed", false),
      { type: "turn-ended", promptId: "p1", stopReason: "end_turn", error: null },
    ]
    const { container } = shown(reduce({ ...emptySession(SESSION, DIR), readiness: "ready" }, events))
    const slot = container.querySelector(WORK_GROUP)!.querySelector(":scope > .tool-header .tool-mark > .tool-icon + .tool-state")

    expect(slot?.getAttribute("aria-label")).toBe(ALL_ABANDONED)
    expect(slot?.querySelector(".lucide-minus")).not.toBeNull()
    expect(slot?.hasAttribute("data-abandoned")).toBe(true)
  })

  test("an error notice leaves its announcement to the turn announcer, so drawing it again says nothing", () => {
    const failed: ChatEvent[] = [prompt("u1"), { type: "turn-started", promptId: "p1" }, { type: "turn-ended", promptId: "p1", stopReason: null, error: TURN_ERROR }]
    const { container } = shown(reduce({ ...emptySession(SESSION, DIR), readiness: "ready" }, failed))
    const notice = container.querySelector(NOTICE)

    expect(notice?.textContent).toContain(TURN_ERROR)
    expect(notice?.closest('[role="alert"]')).toBeNull()
  })

  test("a thought in the session's running turn says it is thinking, past a notice, until the turn ends", () => {
    const started: ChatEvent[] = [{ type: "turn-started", promptId: "p1" }, says({ sessionUpdate: "agent_thought_chunk", messageId: "t1:thought:0", content: { type: "text", text: "Weighing it" } })]
    const { store, container } = shown(reduce(working(), started))
    const title = () => container.querySelector(".thought-title")?.textContent

    publish(store, [{ type: "notice", text: TURN_ERROR }])
    expect(title()).toBe(THINKING_LABEL)

    publish(store, [{ type: "turn-ended", promptId: "p1", stopReason: "end_turn", error: null }])
    expect(title()).toBe(THOUGHT_LABEL)
  })

  test("a new row draws the list once, and commits no row that was already there but the one whose footer it took", () => {
    const { store } = shown(working())

    publish(store, [call("c3")])

    const { list, rows } = committed()
    expect(list).toBe(1)
    expect(Object.keys(rows).sort()).toEqual(["agent:a2", "tool:c3"])
  })
})

describe("folding finished work", () => {
  const WRITE_CARD = { collapsed: false, compact: false, write: true, row: false, live: null, label: "Write", family: "file_write" }
  const write = (id: string): ChatEvent =>
    says({ sessionUpdate: "tool_call", toolCallId: id, title: id, status: "in_progress", _meta: { caudra: { toolName: "file_write", card: WRITE_CARD } } })
  const TODO_CARD = { collapsed: false, compact: false, write: false, row: false, live: null, label: "Updated todos", family: TODO_TOOL }
  const todo = (id: string): ChatEvent =>
    says({ sessionUpdate: "tool_call", toolCallId: id, title: id, status: "in_progress", _meta: { caudra: { toolName: TODO_TOOL, card: TODO_CARD, output: { TodoList: [{ content: "Fold the list", status: "in_progress", priority: "medium" }] } } } })
  const answered = (id: string): ChatEvent =>
    says({ sessionUpdate: "tool_call", toolCallId: id, title: id, status: "in_progress", _meta: { caudra: { toolName: "question", output: { Answers: [{ header: "Region", labels: ["eu"] }] } } } })
  const failed = (id: string): ChatEvent => says({ sessionUpdate: "tool_call_update", toolCallId: id, status: "failed" })
  const turnEnded: ChatEvent = { type: "turn-ended", promptId: "p1", stopReason: "end_turn", error: null }
  const nextPrompt: ChatEvent = { type: "prompt-sent", promptId: "p2", messageId: "u2", text: "Next." }
  /** Each row's `data-open`: two runs of reads, a command that ran in a window, one that exited non-zero, one cancelled, one left behind, a write, a todo list, answered questions, and a failed read. */
  const ROWS = {
    firstRun: '[data-row-key="work:tool:r1"] [data-testid="work-group"]',
    openedByHand: '[data-row-key="work:tool:r3"] [data-testid="work-group"]',
    ranInWindow: `[data-row-key="work:tool:x1"] ${TOOL_CARD}`,
    exitedNonZero: `[data-row-key="work:tool:x2"] ${TOOL_CARD}`,
    cancelledInWindow: `[data-row-key="work:tool:x3"] ${TOOL_CARD}`,
    leftBehindInWindow: `[data-row-key="work:tool:x4"] ${TOOL_CARD}`,
    wrote: `[data-row-key="tool:w1"] ${TOOL_CARD}`,
    todoList: `[data-row-key="tool:t1"] ${TOOL_CARD}`,
    answers: `[data-row-key="tool:q1"] ${TOOL_CARD}`,
    failedRead: `[data-row-key="work:tool:f1"] ${TOOL_CARD}`,
  }
  const OPEN = { firstRun: "true", openedByHand: "true", ranInWindow: "true", exitedNonZero: "true", cancelledInWindow: "true", leftBehindInWindow: "true", wrote: "true", todoList: "true", answers: "true", failedRead: "true" }
  const FOLDED = { ...OPEN, firstRun: "false", ranInWindow: "false", todoList: "false", answers: "false" }
  let session = 0

  const running = (): ChatSession =>
    reduce({ ...emptySession(SESSION, DIR), readiness: "ready" }, [
      prompt("u1"),
      { type: "turn-started", promptId: "p1" },
      read("r1"), read("r2"), reply("a1", "Read two."),
      read("r3"), read("r4"), reply("a2", "Read two more."),
      shell("x1"), reply("a3", "Ran one."),
      shell("x2"), reply("a4", "Ran another."),
      shell("x3"), reply("a6", "Stopped one."),
      shell("x4"), reply("a7", "Left one."),
      write("w1"), reply("a5", "Wrote one."),
      todo("t1"), reply("a8", "Listed the steps."),
      answered("q1"), reply("a9", "Got the answer."),
      read("f1"),
    ])
  const settled: ChatEvent[] = [...["r1", "r2", "r3", "r4", "x1", "w1", "t1", "q1"].map(done), exited("x2"), cancelled("x3"), abandoned("x4", "failed", false), failed("f1"), turnEnded]

  function shown(source: TranscriptSource, density: Density): HTMLElement {
    const id = `folded-${++session}`
    setDensity(id, density)
    return mount(
      <StoreContext value={quietStore()}>
        <ServicesContext value={{ sessionId: id }}>
          <MessageList transcript={source} sessionId={id} />
        </ServicesContext>
      </StoreContext>
    )
  }

  const opened = (container: HTMLElement) => Object.fromEntries(Object.entries(ROWS).map(([name, row]) => [name, container.querySelector(row)?.getAttribute("data-open")]))

  function openByHand(container: HTMLElement) {
    const toggle = container.querySelector<HTMLElement>(`${ROWS.openedByHand} .tool-toggle`)!
    act(() => toggle.click())
    act(() => toggle.click())
  }

  beforeEach(fakeIntersections)
  afterEach(() => {
    restoreIntersections()
    act(() => setDensity(`folded-${session}`, "auto"))
  })

  test.each<[Density, Record<string, string>, Record<string, string>]>([
    ["auto", OPEN, FOLDED],
    ["compact", FOLDED, FOLDED],
    ["expanded", OPEN, OPEN],
  ])("under %s, work open only because it ran, a todo list and answered questions fold, while a run opened by hand, a non-zero exit, a cancelled call, one left behind, a write and a failure stay open", (density, atTurnEnd, atNextPrompt) => {
    const live = liveTranscript(running())
    const container = shown(live.source, density)
    openByHand(container)
    FakeObserver.reportWithin(container, false)

    act(() => live.set(reduce(live.source.get() as ChatSession, settled)))
    const ended = opened(container)
    act(() => live.set(reduce(live.source.get() as ChatSession, [nextPrompt])))

    expect(ended).toEqual(atTurnEnd)
    expect(opened(container)).toEqual(atNextPrompt)
  })

  describe("while the reader looks at the work", () => {
    /** A turn that ran under Auto and ended, its rows in view or not as `inView` says, or not yet measured for null, then the next prompt. */
    function promptedWith(inView: boolean | null): HTMLElement {
      const live = liveTranscript(running())
      const container = shown(live.source, "auto")
      act(() => live.set(reduce(live.source.get() as ChatSession, settled)))
      if (inView !== null) FakeObserver.reportWithin(container, inView)
      act(() => live.set(reduce(live.source.get() as ChatSession, [nextPrompt])))
      return container
    }

    const FOLDABLE = { firstRun: ROWS.firstRun, ranInWindow: ROWS.ranInWindow, todoList: ROWS.todoList }
    const foldable = (container: HTMLElement) => Object.fromEntries(Object.entries(FOLDABLE).map(([name, row]) => [name, container.querySelector(row)?.getAttribute("data-open")]))

    test.each<[string, boolean | null, string]>([
      ["in view stays open", true, "true"],
      ["before it was measured stays open", null, "true"],
      ["out of view folds", false, "false"],
    ])("work the next prompt finds %s", (_, inView, open) => {
      expect(foldable(promptedWith(inView))).toEqual({ firstRun: open, ranInWindow: open, todoList: open })
    })

    test.each<[string, boolean | null]>([
      ["in view", true],
      ["before it was measured", null],
    ])("work held open %s folds once it leaves the view, and the list keeps the rows in view where they are", (_, inView) => {
      const container = promptedWith(inView)
      const held = foldable(container)

      FakeObserver.reportWithin(container, false)

      expect(held).toEqual({ firstRun: "true", ranInWindow: "true", todoList: "true" })
      expect(foldable(container)).toEqual({ firstRun: "false", ranInWindow: "false", todoList: "false" })
      expect(shownList.props.maintainVisibleContentPosition).toBe(true)
    })
  })

  test.each<[Density, string, string]>([
    ["auto", "folded", "false"],
    ["expanded", "open", "true"],
  ])("under %s, a run read back from history comes back %s", (density, _, open) => {
    const container = shown(liveTranscript(reduce(running(), settled)).source, density)

    expect(container.querySelector(ROWS.firstRun)?.getAttribute("data-open")).toBe(open)
  })

  test.each<[Density, string]>([
    ["auto", "false"],
    ["compact", "false"],
    ["expanded", "true"],
  ])("under %s, a todo list read back from history behind a later prompt comes back open: %s", (density, open) => {
    const container = shown(liveTranscript(reduce(running(), [...settled, nextPrompt])).source, density)

    expect(container.querySelector(ROWS.todoList)?.getAttribute("data-open")).toBe(open)
  })
})

describe("following the transcript's end", () => {
  let session = 0
  const view = (source: ReturnType<typeof liveTranscript>["source"], id = `followed-${session}`) => <MessageList transcript={source} sessionId={id} />
  const timeline = (container: HTMLElement) => container.querySelector<HTMLElement>(TIMELINE)!
  const follows = (container: HTMLElement) => timeline(container).getAttribute("data-follow")
  const jump = (container: HTMLElement) => [...container.querySelectorAll("button")].find((button) => button.textContent?.startsWith(JUMP))

  /** Gives the list more rows than fit, so there is somewhere earlier to go, then wheels toward it. */
  function wheelUp(container: HTMLElement) {
    Object.defineProperty(container.querySelector('[data-testid="message-list"]')!, "scrollHeight", { configurable: true, value: 500 })
    act(() => void timeline(container).dispatchEvent(new WheelEvent("wheel", { deltaY: -40, bubbles: true })))
  }

  function key(container: HTMLElement, name: string) {
    act(() => void timeline(container).dispatchEvent(new KeyboardEvent("keydown", { key: name, bubbles: true })))
  }

  beforeEach(() => void session++)

  test("portaled controls cannot release or resume timeline following", () => {
    const portal = document.createElement("div")
    document.body.append(portal)
    const source = liveTranscript(working()).source
    const container = mount(<MessageList transcript={source} sessionId={`portal-${session}`} turnFooter={() => createPortal(<div tabIndex={0} data-testid="portaled-control">Panel</div>, portal)} />)
    const control = portal.querySelector<HTMLElement>('[data-testid="portaled-control"]')!
    expect(control !== null).toBe(true)
    const scroller = container.querySelector<HTMLElement>('[data-testid="message-list"]')!
    Object.defineProperties(scroller, { scrollHeight: { configurable: true, value: SCROLL_HEIGHT_PX }, clientHeight: { configurable: true, value: SCROLL_VIEW_PX } })
    const fire = (event: Event) => act(() => void control.dispatchEvent(event))
    for (const name of ["Home", "ArrowUp", "PageUp", "ArrowDown", " ", "PageDown"]) fire(new KeyboardEvent("keydown", { key: name, bubbles: true }))
    fire(new WheelEvent("wheel", { deltaY: -40, bubbles: true }))
    fire(new TouchEvent("touchstart", { touches: [{ clientY: 20 } as Touch], bubbles: true }))
    fire(new TouchEvent("touchmove", { touches: [{ clientY: 80 } as Touch], bubbles: true }))
    expect(follows(container)).toBe("following")
    wheelUp(container)
    expect(follows(container)).toBe("released")
    fire(new KeyboardEvent("keydown", { key: "End", bubbles: true }))
    fire(new WheelEvent("wheel", { deltaY: 40, bubbles: true }))
    expect(follows(container)).toBe("released")
  })

  test("a wheel toward earlier rows lets go, and nothing but the reader takes the end up again", () => {
    const live = liveTranscript(working())
    const container = mount(view(live.source))
    expect(follows(container)).toBe("following")
    expect(jump(container)).toBeUndefined()

    wheelUp(container)
    act(() => live.set(reduce(live.source.get() as ChatSession, [reply("a2", " and more"), { type: "turn-ended", promptId: null, stopReason: "end_turn", error: null }])))
    act(() => void window.dispatchEvent(new Event("resize")))

    expect(follows(container)).toBe("released")
    expect(shownList.props.maintainScrollAtEnd).toBe(false)
    expect(jump(container)?.textContent).toBe(`${JUMP} · new activity`)
    act(() => jump(container)!.click())
    expect(follows(container)).toBe("following")
    expect(shownList.scrolls.at(-1)).toBe("end")
    expect(jump(container)).toBeUndefined()
  })

  test("a wheel over a transcript that fits its view, or toward later rows, lets go of nothing", () => {
    const container = mount(view(liveTranscript(working()).source))

    act(() => void timeline(container).dispatchEvent(new WheelEvent("wheel", { deltaY: -40, bubbles: true })))
    act(() => void timeline(container).dispatchEvent(new WheelEvent("wheel", { deltaY: 40, bubbles: true })))

    expect(follows(container)).toBe("following")
  })

  function releasedScroller() {
    const live = liveTranscript(working())
    const container = mount(view(live.source))
    const scroller = container.querySelector<HTMLElement>('[data-testid="message-list"]')!
    Object.defineProperties(scroller, {
      scrollHeight: { configurable: true, value: SCROLL_HEIGHT_PX },
      clientHeight: { configurable: true, value: SCROLL_VIEW_PX },
    })
    scroller.scrollTop = SCROLL_READING_PX
    key(container, "PageUp")
    return { container, scroller, live }
  }

  function scroll(scroller: HTMLElement, top = FRACTIONAL_END_PX) {
    act(() => {
      scroller.scrollTop = top
      scroller.dispatchEvent(new Event("scroll"))
    })
  }

  test("the reader reaching a fractional end resumes, but a programmatic end scroll does not", () => {
    const { container, scroller } = releasedScroller()
    scroll(scroller)
    expect(follows(container)).toBe("released")
    scroll(scroller, SCROLL_READING_PX)
    act(() => void scroller.dispatchEvent(new WheelEvent("wheel", { deltaY: 40, bubbles: true })))
    scroll(scroller)
    expect(follows(container)).toBe("following")
  })

  test.each([
    ["anchoring above the reader", SCROLL_HEIGHT_PX + SCROLL_VIEW_PX, SCROLL_VIEW_PX, SCROLL_READING_PX + SCROLL_VIEW_PX],
    ["growth below the reader", SCROLL_HEIGHT_PX + SCROLL_VIEW_PX, SCROLL_VIEW_PX, SCROLL_READING_PX],
    ["a taller viewport", SCROLL_HEIGHT_PX, SCROLL_VIEW_PX * 2, SCROLL_READING_PX],
    ["clamping after content shrinks", SCROLL_HEIGHT_PX - SCROLL_VIEW_PX * 2, SCROLL_VIEW_PX, SCROLL_READING_PX - SCROLL_VIEW_PX],
  ] as const)("%s alone does not resume a pending downward intent", (_, height, viewport, top) => {
    const { container, scroller } = releasedScroller()
    act(() => void scroller.dispatchEvent(new WheelEvent("wheel", { deltaY: 40, bubbles: true })))
    Object.defineProperties(scroller, { scrollHeight: { value: height }, clientHeight: { value: viewport } })
    scroll(scroller, top)
    expect(follows(container)).toBe("released")
  })

  test.each(["wheel", "scrollbar"])("an old %s input cannot lend intent to a later programmatic scroll", (kind) => {
    const { container, scroller } = releasedScroller()
    const now = spyOn(performance, "now").mockReturnValue(0)
    try {
      if (kind === "wheel") act(() => void scroller.dispatchEvent(new WheelEvent("wheel", { deltaY: 40, bubbles: true })))
      else pressScrollbar(scroller)
      now.mockReturnValue(1_000)
      scroll(scroller)
      expect(follows(container)).toBe("released")
    } finally {
      now.mockRestore()
    }
  })

  test("a captured window's wheel and scroll do not lend intent to the timeline", () => {
    const { container, scroller } = releasedScroller()
    const nested = document.createElement("div")
    nested.dataset.captured = "true"
    scroller.append(nested)
    act(() => void nested.dispatchEvent(new WheelEvent("wheel", { deltaY: 40, bubbles: true })))
    scroll(nested)
    scroll(scroller)
    expect(follows(container)).toBe("released")
  })

  test.each(["wheel", "PageDown", "scrollbar"])("growth during %s still resumes when the reader reaches the end", (kind) => {
    const { container, scroller, live } = releasedScroller()
    if (kind === "wheel") act(() => void scroller.dispatchEvent(new WheelEvent("wheel", { deltaY: 40, bubbles: true })))
    else if (kind === "PageDown") key(container, kind)
    else pressScrollbar(scroller)
    act(() => live.set(reduce(live.source.get() as ChatSession, [reply("a2", " and more")])))
    Object.defineProperty(scroller, "scrollHeight", { value: SCROLL_HEIGHT_PX + SCROLL_VIEW_PX })
    scroll(scroller, FRACTIONAL_END_PX + SCROLL_VIEW_PX)
    expect(follows(container)).toBe("following")
  })

  function pressScrollbar(scroller: HTMLElement) {
    Object.defineProperty(scroller, "clientWidth", { value: SCROLL_VIEW_PX })
    const press = new PointerEvent("pointerdown", { bubbles: true, pointerType: "mouse" })
    Object.defineProperty(press, "offsetX", { value: SCROLL_VIEW_PX })
    act(() => void scroller.dispatchEvent(press))
  }

  test.each([null, "pointerup", "mouseup", "lostpointercapture"])("a scrollbar drag resumes only while the pointer is held (release: %s)", (release) => {
    const { container, scroller } = releasedScroller()
    pressScrollbar(scroller)
    if (release) act(() => void window.dispatchEvent(new Event(release)))
    scroll(scroller)
    expect(follows(container)).toBe(release ? "released" : "following")
  })

  test.each(["wheel", "PageDown", "ArrowDown", " "])("%s resumes a released reader already at the bottom without a scroll event", (kind) => {
    const { container, scroller } = releasedScroller()
    scroll(scroller)
    if (kind === "wheel") act(() => void scroller.dispatchEvent(new WheelEvent("wheel", { deltaY: 40, bubbles: true })))
    else key(container, kind)
    expect(follows(container)).toBe("following")
  })

  test("an uncaptured nested box lets go on wheel up and lends downward intent only at its bottom", () => {
    const { container, scroller } = releasedScroller()
    const nested = document.createElement("div")
    nested.style.overflowY = "auto"
    Object.defineProperties(nested, { scrollHeight: { value: SCROLL_HEIGHT_PX }, clientHeight: { value: SCROLL_VIEW_PX } })
    scroller.append(nested)
    key(container, "End")
    act(() => void nested.dispatchEvent(new WheelEvent("wheel", { deltaY: -40, bubbles: true })))
    expect(follows(container)).toBe("released")
    act(() => void nested.dispatchEvent(new WheelEvent("wheel", { deltaY: 40, bubbles: true })))
    scroll(scroller)
    expect(follows(container)).toBe("released")
    nested.scrollTop = FRACTIONAL_END_PX
    act(() => void nested.dispatchEvent(new WheelEvent("wheel", { deltaY: 40, bubbles: true })))
    expect(follows(container)).toBe("following")
  })

  test("wheel down resumes when a released transcript now fits its viewport", () => {
    const { container, scroller } = releasedScroller()
    Object.defineProperty(scroller, "clientHeight", { value: SCROLL_HEIGHT_PX })
    scroll(scroller, 0)
    act(() => void scroller.dispatchEvent(new WheelEvent("wheel", { deltaY: 40, bubbles: true })))
    expect(follows(container)).toBe("following")
  })

  test.each(["button", "a", "input", "label", "checkbox", "switch", "tab", "option", "menuitem"])("Space belongs to a %s control in both directions", (kind) => {
    const { container, scroller } = releasedScroller()
    const control = document.createElement(["button", "a", "input", "label"].includes(kind) ? kind : "div")
    control.setAttribute("role", kind)
    scroller.append(control)
    scroll(scroller)
    act(() => void control.dispatchEvent(new KeyboardEvent("keydown", { key: " ", bubbles: true })))
    expect(follows(container)).toBe("released")
    key(container, "End")
    act(() => void control.dispatchEvent(new KeyboardEvent("keydown", { key: " ", shiftKey: true, bubbles: true })))
    expect(follows(container)).toBe("following")
  })

  test.each(["ArrowDown", "PageDown"])("%s on a button still counts as downward intent", (name) => {
    const { container, scroller } = releasedScroller()
    const control = document.createElement("button")
    scroller.append(control)
    scroll(scroller)
    act(() => void control.dispatchEvent(new KeyboardEvent("keydown", { key: name, bubbles: true })))
    expect(follows(container)).toBe("following")
  })

  test.each(["PageUp", "Home", "ArrowUp"])("%s lets go, and End follows again", (name) => {
    const container = mount(view(liveTranscript(working()).source))

    key(container, name)
    expect(follows(container)).toBe("released")
    key(container, "End")

    expect(follows(container)).toBe("following")
  })

  test("rows that arrive while the reader is away are counted on the way back", () => {
    const live = liveTranscript(working())
    const container = mount(view(live.source))

    wheelUp(container)
    act(() => live.set(reduce(live.source.get() as ChatSession, [call("c3"), call("c4")])))

    expect(jump(container)?.textContent).toBe(`${JUMP} · 2 new`)
  })

  test("a view that follows goes to the end for each new row and on End, wherever something else scrolled it", () => {
    const live = liveTranscript(working())
    const container = mount(view(live.source))
    shownList.scrolls.length = 0

    act(() => live.set(reduce(live.source.get() as ChatSession, [done("c2"), call("c3")])))
    const afterRow = shownList.scrolls.splice(0)
    key(container, "End")

    expect(afterRow).toEqual(["end"])
    expect(shownList.scrolls).toEqual(["end"])
    expect(follows(container)).toBe("following")
  })

  test("focus that moves to a row above the view lets go, and focus within the view does not", () => {
    const container = mount(view(liveTranscript(working()).source))
    const [above, within] = container.querySelectorAll<HTMLElement>("[data-row-key] button")
    container.querySelector<HTMLElement>('[data-testid="message-list"]')!.getBoundingClientRect = () => new DOMRect(0, VIEW_TOP_PX, 10, 400)
    above.getBoundingClientRect = () => new DOMRect(0, VIEW_TOP_PX - 60, 10, 20)
    within.getBoundingClientRect = () => new DOMRect(0, VIEW_TOP_PX + 60, 10, 20)

    act(() => within.focus())
    const whileWithin = follows(container)
    act(() => above.focus())

    expect(whileWithin).toBe("following")
    expect(follows(container)).toBe("released")
  })

  test("a prompt sent from this page follows again from wherever the reader was", () => {
    const live = liveTranscript(working())
    const container = mount(view(live.source))
    wheelUp(container)

    act(() => live.set(reduce(live.source.get() as ChatSession, [{ type: "prompt-sent", promptId: "p2", messageId: "u2", text: "Next." }])))

    expect(follows(container)).toBe("following")
    expect(shownList.props.anchoredEndSpace).toMatchObject({ anchorIndex: 5 })
  })

  test("the list holds a sent prompt, and every row after it, only until they fill the view", () => {
    const live = liveTranscript(working())
    mount(view(live.source))
    act(() => live.set(reduce(live.source.get() as ChatSession, [{ type: "prompt-sent", promptId: "p2", messageId: "u2", text: "Next." }])))
    const held = shownList.props.anchoredEndSpace as { onSizeChanged: (space: number) => void }

    act(() => held.onSizeChanged(SPACE_LEFT_PX))
    const fitting = shownList.props.anchoredEndSpace
    act(() => held.onSizeChanged(0))

    expect(fitting).toBe(held)
    expect(shownList.props.anchoredEndSpace).toBeUndefined()
  })

  test("a sent prompt with more rows after it than a view shows is not held", () => {
    const live = liveTranscript(working())
    const container = mount(view(live.source))
    const burst = Array.from({ length: MORE_THAN_A_VIEW }, (_, index) => call(`burst-${index}`))

    act(() => live.set(reduce(live.source.get() as ChatSession, [{ type: "prompt-sent", promptId: "p2", messageId: "u2", text: "Next." }])))
    const held = shownList.props.anchoredEndSpace
    act(() => live.set(reduce(live.source.get() as ChatSession, burst)))

    expect(held).toBeDefined()
    expect(shownList.props.anchoredEndSpace).toBeUndefined()
    expect(follows(container)).toBe("following")
  })

  test("a session opens again where the reader left it: at the row they were reading, or at the end", () => {
    const transcript = liveTranscript(working()).source
    const left = mount(view(transcript))
    wheelUp(left)
    left.querySelector<HTMLElement>('[data-row-key="tool:c1"]')!.getBoundingClientRect = () => new DOMRect(0, -30, 10, 80)
    act(() => mounted.pop()!.unmount())

    const reopened = mount(view(transcript))
    const opened = shownList.props
    const elsewhere = mount(view(transcript, "another-session"))

    expect(follows(reopened)).toBe("released")
    expect(opened).toMatchObject({ initialScrollAtEnd: false, initialScrollIndex: { index: 2, viewOffset: -30 } })
    expect(follows(elsewhere)).toBe("following")
    expect(shownList.props).toMatchObject({ initialScrollAtEnd: true, initialScrollIndex: undefined })
  })

  test("rows read before the first one never count as new, and rows after it still do", () => {
    const earlierTurn = [prompt("u0"), reply("a0", "Before.")]
    const base = { ...emptySession(SESSION, DIR), readiness: "ready" as const }
    const live = liveTranscript(reduce(base, [prompt("u1"), reply("a1", "Looking.")]))
    const id = `earlier-${session}`
    const shown = (earlier: EarlierPage) => <MessageList transcript={live.source} sessionId={id} earlier={earlier} />
    const read = () => undefined
    const container = mount(shown({ reading: false, failed: false, read }))
    wheelUp(container)

    act(() => mounted.at(-1)!.render(shown({ reading: true, failed: false, read })))
    act(() => live.set(reduce(base, [...earlierTurn, prompt("u1"), reply("a1", "Looking.")])))
    act(() => mounted.at(-1)!.render(shown({ reading: false, failed: false, read })))
    const afterEarlier = jump(container)?.textContent
    act(() => live.set(reduce(live.source.get() as ChatSession, [call("c1")])))

    expect(container.querySelector('[data-row-key="user:u0"]') !== null).toBe(true)
    expect(afterEarlier).toBe(JUMP)
    expect(jump(container)?.textContent).toBe(`${JUMP} · 1 new`)
  })

  test("the earlier page reads at the top or from its button, which says it reads and offers to try again after a failure", () => {
    let reads = 0
    const read = () => void reads++
    const source = liveTranscript(working()).source
    const shown = (reading: boolean, failed: boolean) => <MessageList transcript={source} sessionId={`trigger-${session}`} earlier={{ reading, failed, read }} />
    const container = mount(shown(false, false))
    const trigger = () => container.querySelector<HTMLButtonElement>('[data-testid="load-earlier"]')!
    const atStart = shownList.props.onStartReached

    act(() => trigger().click())
    act(() => mounted.at(-1)!.render(shown(true, false)))
    const whileReading = { text: trigger().textContent, atStart: shownList.props.onStartReached }
    act(() => trigger().click())
    act(() => mounted.at(-1)!.render(shown(false, true)))
    const failure = container.querySelector('[role="alert"]')?.textContent
    const failedAtStart = shownList.props.onStartReached
    act(() => trigger().click())

    expect(atStart).toBe(read)
    expect(whileReading).toEqual({ text: LOADING_EARLIER, atStart: undefined })
    expect(failure).toBe(EARLIER_FAILED)
    expect(failedAtStart).toBeUndefined()
    expect(trigger().textContent).toBe(TRY_AGAIN)
    expect(reads).toBe(2)
  })

  test("a list kept under its own scope leaves where the reader left the session's list alone", () => {
    const id = `scoped-${session}`
    const transcript = liveTranscript(working()).source
    wheelUp(mount(<MessageList transcript={transcript} sessionId={id} scope={`${id}:side`} />))
    act(() => mounted.pop()!.unmount())

    expect(follows(mount(view(transcript, id)))).toBe("following")
    expect(follows(mount(<MessageList transcript={transcript} sessionId={id} scope={`${id}:side`} />))).toBe("released")
  })
})

describe("revealing a call", () => {
  const REVEALED_ROW = '[data-row-key="tool:c1"]'
  const FOUND = ["tool:c1"]
  const MISSING = ["tool:gone"]
  const said = (container: HTMLElement) => [...container.querySelectorAll('[role="status"]')].map((node) => node.textContent).filter(Boolean)
  const fire = (target: EventTarget, type: string, fields: object = {}) => act(() => void target.dispatchEvent(Object.assign(new Event(type, { bubbles: true }), fields)))

  test("marks the row it scrolled to, gives its control focus, and says so once, until the highlight fades", () => {
    let revealed = 0
    const container = mount(<MessageList transcript={liveTranscript(working()).source} sessionId="reveal-found" reveal={FOUND} onRevealed={() => void revealed++} />)
    const row = container.querySelector<HTMLElement>(REVEALED_ROW)!
    const arrived = { marked: row.dataset.revealed, focused: row.contains(document.activeElement), said: said(container), scrolled: shownList.scrolls.at(-1) }

    fire(row.querySelector(".tool-toggle")!, "animationend", { animationName: "fade-in" })
    const kept = row.dataset.revealed
    fire(row, "animationend", { animationName: "row-revealed" })

    expect(arrived).toEqual({ marked: "true", focused: true, said: [SHOWING_CALL], scrolled: 2 })
    expect(kept).toBe("true")
    expect(row.dataset.revealed).toBeUndefined()
    expect(said(container)).toEqual([])
    expect(revealed).toBe(1)
  })

  test("a still mark, as where motion is reduced, goes once the reader points at the list", () => {
    const container = mount(<MessageList transcript={liveTranscript(working()).source} sessionId="reveal-still" reveal={FOUND} />)
    const row = container.querySelector<HTMLElement>(REVEALED_ROW)!

    fire(row, "pointerdown")

    expect(row.dataset.revealed).toBeUndefined()
  })

  test("reads earlier pages for a call it does not hold, then says the call is unavailable once none are left", () => {
    let reads = 0
    let revealed = 0
    const read = () => void reads++
    const source = liveTranscript(working()).source
    const shown = (earlier: EarlierPage | null) => <MessageList transcript={source} sessionId="reveal-paging" reveal={MISSING} earlier={earlier} onRevealed={() => void revealed++} />
    const container = mount(shown({ reading: false, failed: false, read }))
    const finding = said(container)

    act(() => mounted.at(-1)!.render(shown({ reading: true, failed: false, read })))
    const stillFinding = { said: said(container), revealed }
    act(() => mounted.at(-1)!.render(shown(null)))

    expect(finding).toEqual([FINDING_CALL])
    expect(stillFinding).toEqual({ said: [FINDING_CALL], revealed: 0 })
    expect(reads).toBe(1)
    expect(said(container)).toEqual([CALL_UNAVAILABLE])
    expect(revealed).toBe(1)
    expect(container.querySelector("[data-revealed]")).toBeNull()
  })
})

describe("finding in a conversation", () => {
  const mac = /Mac/.test(navigator.platform)
  const shown = (element: HTMLElement) => {
    element.getClientRects = () => [new DOMRect(0, 0, 10, 10)] as unknown as DOMRectList
  }
  const finds = (container: HTMLElement) => container.querySelector('[role="search"]') !== null
  const pressFind = (target: EventTarget) => act(() => void target.dispatchEvent(new KeyboardEvent("keydown", { key: "f", ctrlKey: !mac, metaKey: mac, bubbles: true })))

  test("opens only in the list whose lane holds focus, else in the list outside any lane", () => {
    const transcript = liveTranscript(working()).source
    const main = mount(<MessageList transcript={transcript} sessionId="find-main" />)
    const side = mount(
      <section {...{ [FIND_LANE]: true }}>
        <button type="button">Close</button>
        <MessageList transcript={transcript} sessionId="find-side" />
      </section>
    )
    for (const timeline of document.querySelectorAll<HTMLElement>(TIMELINE)) shown(timeline)

    pressFind(side.querySelector("button")!)
    const fromSide = [finds(main), finds(side)]
    act(() => void [...document.querySelectorAll<HTMLButtonElement>(`button[aria-label="${CLOSE_FIND}"]`)].forEach((button) => button.click()))
    pressFind(document.body)

    expect(fromSide).toEqual([false, true])
    expect([finds(main), finds(side)]).toEqual([true, false])
  })
})
