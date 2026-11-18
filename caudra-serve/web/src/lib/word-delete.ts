import { matchesKey } from "#web/lib/keybindings"

export const DELETE_WORD_KEY = "ctrl+w"
/** fish's path-component separators, as the TUI's `Ctrl+W` uses them: `.`, `-` and `_` stay inside a word. */
const SEPARATORS = "/={,}'\":@#|;<>&\\"
const BLANK = /\s/

type Class = "blank" | "component" | "separator"
type Walked = "start" | "separators" | "component" | "space" | "spaceSeparators"

/** Walking left, what each class of character leads to from what was consumed so far. A missing entry stops the walk. */
const STEP: Record<Walked, Partial<Record<Class, Walked>>> = {
  start: { blank: "space", component: "component", separator: "separators" },
  separators: { component: "component", separator: "separators" },
  component: { component: "component" },
  space: { blank: "space", component: "component", separator: "spaceSeparators" },
  spaceSeparators: { separator: "spaceSeparators" },
}

function classOf(char: string): Class {
  if (BLANK.test(char)) return "blank"
  return SEPARATORS.includes(char) ? "separator" : "component"
}

/** Where the path component that `before` ends with starts, with the separators trailing it and the blanks before the caret. */
export function componentStart(before: string): number {
  let walked: Walked = "start"
  let index = before.length
  while (index > 0) {
    const next: Walked | undefined = STEP[walked][classOf(before[index - 1]!)]
    if (next === undefined) break
    walked = next
    index -= 1
  }
  return index
}

/** The text field that `target` is, when the user can edit its text and select in it. */
export function textField(target: EventTarget | null): HTMLInputElement | HTMLTextAreaElement | null {
  if (!(target instanceof HTMLInputElement || target instanceof HTMLTextAreaElement)) return null
  if (target.readOnly || target.disabled || target.selectionStart === null) return null
  return target
}

/** Deletes the selection, or else the path component before the caret, or the line break when the caret starts a line. */
export function deleteWordBackward(field: HTMLInputElement | HTMLTextAreaElement) {
  const { selectionStart: start, selectionEnd: end, value } = field
  if (start === null || end === null) return
  if (start === end) {
    if (start === 0) return
    const lineStart = value.lastIndexOf("\n", start - 1) + 1
    field.setSelectionRange(lineStart === start ? start - 1 : lineStart + componentStart(value.slice(lineStart, start)), start)
  }
  if (document.execCommand("delete")) return
  field.setRangeText("", field.selectionStart!, field.selectionEnd!, "end")
  field.dispatchEvent(new InputEvent("input", { bubbles: true, inputType: "deleteWordBackward" }))
}

/** `Ctrl+W` deletes a word in a text field, as in a terminal, and never closes the window. Editors, terminals and browser
 * pages take the key before it bubbles here. A browser tab closes before the page sees it, so only an installed app gets it. */
export function deleteWordOnCtrlW(event: KeyboardEvent) {
  if (event.defaultPrevented || !matchesKey(event, DELETE_WORD_KEY, false)) return
  event.preventDefault()
  const field = textField(event.target)
  if (field && !event.isComposing) deleteWordBackward(field)
}
