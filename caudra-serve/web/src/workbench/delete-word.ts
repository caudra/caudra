import { EditorSelection, type StateCommand } from "@codemirror/state"
import type { KeyBinding } from "@codemirror/view"

import { componentStart } from "#web/lib/word-delete"

/** A text field's `Ctrl+W` in an editor: each selection goes, or else the path component before its cursor, or the line
 * break when the cursor starts a line. */
export const deleteComponentBackward: StateCommand = ({ state, dispatch }) => {
  if (state.readOnly) return false
  const deleted = state.changeByRange(range => {
    if (!range.empty) return { changes: { from: range.from, to: range.to }, range: EditorSelection.cursor(range.from) }
    const line = state.doc.lineAt(range.head)
    const from = range.head === line.from ? Math.max(0, range.head - 1) : line.from + componentStart(line.text.slice(0, range.head - line.from))
    return { changes: { from, to: range.head }, range: EditorSelection.cursor(from) }
  })
  if (deleted.changes.empty) return false
  dispatch(state.update(deleted, { scrollIntoView: true, userEvent: "delete.backward" }))
  return true
}

/** Takes `Ctrl+W` even where nothing is left to delete, so the window never closes on it. */
export const deleteWordKeymap: readonly KeyBinding[] = [{ key: "Ctrl-w", run: deleteComponentBackward, preventDefault: true }]
