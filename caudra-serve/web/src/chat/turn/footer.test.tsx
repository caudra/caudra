import { afterEach, expect, test } from "bun:test"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"
import { renderToStaticMarkup } from "react-dom/server"

import { emptySession, reduce } from "@/chat/reducer"
import { fixedTranscript, TranscriptContext } from "@/chat/transcript"
import { TURN_ACTIONS, TURN_DETAILS, TURN_LABELS, turnDetails, turnSummary } from "@/chat/turn/facts"
import { COPY_PROMPT, COPY_RESPONSE, TurnFooter } from "@/chat/turn/footer"
import type { ChatEvent } from "@/chat/types"
import { createAppStore, StoreContext } from "@/store"

const MESSAGE_ID = "m1"
const PROMPT_ID = "p1"
const STARTED: ChatEvent[] = [
  { type: "update", update: { sessionUpdate: "user_message_chunk", messageId: MESSAGE_ID, content: { type: "text", text: "Fix it" } } },
  { type: "turn-started", promptId: PROMPT_ID },
]
const ENDED: ChatEvent = { type: "turn-ended", promptId: PROMPT_ID, stopReason: "end_turn", error: null }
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
        <TurnFooter sessionId="s" messageId={MESSAGE_ID} />
      </TranscriptContext>
    </StoreContext>
  )
}

const footerOf = (events: readonly ChatEvent[]) => renderToStaticMarkup(footer(events))

test("a running turn offers its menu but no facts yet", () => {
  const markup = footerOf(STARTED)

  expect(markup).toContain(TURN_ACTIONS)
  expect(markup).not.toContain('data-testid="turn-usage"')
})

test("a finished turn shows its facts beside the menu", () => {
  const markup = footerOf([...STARTED, ENDED])

  expect(markup).toContain(TURN_ACTIONS)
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

test("the turn's menu copies its prompt, and its answer once there is one", async () => {
  const items = async (events: readonly ChatEvent[]) => {
    const container = mount(events)
    const trigger = container.querySelector<HTMLElement>(`[aria-label^="${TURN_ACTIONS}"]`)!
    await act(async () => trigger.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true })))
    const shown = [...document.querySelectorAll('[role="menuitem"]')].map((item) => item.textContent)
    for (const root of mounted.splice(0)) act(() => root.unmount())
    document.body.replaceChildren()
    return shown
  }

  expect(await items([...STARTED, ENDED])).toContain(COPY_PROMPT)
  expect(await items([...STARTED, ENDED])).not.toContain(COPY_RESPONSE)
  expect(await items([...STARTED, REPLIED, ENDED])).toEqual(expect.arrayContaining([COPY_PROMPT, COPY_RESPONSE]))
})
