import { EditorSelection, EditorState, StateEffect, StateField, countColumn, findColumn, type Extension, type SelectionRange, type StateCommand, type Transaction } from "@codemirror/state"
import { EditorView, crosshairCursor, rectangularSelection, type Command, type KeyBinding } from "@codemirror/view"
import { addCursorAbove, addCursorBelow, copyLineDown, copyLineUp, defaultKeymap, simplifySelection } from "@codemirror/commands"
import { selectNextOccurrence, selectSelectionMatches } from "@codemirror/search"

import { deleteWordKeymap } from "#web/workbench/delete-word"

type Point = { line: number; column: number }
export type ColumnBox = { anchor: Point; head: Point }
type Direction = "left" | "right" | "up" | "down" | "pageUp" | "pageDown"

const setColumnBox = StateEffect.define<ColumnBox>()

/** The box that keyboard column selection grows, until any other selection or document change. */
export const columnBox = StateField.define<ColumnBox | null>({
  create: () => null,
  update(box, transaction) {
    for (const effect of transaction.effects) if (effect.is(setColumnBox)) return effect.value
    return transaction.docChanged || transaction.selection ? null : box
  },
})

function point(state: EditorState, position: number): Point {
  const line = state.doc.lineAt(position)
  return { line: line.number, column: countColumn(line.text, state.tabSize, position - line.from) }
}

/** One range per line of the box. A line that ends left of the box gets a cursor at its end, as a Shift+Alt drag does. */
export function boxSelection(state: EditorState, { anchor, head }: ColumnBox): EditorSelection {
  const left = Math.min(anchor.column, head.column)
  const ranges: SelectionRange[] = []
  let main = 0
  for (let number = Math.min(anchor.line, head.line); number <= Math.max(anchor.line, head.line); number++) {
    const line = state.doc.line(number)
    if (number === head.line) main = ranges.length
    ranges.push(findColumn(line.text, left, state.tabSize, true) < 0
      ? EditorSelection.cursor(line.to)
      : EditorSelection.range(line.from + findColumn(line.text, anchor.column, state.tabSize), line.from + findColumn(line.text, head.column, state.tabSize)))
  }
  return EditorSelection.create(ranges, main)
}

export const columnSelect = (direction: Direction): Command => view => {
  const { state } = view
  const box = state.field(columnBox) ?? { anchor: point(state, state.selection.main.anchor), head: point(state, state.selection.main.head) }
  const page = Math.max(1, Math.floor(view.scrollDOM.clientHeight / view.defaultLineHeight))
  const [lines, columns] = { left: [0, -1], right: [0, 1], up: [-1, 0], down: [1, 0], pageUp: [-page, 0], pageDown: [page, 0] }[direction]
  const head = { line: Math.min(Math.max(box.head.line + lines, 1), state.doc.lines), column: Math.max(box.head.column + columns, 0) }
  const next = { anchor: box.anchor, head }
  view.dispatch({ selection: boxSelection(state, next), effects: setColumnBox.of(next), userEvent: "select", scrollIntoView: true })
  return true
}

function capture(command: StateCommand, state: EditorState) {
  let result = null as Transaction | null
  command({ state, dispatch: transaction => { result = transaction } })
  return result
}

/** Adds the next match of the selection and makes it the main range, so the last one added is the one Skip drops. */
export const addNextOccurrence: StateCommand = ({ state, dispatch }) => {
  const transaction = capture(selectNextOccurrence, state)
  if (!transaction) return false
  const { ranges } = transaction.newSelection
  const added = ranges.findIndex(range => !state.selection.ranges.some(old => old.eq(range)))
  dispatch(ranges.length > state.selection.ranges.length
    ? state.update({ selection: EditorSelection.create(ranges, added), effects: transaction.effects })
    : transaction)
  return true
}

