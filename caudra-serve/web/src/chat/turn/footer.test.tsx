import { expect, test } from "bun:test"
import { renderToStaticMarkup } from "react-dom/server"

import { emptySession, reduce } from "@/chat/reducer"
import { fixedTranscript, TranscriptContext } from "@/chat/transcript"
import { TURN_ACTIONS } from "@/chat/turn/facts"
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

function footerOf(events: readonly ChatEvent[]): string {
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
  return renderToStaticMarkup(
    <StoreContext value={store}>
      <TranscriptContext value={fixedTranscript(session)}>
        <TurnFooter sessionId="s" messageId={MESSAGE_ID} />
      </TranscriptContext>
    </StoreContext>
  )
}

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
