import { afterEach, expect, test } from "bun:test"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"
import { renderToStaticMarkup } from "react-dom/server"

import { emptySession, reduce } from "@/chat/reducer"
import { fixedTranscript, TranscriptContext } from "@/chat/transcript"
import { BILLED_LABELS, BILLED_TOKENS, TURN_ACTIONS } from "@/chat/turn/facts"
import { TurnFooter } from "@/chat/turn/footer"
import type { ChatEvent } from "@/chat/types"
import { createAppStore, StoreContext } from "@/store"

const MESSAGE_ID = "m1"
const PROMPT_ID = "p1"
const STARTED: ChatEvent[] = [
  { type: "update", update: { sessionUpdate: "user_message_chunk", messageId: MESSAGE_ID, content: { type: "text", text: "Fix it" } } },
  { type: "turn-started", promptId: PROMPT_ID },
]
const ENDED: ChatEvent = { type: "turn-ended", promptId: PROMPT_ID, stopReason: "end_turn", error: null }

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

test("a finished turn's tokens open the provider's exact billed counts, cache apart", async () => {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  act(() => root.render(footer([...STARTED, USED, ENDED])))

  await act(async () => container.querySelector<HTMLElement>('[data-testid="turn-tokens"]')!.click())
  const details = document.querySelector('[data-testid="turn-tokens-details"]')

  expect(container.querySelector('[data-testid="turn-tokens"]')?.textContent).toBe("12.4K in, 820 out")
  expect(details?.querySelector("p")?.textContent).toBe(BILLED_TOKENS)
  expect([...details!.querySelectorAll("dt, dd")].map((cell) => cell.textContent)).toEqual([
    BILLED_LABELS.input, "12,400", BILLED_LABELS.cacheRead, "9,000", BILLED_LABELS.cacheWrite, "300", BILLED_LABELS.output, "820", BILLED_LABELS.cost, "$0.04",
  ])
})
