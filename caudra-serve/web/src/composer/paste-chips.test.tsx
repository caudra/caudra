import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { LARGE_PASTE_BYTES, MAX_TEXT_BYTES, type Draft } from "@/composer/draft"
import { expandedText, pasteLabel, type ChipRange, type Paste } from "@/composer/pastes"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { foldedText } from "#web/composer/chip-field"
import { Composer } from "#web/composer/composer"
import { CANCEL, DISCARD, DISCARD_QUESTION, INSERT_AS_TEXT, REMOVE, SAVE } from "#web/composer/paste-editor-dialog"
import { chipKey, snapSelection } from "#web/composer/paste-field"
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
const COMPOSING_KEY_CODE = 229
const TWICE: Draft = { text: `${LABEL} ${LABEL}`, attachments: [], pastes: [LOG] }
const FULL = "x".repeat(MAX_TEXT_BYTES - 1)
const GROWN = `${LOG.text}\nfour`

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
  expect(document.querySelector('[data-testid="paste-announcement"]')?.textContent).toBe(folds ? foldedText(text) : "")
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

test("Enter that commits an IME composition sends nothing", async () => {
  const [input, store] = await composer({ text: BEFORE, attachments: [] })

  key(input, "Enter", { keyCode: COMPOSING_KEY_CODE })

  expect(draftOf(store).text).toBe(BEFORE)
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

test.each([
  ["Enter at a chip's start", "Enter", BEFORE.length],
  ["Backspace after a chip", "Backspace", BEFORE.length + LABEL.length]
])("%s with the IME key code is left to the IME", (_, name, offset) => {
  const input = document.createElement("textarea")
  input.value = CHIPPED.text
  caretAt(input, offset)
  const opened: ChipRange[] = []

  const handled = chipKey(new KeyboardEvent("keydown", { key: name, keyCode: COMPOSING_KEY_CODE, cancelable: true }), input, CHIPPED, (chip) => opened.push(chip))

  expect([handled, opened, input.value]).toEqual([false, [], CHIPPED.text])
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

test.each([
  ["Save", () => clickButton(SAVE), pasteLabel({ id: 2, text: EDITED })],
  ["Cancel", () => clickButton(CANCEL), LABEL]
])("%s leaves the caret after the chip", async (_, close, label) => {
  const [input] = await composer(CHIPPED)
  await openEditor(input)
  typeInEditor(EDITED)

  close()
  await settled(() => pasteEditor() === null && input.selectionStart !== BEFORE.length)

  expect([input.value, input.selectionStart]).toEqual([`${BEFORE}${label}`, BEFORE.length + label.length])
})

test("the second of two identical labels edits the second", async () => {
  const [input, store] = await composer(TWICE)
  await openChip(input, LABEL.length + 1)
  typeInEditor(EDITED)

  clickButton(SAVE)
  await settled(() => pasteEditor() === null && draftOf(store).text !== TWICE.text)

  expect(draftOf(store).text).toBe(`${LABEL} ${pasteLabel({ id: 2, text: EDITED })}`)
})

test("an editor whose chip moved in the draft closes without writing", async () => {
  const [input, store] = await composer(CHIPPED)
  await openEditor(input)
  typeInEditor(EDITED)
  const moved = { ...CHIPPED, text: `x${CHIPPED.text}` }

  act(() => store.getState().setDraft(SESSION, moved))
  await settled(() => pasteEditor() === null)

  expect(draftOf(store)).toEqual(moved)
})

test.each([
  ["a fold", async (input: HTMLTextAreaElement) => paste(input, "a\nb\nc"), false],
  [
    "a Save",
    async (input: HTMLTextAreaElement) => {
      await openChip(input, 0)
      typeInEditor(GROWN)
      clickButton(SAVE)
    },
    true
  ],
  [
    "an Insert as text",
    async (input: HTMLTextAreaElement) => {
      await openChip(input, 0)
      typeInEditor(GROWN)
      clickButton(INSERT_AS_TEXT)
    },
    true
  ]
])("%s past the text limit changes nothing", async (_, attempt, editing) => {
  const full = { text: `${LABEL}${FULL.slice(LOG.text.length)}`, attachments: [], pastes: [LOG] }
  const [input, store] = await composer(full)
  input.setSelectionRange(full.text.length, full.text.length)

  await attempt(input)

  expect([draftOf(store), pasteEditor() !== null]).toEqual([full, editing])
})

test("a key over a selection that cuts into a chip widens it over the chip", async () => {
  const [input] = await composer(CHIPPED)
  input.setSelectionRange(2, BEFORE.length + 3)

  key(input, "x")

  expect([input.selectionStart, input.selectionEnd]).toEqual([2, CHIPPED.text.length])
})

test("a fold over a selection that cuts into a chip replaces the whole chip", async () => {
  const [input, store] = await composer(CHIPPED)
  input.setSelectionRange(2, BEFORE.length + 3)

  paste(input, "a\nb\nc")

  expect(draftOf(store).text).toBe(`${BEFORE.slice(0, 2)}${pasteLabel({ id: 2, text: "a\nb\nc" })}`)
})
