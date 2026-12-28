import { draftRefusal, type Draft } from "@/composer/draft"
import { chipAt, chipRanges, expandSelection, foldPaste, snapCaret, spliced, widened, type ChipRange, type Paste, type SnapDirection } from "@/composer/pastes"

const COMPOSING_KEY_CODE = 229

type ChipKey = Pick<KeyboardEvent, "key" | "keyCode" | "shiftKey" | "ctrlKey" | "altKey" | "metaKey" | "preventDefault">
type ClipboardCopy = Pick<ClipboardEvent, "clipboardData" | "preventDefault">

/** Whether an IME is composing with `event`'s key, which Safari reports only
 * through its key code on the key that commits a composition. */
export function composing(event: Pick<KeyboardEvent, "keyCode">, field: HTMLTextAreaElement | HTMLInputElement): boolean {
  return event.keyCode === COMPOSING_KEY_CODE || field.dataset.composing !== undefined
}

/** Replaces `start` to `end` of `field` with `text` as typing would, so the
 * browser's undo takes it back. Where the browser has no `execCommand`, or
 * refuses it, the text goes in through the element's own value setter, which
 * React does not watch, and an input event that React reads as typing. Undo
 * cannot take that back. */
export function editField(field: HTMLTextAreaElement, start: number, end: number, text: string) {
  field.setSelectionRange(start, end)
  if (text ? document.execCommand?.("insertText", false, text) : document.execCommand?.("delete")) return
  const value = field.value.slice(0, start) + text + field.value.slice(end)
  Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")?.set?.call(field, value)
  field.setSelectionRange(start + text.length, start + text.length)
  field.dispatchEvent(new InputEvent("input", { bubbles: true, inputType: text ? "insertText" : "deleteContentBackward" }))
}

/** Folds a paste of `text` into a chip over `field`'s selection, widened over
 * every chip it cuts into. Its paste goes to `setDraft` before the label goes
 * in, so the label names a paste the draft holds. Answers the new paste, or
 * why the draft would refuse it, when nothing changes. */
export function foldInto(field: HTMLTextAreaElement, draft: Draft, setDraft: (draft: Draft) => void, text: string): Paste | string {
  const { start, end } = widened(draft, field.selectionStart, field.selectionEnd)
  const { pastes, label } = foldPaste(draft, text)
  const refusal = draftRefusal(spliced({ ...draft, pastes }, start, end, label))
  if (refusal) return refusal
  setDraft({ ...draft, pastes })
  editField(field, start, end, label)
  return pastes.at(-1)!
}

/** Widens a selection that cuts into a chip to cover it, keeping the end the
 * selection grows from, so typing over it never leaves part of a label. */
export function widenSelection(field: HTMLTextAreaElement, draft: Draft) {
  const { selectionStart: start, selectionEnd: end, selectionDirection } = field
  if (start === end) return
  const range = widened(draft, start, end)
  if (range.start !== start || range.end !== end) field.setSelectionRange(range.start, range.end, selectionDirection ?? undefined)
}

/** Moves a caret that landed inside a chip's label to the label's edge
 * `direction` says, and widens a selection over the chips it cuts into. A
 * caret mid-composition stays where the IME put it. */
export function snapSelection(field: HTMLTextAreaElement, draft: Draft, direction: SnapDirection) {
  if (field.dataset.composing !== undefined) return
  const { selectionStart: start, selectionEnd: end } = field
  if (start !== end) return widenSelection(field, draft)
  const snapped = snapCaret(draft, start, direction)
  if (snapped !== start) field.setSelectionRange(snapped, snapped)
}

/** Handles a chip's own keys: Enter on the chip the caret starts opens it,
 * and Backspace after a chip or Delete before one removes it whole. A key
 * over a selection first widens it over the chips it cuts into. Keys an IME
 * is composing with are left alone. Answers whether the key was the chip's. */
export function chipKey(event: ChipKey, field: HTMLTextAreaElement, draft: Draft, open: (chip: ChipRange) => void): boolean {
  if (composing(event, field)) return false
  const { selectionStart: caret, selectionEnd: end } = field
  if (caret !== end) {
    widenSelection(field, draft)
    return false
  }
  if (event.key === "Enter") {
    const chip = chipAt(draft, caret)
    if (event.shiftKey || event.ctrlKey || event.altKey || event.metaKey || chip?.start !== caret) return false
    event.preventDefault()
    open(chip)
    return true
  }
  if ((event.key !== "Backspace" && event.key !== "Delete") || event.metaKey) return false
  const chip = chipRanges(draft).find((range) => (event.key === "Backspace" ? range.end : range.start) === caret)
  if (!chip) return false
  event.preventDefault()
  editField(field, chip.start, chip.end, "")
  return true
}

/** Puts the expanded text of a selection that touches a chip on the
 * clipboard, and on a cut removes the selection with every chip it touches.
 * Answers whether it did, leaving any other selection to the browser. */
export function copyChips(event: ClipboardCopy, field: HTMLTextAreaElement, draft: Draft, cut: boolean): boolean {
  const { selectionStart: start, selectionEnd: end } = field
  if (start === end || !event.clipboardData) return false
  const copied = expandSelection(draft, start, end)
  if (copied === field.value.slice(start, end)) return false
  event.preventDefault()
  event.clipboardData.setData("text/plain", copied)
  if (cut) {
    const range = widened(draft, start, end)
    editField(field, range.start, range.end, "")
  }
  return true
}
