import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { LARGE_PASTE_BYTES, type Draft } from "@/composer/draft"
import { expandedText, pasteLabel, type Paste } from "@/composer/pastes"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { foldedText } from "#web/composer/chip-field"
import { Composer } from "#web/composer/composer"
import { DISCARD, DISCARD_QUESTION, INSERT_AS_TEXT, REMOVE, SAVE } from "#web/composer/paste-editor-dialog"
import { snapSelection } from "#web/composer/paste-field"
import { StoreContext, type AppStore } from "@/store"
import { listing, opened, SESSION, type OwnerAgent } from "#web/test/owner-agent"
import { clickButton, key, openChip, paste, pasteEditor, settled, typeInEditor } from "#web/test/paste-chips"

const PROMPT = "session/prompt"
const BEFORE = "Read "
const LOG: Paste = { id: 1, text: "one\ntwo\nthree" }
const LABEL = pasteLabel(LOG)
const CHIPPED: Draft = { text: `${BEFORE}${LABEL}`, attachments: [], pastes: [LOG] }
const EDITED = "one\ntwo"
const roots: Root[] = []
globalThis.IS_REACT_ACT_ENVIRONMENT = true

afterEach(() => {
  for (const root of roots.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

async function composer(draft: Draft = { text: "", attachments: [] }): Promise<[HTMLTextAreaElement, AppStore, OwnerAgent]> {
  const agent = listing([])
  agent.answers[PROMPT] = { stopReason: "end_turn" }
  const [store] = await opened(agent)
  store.getState().setDraft(SESSION, draft)
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  roots.push(root)
  act(() =>
    root.render(
      <StoreContext.Provider value={store}>
        <TooltipProvider>
          <Composer session={store.getState().sessions[SESSION]} ready />
        </TooltipProvider>
      </StoreContext.Provider>
    )
  )
  return [container.querySelector("textarea")!, store, agent]
}

const draftOf = (store: AppStore) => store.getState().drafts[SESSION]

function caretAt(input: HTMLTextAreaElement, offset: number) {
  input.setSelectionRange(offset, offset)
}

const openEditor = (input: HTMLTextAreaElement) => openChip(input, BEFORE.length)

test.each([
  ["three lines fold into a chip", "a\nb\nc", true],
  ["two short lines stay as they are", "a\nb", false]
])("a paste of %s", async (_, text, folds) => {
  const [input, store] = await composer()

  paste(input, text)
  await settled(() => !folds || document.querySelector('[data-testid="paste-announcement"]')?.textContent !== "")

  const draft = draftOf(store)
  expect(draft.text).toBe(folds ? pasteLabel({ id: 1, text }) : "")
  expect(draft.pastes ?? []).toEqual(folds ? [{ id: 1, text }] : [])
  expect(document.querySelector('[data-testid="paste-announcement"]')?.textContent).toBe(folds ? foldedText(3) : "")
})

test("a paste of 32 KiB or more still becomes an attachment", async () => {
  const [input, store] = await composer()

  paste(input, "x\n".repeat(LARGE_PASTE_BYTES / 2))

  expect(draftOf(store).text).toBe("")
  expect(draftOf(store).attachments.map((item) => item.name)).toEqual(["Pasted text.txt"])
})

test("Enter on the chip the caret starts opens the editor and sends nothing", async () => {
  const [input, , agent] = await composer(CHIPPED)

  await openEditor(input)

  expect(pasteEditor()).not.toBeNull()
  expect(agent.requests(PROMPT)).toEqual([])
})

test.each([
  ["Backspace after", "Backspace", BEFORE.length + LABEL.length],
  ["Delete before", "Delete", BEFORE.length]
])("%s a chip removes it whole", async (_, name, offset) => {
  const [input, store] = await composer(CHIPPED)
  caretAt(input, offset)

  key(input, name)

  expect(draftOf(store).text).toBe(BEFORE)
})

test("keys mid-composition leave chips alone", async () => {
  const [input, store] = await composer(CHIPPED)
  caretAt(input, BEFORE.length + LABEL.length)

  key(input, "Backspace", { isComposing: true })
  caretAt(input, BEFORE.length)
  key(input, "Enter", { isComposing: true })

  expect(draftOf(store).text).toBe(CHIPPED.text)
  expect(pasteEditor()).toBeNull()
})

test("a caret mid-composition inside a label stays where the IME put it", () => {
  const input = document.createElement("textarea")
  input.value = CHIPPED.text
  input.dataset.composing = ""
  caretAt(input, BEFORE.length + 2)

  snapSelection(input, CHIPPED, "nearest")
  const composing = input.selectionStart
  delete input.dataset.composing
  snapSelection(input, CHIPPED, "nearest")

  expect([composing, input.selectionStart]).toEqual([BEFORE.length + 2, BEFORE.length])
})

test.each([
  ["copy", CHIPPED.text],
  ["cut", BEFORE.slice(0, 2)]
])("a %s of a selection touching a chip takes its expanded text", async (kind, left) => {
  const [input, store] = await composer(CHIPPED)
  input.setSelectionRange(2, BEFORE.length + 3)
  const data = new DataTransfer()

  act(() => void input.dispatchEvent(new ClipboardEvent(kind, { clipboardData: data, bubbles: true, cancelable: true })))

  expect(data.getData("text/plain")).toBe(`${BEFORE.slice(2)}${LOG.text}`)
  expect(draftOf(store).text).toBe(left)
})

test("Escape on edited text asks first, and Discard leaves the chip as it was", async () => {
  const [input, store] = await composer(CHIPPED)
  await openEditor(input)
  typeInEditor(EDITED)

  act(() => void document.activeElement!.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true })))
  const asked = document.querySelector('[data-testid="paste-discard"]')?.textContent
  clickButton(DISCARD)
  await settled(() => pasteEditor() === null)

  expect(asked).toContain(DISCARD_QUESTION)
  expect(draftOf(store)).toEqual(CHIPPED)
})

test.each([
  ["Save swaps the label for one holding the edit", SAVE, `${BEFORE}${pasteLabel({ id: 2, text: EDITED })}`, `${BEFORE}${EDITED}`],
  ["Insert as text puts the text in place of the chip", INSERT_AS_TEXT, `${BEFORE}${EDITED}`, `${BEFORE}${EDITED}`],
  ["Remove takes the chip out", REMOVE, BEFORE, BEFORE]
])("%s", async (_, action, text, sent) => {
  const [input, store] = await composer(CHIPPED)
  await openEditor(input)
  typeInEditor(EDITED)

  clickButton(action)
  await settled(() => pasteEditor() === null && draftOf(store).text !== CHIPPED.text)

  expect(draftOf(store).text).toBe(text)
  expect(expandedText(draftOf(store)).text).toBe(sent)
})
