import { expect, jest, test } from "@jest/globals"
import { fireEvent, render, screen, within } from "@testing-library/react-native"
import { useState } from "react"

import { compileReview, SEND_REVIEW, type ReviewSource } from "@/chat/review"
import { MAX_ATTACHMENTS, textAttachment } from "@/composer/draft"
import { StoreContext } from "@/store"
import { ChatSheets } from "~/chat/chat-sheets"
import { OpenSheet, type ChatSheet } from "~/chat/sheets"
import { Composer } from "~/composer/composer"
import { openStore, SESSION, sessionWith } from "~/test/chat-session"

const REPLY: ReviewSource = { key: "reply", label: "assistant reply", text: "Skip\r\n**Keep**\r\n  this\r\n" }
const CALL: ReviewSource = { key: "shell:input", label: "tool call", text: "pwd" }
const RESULT: ReviewSource = { key: "shell:output", label: "tool result", text: "/project", limited: true }
const QUOTE = "**Keep**\n  this"
const COMMENT = "Why?"
const EDITED = "Please explain."
const DISCARD = "Discard notes"
const session = sessionWith()

jest.mock("react-native-safe-area-context", () => require("react-native-safe-area-context/jest/mock").default)

function Chat({ sources }: { sources: ReviewSource[] }) {
  const [sheet, open] = useState<ChatSheet | null>({ kind: "review", sessionId: SESSION, sources })
  return <OpenSheet value={open}>
    <Composer session={session} ready />
    <ChatSheets sessionId={SESSION} sheet={sheet} open={open} close={() => open(null)} onFullScreen={jest.fn()} />
  </OpenSheet>
}

const press = (name: string | RegExp) => fireEvent.press(within(screen.getByTestId("review-sheet")).getByRole("button", { name }))

async function save(comment: string) {
  await fireEvent.changeText(screen.getByLabelText("Note"), comment)
  await press("Save")
}

test("review keeps a reverse range and notes across rows, edits in place and appends to the draft without submitting", async () => {
  const store = openStore(session, [])
  const draft = { text: "Keep my draft", attachments: [textAttachment("existing")] }
  store.getState().setDraft(SESSION, draft)
  const submit = jest.spyOn(store.getState(), "submitDraft")
  const first = await render(<StoreContext value={store}><Chat sources={[REPLY]} /></StoreContext>)
  await press(/^Line 3,/)
  await fireEvent.press(screen.getByRole("checkbox", { name: "Extend selection" }))
  await press(/^Line 2,/)
  expect(screen.getByText("Lines 2–3")).toBeOnTheScreen()
  await press("Add note")
  expect(screen.getByText(QUOTE, { normalizer: text => text })).toBeOnTheScreen()
  await fireEvent.changeText(screen.getByLabelText("Note"), "  ")
  expect(screen.getByRole("button", { name: "Save" })).toBeDisabled()
  await save(`  ${COMMENT}  `)
  expect(store.getState().reviewNotes[SESSION][0]).toMatchObject({ quote: QUOTE, comment: COMMENT, range: [1, 2] })
  await first.unmount()

  await render(<StoreContext value={store}><Chat sources={[CALL, RESULT]} /></StoreContext>)
  await press("Tool result")
  expect(screen.getByText(/Only output loaded/)).toBeOnTheScreen()
  await press("Add note")
  await save("Check the directory.")
  await press("Close")
  await fireEvent.press(screen.getByRole("button", { name: /Review passages, 2 pending notes/ }))
  await press(/Edit note, Reply/)
  expect(screen.getByDisplayValue(COMMENT)).toBeOnTheScreen()
  await save(EDITED)
  await press(SEND_REVIEW)
  expect(screen.queryByTestId("review-sheet")).toBeNull()
  expect(screen.queryByTestId("pending-review")).toBeNull()
  const text = compileReview([{ label: REPLY.label, quote: QUOTE, comment: EDITED }, { label: RESULT.label, quote: RESULT.text, comment: "Check the directory." }])
  expect(store.getState().drafts[SESSION]).toMatchObject({ text: draft.text, attachments: [...draft.attachments, { inline: true, text }] })
  expect(submit).not.toHaveBeenCalled()
})

test("a refused insertion keeps the notes until deletion or confirmed discard", async () => {
  const store = openStore(session, [])
  const attachments = Array.from({ length: MAX_ATTACHMENTS }, () => textAttachment("existing"))
  store.getState().setDraft(SESSION, { text: "", attachments })
  await render(<StoreContext value={store}><Chat sources={[CALL, RESULT]} /></StoreContext>)
  await press("Add note")
  await save(COMMENT)
  await press("Add another note")
  await press("Tool result")
  await press("Add note")
  await save(EDITED)
  await press(/Edit note, Tool result/)
  await press("Delete note")
  await press(SEND_REVIEW)
  expect(store.getState().reviewNotes[SESSION]).toMatchObject([{ quote: CALL.text, comment: COMMENT }])
  await press(DISCARD)
  expect(screen.getByText("Discard all notes?")).toBeOnTheScreen()
  await press("Cancel")
  expect(store.getState().reviewNotes[SESSION]).toHaveLength(1)
  await press(DISCARD)
  await press(DISCARD)
  expect(store.getState().reviewNotes[SESSION]).toBeUndefined()
  expect(store.getState().drafts[SESSION].attachments).toEqual(attachments)
})
