import { expect, test } from "@jest/globals"
import { fireEvent, render, screen } from "@testing-library/react-native"

import { thoughtHeader } from "@/chat/reasoning-summary"
import { ConversationRunning } from "@/chat/streaming"
import { fixedTranscript, TranscriptContext } from "@/chat/transcript"
import type { MessageItem } from "@/chat/types"
import { sessionOf } from "@/test/transcript"
import { TimelineItem } from "~/chat/rows"

const KEY = "thought"
const TURN = "turn"
const STRONG = "the parser"
const ITEMS = ["Read it.", "Fix it."]
const THOUGHT = `Start with **${STRONG}** first.\n\n${ITEMS.map((item) => `- ${item}`).join("\n")}\n`
const EMPHASIS_MARK = /\*\*/

test.each([
  ["live", true],
  ["settled", false],
])("a %s thought opens to its reasoning drawn as Markdown", async (_, running) => {
  const item: MessageItem = { type: "message", key: KEY, role: "thought", text: THOUGHT }
  await render(
    <TranscriptContext value={fixedTranscript(sessionOf([item]))}>
      <ConversationRunning value={running}>
        <TimelineItem row={{ kind: "thinking", id: KEY, key: KEY, turn: TURN, size: KEY, footer: null }} />
      </ConversationRunning>
    </TranscriptContext>
  )

  await fireEvent.press(screen.getByText(thoughtHeader(null, running)))

  expect(screen.getByText(STRONG)).toBeOnTheScreen()
  for (const text of ITEMS) expect(screen.getByText(text)).toBeOnTheScreen()
  expect(screen.queryByText(EMPHASIS_MARK)).toBeNull()
})
