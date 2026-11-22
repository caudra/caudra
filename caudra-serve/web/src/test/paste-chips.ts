import { EditorView } from "@codemirror/view"
import { act } from "react"

import { PASTE_EDITOR_LABEL } from "#web/composer/paste-editor-body"

const SETTLE_TIMEOUT_MS = 5_000
const editorBody = (label: string) => `[aria-label="${label}"]`
const EDITOR_BODY = editorBody(PASTE_EDITOR_LABEL)

/** Pastes `text` into `input` through a clipboard event. */
export function paste(input: HTMLTextAreaElement, text: string) {
  const data = new DataTransfer()
  data.setData("text/plain", text)
  act(() => void input.dispatchEvent(new ClipboardEvent("paste", { clipboardData: data, bubbles: true, cancelable: true })))
}

export function key(input: HTMLTextAreaElement, name: string, init: KeyboardEventInit = {}) {
  act(() => void input.dispatchEvent(new KeyboardEvent("keydown", { key: name, bubbles: true, cancelable: true, ...init })))
}

/** Waits for `check`, letting React apply what each tick brings, since
 * updates that land inside one `act` wait for it to end. */
export async function settled(check: () => boolean) {
  const deadline = Date.now() + SETTLE_TIMEOUT_MS
  while (!check()) {
    if (Date.now() > deadline) throw new Error("timed out")
    await act(() => new Promise((resolve) => setTimeout(resolve, 0)))
  }
}

export const pasteEditor = () => document.querySelector('[data-testid="paste-editor"]')

/** Opens the chip that starts at `offset` of `input` with Enter, once the lazy editor shows. */
export async function openChip(input: HTMLTextAreaElement, offset: number) {
  input.setSelectionRange(offset, offset)
  key(input, "Enter")
  await settled(() => document.querySelector(EDITOR_BODY) !== null)
}

/** Replaces the text of the open editor that `label` names with `text`. */
export function typeInEditor(text: string, label = PASTE_EDITOR_LABEL) {
  const view = EditorView.findFromDOM(document.querySelector<HTMLElement>(editorBody(label))!)!
  act(() => view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: text } }))
}

export function clickButton(label: string) {
  const button = [...document.querySelectorAll("button")].find((found) => found.textContent === label)!
  act(() => button.click())
}
