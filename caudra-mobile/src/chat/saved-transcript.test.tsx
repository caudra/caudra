import { expect, test } from "@jest/globals"
import { act, render, screen } from "@testing-library/react-native"

import { emptySession } from "@/chat/reducer"
import { StoreContext } from "@/store"
import { useSavedTranscript } from "~/chat/saved-transcript"
import { SavedCopyNote, savedCopyText } from "~/servers/saved-copy-note"
import { quietStore } from "~/test/quiet-store"

const SESSION = "s1"
const SAVED_AT = Date.UTC(2026, 10, 18, 9, 30)

function ShownChat({ sessionId }: { sessionId: string }) {
  const savedAt = useSavedTranscript(sessionId)
  return savedAt === null ? null : <SavedCopyNote savedAt={savedAt} />
}

test("a chat opened with nothing loaded shows the saved transcript, marked as saved, until its load is in", async () => {
  const store = quietStore()
  const saved = { ...emptySession(SESSION, "/repo"), title: "Fix the flaky test", readiness: "loading" as const }
  store.setState({ savedCopy: { savedAt: SAVED_AT, listed: [], transcripts: [saved] } })
  await render(
    <StoreContext value={store}>
      <ShownChat sessionId={SESSION} />
    </StoreContext>
  )

  expect(screen.getByTestId("saved-copy")).toHaveTextContent(savedCopyText(SAVED_AT))
  expect(store.getState().sessions[SESSION]?.title).toBe(saved.title)

  await act(async () => store.setState({ sessions: { [SESSION]: { ...store.getState().sessions[SESSION]!, readiness: "ready" } } }))
  expect(screen.queryByTestId("saved-copy")).toBeNull()
})

test("a chat with no saved transcript shows no note", async () => {
  await render(
    <StoreContext value={quietStore()}>
      <ShownChat sessionId={SESSION} />
    </StoreContext>
  )

  expect(screen.queryByTestId("saved-copy")).toBeNull()
})
