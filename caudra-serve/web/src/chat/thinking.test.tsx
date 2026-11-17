import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { emptySession, itemsOf, reduce } from "@/chat/reducer"
import { THINKING_LABEL, THOUGHT_LABEL, thoughtHeader } from "@/chat/reasoning-summary"
import { Thinking } from "@/chat/thinking"
import { TranscriptContext } from "@/chat/transcript"
import type { ChatEvent, ChatSession, MessageItem } from "@/chat/types"
import { liveTranscript } from "@/test/transcript"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const PROMPT = "p1"
const MESSAGE = "m1"
const TITLE = "Weighing it up"
const BODY = "Both read the same file."
const ANTHROPIC_THOUGHT = "I will read the local fixture.\n\nThen I will search it."
const FENCE = "**"
const TITLED_CHUNKS = ["**Weigh", "ing it", " up*", "*", "\n", "\nBoth read", " the same file."]
const PARTS = [["First", "One."], ["Second", "Two."]] as const
const THOUGHT_RUN = ":thought:"

let root: Root | undefined
afterEach(() => {
  if (root) act(() => root!.unmount())
  root = undefined
  document.body.replaceChildren()
})

function thought(text: string, messageId = MESSAGE): ChatEvent {
  return { type: "update", update: { sessionUpdate: "agent_thought_chunk", messageId, content: { type: "text", text } } }
}

const ENDED: ChatEvent = { type: "turn-ended", promptId: PROMPT, stopReason: "end_turn", error: null }

/** The thoughts of the transcript `events` make, drawn, and whatever the test sends next. */
function drawn(...events: ChatEvent[]) {
  let session: ChatSession = reduce(emptySession("s", null), [{ type: "turn-started", promptId: PROMPT }, ...events])
  const transcript = liveTranscript(session)
  const host = document.createElement("div")
  document.body.append(host)
  root = createRoot(host)
  const draw = () => {
    const thoughts = itemsOf(session).filter((item): item is MessageItem => item.type === "message" && item.role === "thought")
    act(() => root!.render(<TranscriptContext value={transcript.source}>{thoughts.map((item) => <Thinking key={item.key} item={item} />)}</TranscriptContext>))
  }
  draw()
  return {
    headers: () => [...host.querySelectorAll('[data-testid="thought"] .thought-title')].map((header) => header.textContent),
    header: () => host.querySelector('[data-testid="thought"] .thought-title')?.textContent ?? null,
    host,
    body: () => host.querySelector('[data-testid="thought"] .thought-body > :first-child')?.textContent ?? "",
    expand: () => act(() => host.querySelector<HTMLButtonElement>("button.thought-line")!.click()),
    send: (...more: ChatEvent[]) => {
      session = reduce(session, more)
      transcript.set(session)
      draw()
    },
  }
}

test("a thought that opens on a bold line is titled by it, and shows only the rest", () => {
  const card = drawn(thought(`**${TITLE}**\n\n${BODY}`), ENDED)
  expect(card.header()).toBe(thoughtHeader(TITLE, false))
  card.expand()
  expect(card.body()).toBe(BODY)
})

test("an Anthropic thought names nothing and is all body", () => {
  const card = drawn(thought(ANTHROPIC_THOUGHT))
  expect(card.header()).toBe(THINKING_LABEL)
  card.send(ENDED)
  expect(card.header()).toBe(THOUGHT_LABEL)
  card.expand()
  expect(card.body()).toBe(ANTHROPIC_THOUGHT)
})

test("a live title whose fence closes over several chunks never shows its markup and never blinks", () => {
  const card = drawn()
  const seen: { header: string | null; body: string }[] = []
  for (const [index, chunk] of TITLED_CHUNKS.entries()) {
    card.send(thought(chunk))
    if (index === 0) card.expand()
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

test("a settled thought that is only its title draws a plain header, not a fold that opens on nothing", () => {
  const card = drawn(thought(`**${TITLE}**`), ENDED)
  expect(card.header()).toBe(thoughtHeader(TITLE, false))
  expect(card.host.querySelector(".thought-line")?.tagName).toBe("DIV")
  expect(card.host.querySelector("[aria-expanded]")).toBeNull()
  expect(card.host.querySelector("svg.tool-chevron")).toBeNull()
})

test("each reasoning part the server sends as its own thought shows its own title", () => {
  const card = drawn(...PARTS.map(([title, body], index) => thought(`**${title}**\n\n${body}`, `${MESSAGE}${THOUGHT_RUN}${index}`)), ENDED)
  expect(card.headers()).toEqual(PARTS.map(([title]) => thoughtHeader(title, false)))
})
