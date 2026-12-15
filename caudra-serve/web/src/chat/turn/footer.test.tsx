import { afterEach, expect, test } from "bun:test"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"
import { renderToStaticMarkup } from "react-dom/server"

import { CITE_CONVERSATION, selectedContext } from "#web/chat/cite-source"
import { CITE_PROMPT, CITE_REPLY } from "@/chat/cite-words"
import { emptySession, reduce } from "@/chat/reducer"
import { MESSAGE_LIST } from "#web/chat/selection-markdown"
import { fixedTranscript, TranscriptContext } from "@/chat/transcript"
import { COPY_PROMPT, COPY_RESPONSE, TURN_DETAILS, TURN_LABELS, turnDetails, turnSummary } from "@/chat/turn/facts"
import { TurnFooter } from "#web/chat/turn/footer"
import type { ChatEvent } from "@/chat/types"
import { createAppStore, StoreContext } from "@/store"

const MESSAGE_ID = "m1"
const PROMPT_ID = "p1"
const STARTED: ChatEvent[] = [
  { type: "update", update: { sessionUpdate: "user_message_chunk", messageId: MESSAGE_ID, content: { type: "text", text: "Fix it" } } },
  { type: "turn-started", promptId: PROMPT_ID },
]
const ENDED: ChatEvent = { type: "turn-ended", promptId: PROMPT_ID, stopReason: "end_turn", error: null }
const QUOTE = "a line worth citing"
const STATUS = "Ready"
const NEXT_PROMPT = `<div data-row-key="prompt" data-kind="prompt"><article data-cite="${CITE_PROMPT}"><p>${QUOTE}</p></article></div>`
const REPLIED: ChatEvent = { type: "update", update: { sessionUpdate: "agent_message_chunk", messageId: "r1", content: { type: "text", text: "Fixed." } } }

const USED: ChatEvent = {
  type: "structured",
  notification: {
    sessionId: "s",
    runId: 1,
    event: { type: "turnUsage", usage: { input_tokens: 12_400, output_tokens: 820, cache_creation_input_tokens: 300, cache_read_input_tokens: 9_000 }, costUsd: 0.04, model: "test/model", provider: "test" },
  },
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.getSelection()?.removeAllRanges()
  document.body.replaceChildren()
})

function footer(events: readonly ChatEvent[]): ReactNode {
  const store = createAppStore({
    fetch: () => new Promise(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: queueMicrotask,
    newPromptId: () => PROMPT_ID,
    setTimeout: () => () => undefined,
  })
  const session = reduce(emptySession("s", null), events, 1_000)
  return (
    <StoreContext value={store}>
      <TranscriptContext value={fixedTranscript(session)}>
        <TurnFooter messageId={MESSAGE_ID} />
      </TranscriptContext>
    </StoreContext>
  )
}

const footerOf = (events: readonly ChatEvent[]) => renderToStaticMarkup(footer(events))

test("a running turn has no menu and no facts yet", () => {
  const markup = footerOf(STARTED)

  expect(markup).not.toContain('aria-haspopup="menu"')
  expect(markup).not.toContain('data-testid="turn-usage"')
})

test("a finished turn shows its facts without a menu", () => {
  const markup = footerOf([...STARTED, ENDED])

  expect(markup).not.toContain('aria-haspopup="menu"')
  expect(markup).toContain('data-testid="turn-usage"')
})

function mount(events: readonly ChatEvent[]): HTMLElement {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  act(() => root.render(footer(events)))
  return container
}

test("a finished turn says only how long it ran, on a button whose click opens who answered and the exact billed counts", async () => {
  const container = mount([...STARTED, USED, ENDED])
  const summary = container.querySelector<HTMLButtonElement>('[data-testid="turn-facts"]')!

  expect(summary.tagName).toBe("BUTTON")
  expect(summary.getAttribute("aria-label")).toBe(`<0.1s · ${TURN_DETAILS}`)
  expect(summary.getAttribute("aria-haspopup")).toBe("dialog")
  expect(summary.getAttribute("aria-expanded")).toBe("false")
  expect(container.querySelector(".turn-facts")?.textContent).toBe("<0.1s")
  await act(async () => summary.click())
  const details = document.querySelector('[data-testid="turn-facts-details"]')

  expect(summary.getAttribute("aria-expanded")).toBe("true")
  expect(details?.querySelector("p")?.textContent).toBe(TURN_DETAILS)
  expect([...details!.querySelectorAll("dt, dd")].map((cell) => cell.textContent)).toEqual([
    TURN_LABELS.model, "test/model", TURN_LABELS.input, "12,400", TURN_LABELS.cacheRead, "9,000", TURN_LABELS.cacheWrite, "300", TURN_LABELS.output, "820", TURN_LABELS.cost, "$0.04",
  ])
})

test("a turn whose summary names the model leaves it out of the details", () => {
  const facts = { running: false, model: "test/model", thinking: "high" }

  expect(turnSummary(facts)).toBe("test/model")
  expect(turnDetails(facts)).toEqual([{ label: TURN_LABELS.thinking, value: "high" }])
})

test.each([
  ["past its turn's time to the status line below, as a triple-click on its last paragraph does once the turn ends, cites the reply", "", ".status-dot", CITE_REPLY],
  ["into the next prompt cites the conversation", NEXT_PROMPT, `[data-cite="${CITE_PROMPT}"] p`, CITE_CONVERSATION],
])("a selection from a reply %s", (_name, next, end, label) => {
  const time = footerOf([...STARTED, REPLIED, USED, ENDED])
  document.body.innerHTML = `
    <div data-cite="${CITE_CONVERSATION}" ${MESSAGE_LIST}>
      <div data-row-key="reply" data-kind="reply"><article data-cite="${CITE_REPLY}"><p>${QUOTE}</p></article>${time}</div>
      ${next}
    </div>
    <div><span class="status-dot"></span>${STATUS}</div>`
  const range = document.createRange()
  const last = document.querySelector(end)!
  range.setStart(document.querySelector("p")!.firstChild!, 0)
  range.setEnd(last, last.childNodes.length)
  document.getSelection()!.addRange(range)

  const context = selectedContext()

  expect(range.toString()).toContain(document.querySelector(".turn-facts")!.textContent!)
  expect(context?.label).toBe(label)
  expect(context?.text).toContain(QUOTE)
})

test("the footer offers only Copy response once there is an answer", () => {
  expect(footerOf([...STARTED, ENDED])).not.toContain(COPY_RESPONSE)
  const markup = footerOf([...STARTED, REPLIED, ENDED])
  expect(markup).toContain(COPY_RESPONSE)
  expect(markup).not.toContain(COPY_PROMPT)
  expect(markup).not.toContain('aria-haspopup="menu"')
})
