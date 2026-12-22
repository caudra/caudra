import { afterEach, expect, spyOn, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { formatElapsed } from "@/chat/clock"
import { emptySession, itemsOf, reduce } from "@/chat/reducer"
import { THINKING_LABEL, THOUGHT_LABEL, thoughtHeader } from "@/chat/reasoning-summary"
import { ConversationRunning } from "@/chat/streaming"
import { LIVE_REASONING, SHOW_REASONING, SHOW_LESS, Thinking } from "#web/chat/thinking"
import { TranscriptContext } from "@/chat/transcript"
import type { ChatEvent, ChatSession, MessageItem } from "@/chat/types"
import { liveTranscript } from "@/test/transcript"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const PROMPT = "p1"
const MESSAGE = "m1"
const TITLE = "Weighing it up"
const BODY = "Both read the same file."
const ANTHROPIC_PARAGRAPHS = ["I will read the local fixture.", "Then I will search it."]
const ANTHROPIC_THOUGHT = ANTHROPIC_PARAGRAPHS.join("\n\n")
const STRONG = "the parser"
const CODE = "parse()"
const ITEMS = ["Read it.", "Fix it."]
const MARKDOWN_THOUGHT = `Start with **${STRONG}** and \`${CODE}\`.\n\n${ITEMS.map((item) => `- ${item}`).join("\n")}\n`
const HUGE_THOUGHT = "Weighing every branch again.\n\n".repeat(100_000)
const FENCE = "**"
const TITLED_CHUNKS = ["**Weigh", "ing it", " up*", "*", "\n", "\nBoth read", " the same file."]
const PARTS = [["First", "One."], ["Second", "Two."]] as const
const THOUGHT_RUN = ":thought:"
const MORE = "\n\nThen I will count what it found."
const TOOK_MS = 9_700
const TIME_SEPARATOR = "· "
const REASONING_PX = 640
const USAGE = { input_tokens: 1, output_tokens: 1, cache_creation_input_tokens: 0, cache_read_input_tokens: 0 }

let root: Root | undefined
afterEach(() => {
  if (root) act(() => root!.unmount())
  root = undefined
  document.body.replaceChildren()
})

function thought(text: string, messageId = MESSAGE): ChatEvent {
  return { type: "update", update: { sessionUpdate: "agent_thought_chunk", messageId, content: { type: "text", text } } }
}

function progress(tokens: number | null | "done"): ChatEvent {
  const thinkingProgress = tokens === "done" ? { done: true } : { estimatedTokens: tokens }
  return { type: "update", update: { sessionUpdate: "agent_thought_chunk", messageId: MESSAGE, content: { type: "text", text: "" }, _meta: { caudra: { thinkingProgress } } } }
}

const ENDED: ChatEvent = { type: "turn-ended", promptId: PROMPT, stopReason: "end_turn", error: null }
const took: ChatEvent = { type: "structured", notification: { sessionId: "s", runId: 1, event: { type: "thinkingDuration", messageId: MESSAGE, durationMs: TOOK_MS } } }
const usage: ChatEvent = { type: "structured", notification: { sessionId: "s", runId: 1, event: { type: "turnUsage", usage: USAGE, costUsd: null, model: "m", provider: "p" } } }

/** The thoughts of the transcript `events` make, drawn, and whatever the test sends next. */
function drawn(...events: ChatEvent[]) {
  let session: ChatSession = reduce(emptySession("s", null), [{ type: "turn-started", promptId: PROMPT }, ...events], Date.now())
  const transcript = liveTranscript(session)
  const host = document.createElement("div")
  document.body.append(host)
  root = createRoot(host)
  const draw = () => act(() => {
    transcript.set(session)
    const thoughts = itemsOf(session).filter((item): item is MessageItem => item.type === "message" && item.role === "thought")
    root!.render(
      <TranscriptContext value={transcript.source}>
        <ConversationRunning value={session.turn !== null}>{thoughts.map((item) => <Thinking key={item.key} item={item} />)}</ConversationRunning>
      </TranscriptContext>
    )
  })
  draw()
  return {
    headers: () => [...host.querySelectorAll('[data-testid="thought"] .thought-title')].map((header) => header.textContent),
    header: () => host.querySelector('[data-testid="thought"] .thought-title')?.textContent ?? null,
    time: () => host.querySelector('[data-testid="thought"] .thought-time')?.textContent ?? null,
    host,
    body: () => host.querySelector('[data-testid="thought"] .thought-body > :first-child')?.textContent ?? "",
    paragraphs: () => [...host.querySelectorAll('[data-testid="thought"] .thought-body p')].map((paragraph) => paragraph.textContent),
    toggle: () => act(() => host.querySelector<HTMLButtonElement>("button.thought-line")!.click()),
    more: () => host.querySelector<HTMLButtonElement>(".thought-more"),
    send: (...more: ChatEvent[]) => {
      session = reduce(session, more, Date.now())
      draw()
    },
  }
}

test("a thought that opens on a bold line is titled by it, and shows only the rest", () => {
  const card = drawn(thought(`**${TITLE}**\n\n${BODY}`), ENDED)
  expect(card.header()).toBe(thoughtHeader(TITLE, false))
  expect(card.more()).toBeNull()
  expect(card.body()).toBe(BODY)
})

test("an Anthropic thought names nothing and is all body", () => {
  const card = drawn(thought(ANTHROPIC_THOUGHT))
  expect(card.header()).toBe(THINKING_LABEL)
  card.send(ENDED)
  expect(card.header()).toBe(THOUGHT_LABEL)
  expect(card.paragraphs()).toEqual(ANTHROPIC_PARAGRAPHS)
})

test("thinking starts before the row mounts, adds the estimate and settles into a single summary", () => {
  const now = spyOn(Date, "now").mockReturnValueOnce(1_000).mockReturnValue(9_700)
  try {
    const card = drawn(progress(null))
    const line = card.host.querySelector(".thought-line")!
    expect(line.tagName).toBe("DIV")
    expect(line.textContent).toBe("Thinking· 8.7s")
    expect(card.host.querySelector(".thought-body")).toBeNull()
    card.send(progress(650), progress(1_350))
    expect(line.textContent).toBe("Thinking· 8.7s· ~1,350 tokens")
    card.send(thought(ANTHROPIC_THOUGHT), progress("done"))
    expect(card.headers()).toEqual([THOUGHT_LABEL])
    expect(card.paragraphs()).toEqual(ANTHROPIC_PARAGRAPHS)
    expect(card.time()).toBeNull()
    expect(card.host.querySelector("time")).toBeNull()
    card.send(took)
    expect(card.time()).toBe(`${TIME_SEPARATOR}${formatElapsed(TOOK_MS)}`)
  } finally {
    now.mockRestore()
  }
})

test.each([
  ["live", [thought(MARKDOWN_THOUGHT)]],
  ["settled", [thought(MARKDOWN_THOUGHT), ENDED]],
])("a %s thought draws its Markdown as a reply does", (_, events) => {
  const card = drawn(...events)
  const body = card.host.querySelector(".thought-body .markdown")!
  expect(body.querySelector("strong")?.textContent).toBe(STRONG)
  expect(body.querySelector("code")?.textContent).toBe(CODE)
  expect([...body.querySelectorAll("li")].map((item) => item.textContent)).toEqual(ITEMS)
})

test("folding a live thought keeps it shut through updates and settlement", () => {
  const card = drawn(thought(ANTHROPIC_THOUGHT))
  expect(card.host.querySelector(`[role="group"][aria-label="${LIVE_REASONING}"] .markdown`)).not.toBeNull()
  card.toggle()
  card.send(thought(MORE), ENDED)
  expect(card.host.querySelector(".thought-body")).toBeNull()
  card.toggle()
  expect(card.host.querySelector(`[role="group"][aria-label="${LIVE_REASONING}"]`)).toBeNull()
  expect(card.paragraphs()).toEqual([...ANTHROPIC_PARAGRAPHS, MORE.trim()])
})

test("a huge thought mounts only its tail by default and nothing when folded", () => {
  const card = drawn(thought(HUGE_THOUGHT), ENDED)
  expect(card.body().length).toBeLessThan(HUGE_THOUGHT.length)
  expect(card.more()?.textContent).toBe(SHOW_REASONING)
  card.toggle()
  expect(card.host.querySelector(".markdown")).toBeNull()
})

test("the full reasoning and its preview can be read in turn", () => {
  const card = drawn(thought(ANTHROPIC_THOUGHT + MORE.repeat(150)), ENDED)
  expect(card.body()).not.toContain(ANTHROPIC_PARAGRAPHS[0])
  act(() => card.more()!.click())
  expect(card.more()?.textContent).toBe(SHOW_LESS)
  expect(card.body()).toContain(ANTHROPIC_PARAGRAPHS[0])
  act(() => card.more()!.click())
  expect(card.body()).not.toContain(ANTHROPIC_PARAGRAPHS[0])
})

test("a live title whose fence closes over several chunks never shows its markup and never blinks", () => {
  const card = drawn()
  const seen: { header: string | null; body: string }[] = []
  for (const chunk of TITLED_CHUNKS) {
    card.send(thought(chunk))
    expect(card.host.querySelector("button.thought-line") !== null).toBe(card.body() !== "")
    seen.push({ header: card.header(), body: card.body() })
  }
  const titled = seen.findIndex(({ header }) => header !== THINKING_LABEL)
  expect(titled).toBeGreaterThan(0)
  expect(seen.slice(0, titled).every(({ body }) => body === "")).toBe(true)
  expect(seen.slice(titled).every(({ header }) => header === thoughtHeader(TITLE, true))).toBe(true)
  expect(seen.some(({ body }) => body.includes(FENCE))).toBe(false)
  expect(seen.at(-1)!.body).toBe(BODY)
  card.send(ENDED)
  expect(card.header()).toBe(thoughtHeader(TITLE, false))
})

test.each([true, false])("a title without a body has no fold when live=%s", (live) => {
  const card = drawn(thought(`**${TITLE}**`))
  if (!live) card.send(ENDED)
  expect(card.header()).toBe(thoughtHeader(TITLE, live))
  expect(card.host.querySelector(".thought-line")?.tagName).toBe("DIV")
  expect(card.host.querySelector(".thought-line")?.hasAttribute("aria-expanded")).toBe(false)
})

test("a long heading stays readable when there is no body to open", () => {
  const title = TITLE.repeat(24)
  const card = drawn(thought(`**${title}**`), ENDED)
  expect(card.header()).toContain(title)
  expect(card.host.querySelector("button.thought-line")).toBeNull()
})

test("each reasoning part the server sends as its own thought shows its own title", () => {
  const card = drawn(...PARTS.map(([title, body], index) => thought(`**${title}**\n\n${body}`, `${MESSAGE}${THOUGHT_RUN}${index}`)), ENDED)
  expect(card.headers()).toEqual(PARTS.map(([title]) => thoughtHeader(title, false)))
})

test("a live thought's clock is blank for its first second, and gives way to the time the server says it took", () => {
  const now = spyOn(Date, "now").mockReturnValue(Date.now())
  try {
    const card = drawn(thought(ANTHROPIC_THOUGHT))
    expect(card.host.querySelector('.thought-time[data-testid="clock"]')).not.toBeNull()
    expect(card.time()).toBe("")

    card.send(took)

    expect(card.header()).toBe(THOUGHT_LABEL)
    expect(card.time()).toBe(`${TIME_SEPARATOR}${formatElapsed(TOOK_MS)}`)
    expect(card.host.querySelector('[data-testid="clock"]')).toBeNull()
  } finally {
    now.mockRestore()
  }
})

test("a thought the server never timed, as a reload replays it, shows no time once settled", () => {
  const card = drawn(thought(ANTHROPIC_THOUGHT), ENDED)

  expect(card.header()).toBe(THOUGHT_LABEL)
  expect(card.time()).toBeNull()
})

test("an open live thought keeps its end in view as it grows, past a request's usage", () => {
  const card = drawn(thought(ANTHROPIC_THOUGHT))
  const window = card.host.querySelector<HTMLElement>(`[role="group"][aria-label="${LIVE_REASONING}"]`)!
  Object.defineProperty(window, "scrollHeight", { configurable: true, get: () => REASONING_PX })

  card.send(usage, thought(MORE))

  expect(card.header()).toBe(THINKING_LABEL)
  expect(window.textContent).toEndWith(MORE.trim())
  expect(window.scrollTop).toBe(REASONING_PX)
})

test("an open live thought keeps its end in view when its Markdown grows later, until the reader pauses it", () => {
  const NativeObserver = globalThis.ResizeObserver
  const observers: ResizeObserverCallback[] = []
  globalThis.ResizeObserver = class extends NativeObserver {
    constructor(callback: ResizeObserverCallback) {
      super(callback)
      observers.push(callback)
    }
  }
  try {
    const card = drawn(thought(ANTHROPIC_THOUGHT))
    const window = card.host.querySelector<HTMLElement>(`[role="group"][aria-label="${LIVE_REASONING}"]`)!
    let height = REASONING_PX
    Object.defineProperty(window, "scrollHeight", { configurable: true, get: () => height })
    const grow = () => {
      height += REASONING_PX
      act(() => observers.forEach((observer) => observer([], {} as ResizeObserver)))
    }
    grow()
    expect(window.scrollTop).toBe(height)
    act(() => window.focus())
    act(() => window.dispatchEvent(new WheelEvent("wheel", { deltaY: -1, bubbles: true })))
    window.scrollTop = 0
    grow()
    expect(window.scrollTop).toBe(0)
    card.send(thought(MORE), ENDED)
    expect(card.body()).not.toContain(MORE.trim())
    expect(window.isConnected).toBe(true)
    act(() => card.host.querySelector<HTMLButtonElement>(".tool-window-control button")!.click())
    expect(card.body()).toContain(MORE.trim())
  } finally {
    globalThis.ResizeObserver = NativeObserver
  }
})