/** VS Code's Move Last Selection to Next Find Match: adds the next match and drops the main range. */
export const skipOccurrence: StateCommand = ({ state, dispatch }) => {
  const transaction = capture(addNextOccurrence, state)
  if (!transaction) return false
  const { ranges, main } = transaction.newSelection
  if (ranges.length === state.selection.ranges.length) {
    dispatch(transaction)
    return true
  }
  const kept = ranges.filter(range => !range.eq(state.selection.main))
  dispatch(state.update({ selection: EditorSelection.create(kept, kept.findIndex(range => range.eq(main))), effects: transaction.effects }))
  return true
}

/** VS Code's Add Cursors to Line Ends: a cursor at the end of each selected line, and at the end of the selection on its last line. */
export const cursorsAtLineEnds: StateCommand = ({ state, dispatch }) => {
  const cursors = state.selection.ranges.filter(range => !range.empty).flatMap(range => {
    const first = state.doc.lineAt(range.from).number
    const last = state.doc.lineAt(range.to)
    const ends = Array.from({ length: last.number - first }, (_, index) => EditorSelection.cursor(state.doc.line(first + index).to))
    return range.to > last.from ? [...ends, EditorSelection.cursor(range.to)] : ends
  })
  if (cursors.length === 0) return false
  dispatch(state.update({ selection: EditorSelection.create(cursors, cursors.length - 1), userEvent: "select" }))
  return true
}

const COLUMN_KEYS: [string, Direction][] = [["ArrowLeft", "left"], ["ArrowRight", "right"], ["ArrowUp", "up"], ["ArrowDown", "down"], ["PageUp", "pageUp"], ["PageDown", "pageDown"]]

/** VS Code's default multi-cursor keys. A binding's `linux`, `win`, or `mac` key replaces its `key` on that platform. */
const vscodeKeymap: readonly KeyBinding[] = [
  { key: "Mod-Alt-ArrowUp", linux: "Shift-Alt-ArrowUp", run: addCursorAbove },
  { linux: "Ctrl-Shift-ArrowUp", run: addCursorAbove },
  { key: "Mod-Alt-ArrowDown", linux: "Shift-Alt-ArrowDown", run: addCursorBelow },
  { linux: "Ctrl-Shift-ArrowDown", run: addCursorBelow },
  { key: "Shift-Alt-ArrowUp", linux: "Ctrl-Shift-Alt-ArrowUp", run: copyLineUp },
  { key: "Shift-Alt-ArrowDown", linux: "Ctrl-Shift-Alt-ArrowDown", run: copyLineDown },
  ...COLUMN_KEYS.map(([key, direction]) => ({ win: `Ctrl-Shift-Alt-${key}`, mac: `Cmd-Shift-Alt-${key}`, run: columnSelect(direction) })),
  { key: "Mod-d", run: addNextOccurrence },
  { key: "Mod-k Mod-d", run: skipOccurrence },
  { key: "Mod-F2", run: selectSelectionMatches },
  { key: "Shift-Escape", run: simplifySelection },
].map(binding => ({ ...binding, preventDefault: true }))

const REPLACED: readonly unknown[] = [addCursorAbove, addCursorBelow, copyLineUp, copyLineDown]

/** `defaultKeymap` with VS Code's multi-cursor keys in place of CodeMirror's own, and a text field's `Ctrl+W`. */
export const editorKeymap: readonly KeyBinding[] = [...vscodeKeymap, ...deleteWordKeymap, ...defaultKeymap.filter(binding => !REPLACED.includes(binding.run))]

/** Shift+Alt+I by physical key, as VS Code binds it: on macOS, Option+Shift+I types "ˆ", which a keymap entry never matches. */
const lineEndsKey = EditorView.domEventHandlers({
  keydown(event, view) {
    if (event.code !== "KeyI" || !event.shiftKey || !event.altKey || event.ctrlKey || event.metaKey || !cursorsAtLineEnds(view)) return false
    event.preventDefault()
    return true
  },
})

export const multiCursor: Extension = [
  EditorState.allowMultipleSelections.of(true),
  EditorView.clickAddsSelectionRange.of(event => event.altKey),
  rectangularSelection({ eventFilter: event => event.altKey && event.shiftKey && event.button === 0 }),
  crosshairCursor({ key: "Alt" }),
  columnBox,
  lineEndsKey,
]
