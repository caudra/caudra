import { closeBrackets, closeBracketsKeymap } from "@codemirror/autocomplete"
import { history, historyKeymap, indentWithTab } from "@codemirror/commands"
import { bracketMatching, indentOnInput } from "@codemirror/language"
import type { Extension } from "@codemirror/state"
import { EditorView, keymap, type KeyBinding } from "@codemirror/view"

import { editorKeymap, multiCursor } from "./multi-cursor"

type EditingOptions = { save?: () => void }

/** Replaces a selection with typed text in a transaction, because native replacement copies
 * syntax colors into inline styles the CSP blocks. Input handlers see the text first, so
 * `closeBrackets` wraps the selection in a bracket or quote. */
export const typeOverSelection = EditorView.domEventHandlers({ beforeinput(event, view) {
  const { state } = view
  if (state.readOnly || !event.cancelable || event.isComposing || view.composing || event.inputType !== "insertText" || event.data === null || state.selection.ranges.every(range => range.empty)) return false
  event.preventDefault()
  const text = event.data
  const insert = () => state.update(state.replaceSelection(text), { userEvent: "input.type", scrollIntoView: true })
  const { from, to } = state.selection.main
  if (!state.facet(EditorView.inputHandler).some(handler => handler(view, from, to, text, insert))) view.dispatch(insert())
  return true
} })

/** What every pane shows, read-only or not. */
export function reading(): Extension {
  return [bracketMatching()]
}

/** What an editable pane adds to `reading`. `save` runs on Mod-s. */
export function editing({ save }: EditingOptions = {}): Extension {
  const saveKey: KeyBinding[] = save ? [{ key: "Mod-s", run: () => { save(); return true } }] : []
  return [
    reading(), history(), multiCursor, typeOverSelection, indentOnInput(), closeBrackets(),
    keymap.of([...saveKey, ...closeBracketsKeymap, ...editorKeymap, ...historyKeymap, indentWithTab]),
  ]
}
