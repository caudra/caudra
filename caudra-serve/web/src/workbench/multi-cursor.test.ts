import { expect, test } from "bun:test"
import { EditorSelection, EditorState, type StateCommand, type TransactionSpec } from "@codemirror/state"
import type { EditorView, KeyBinding } from "@codemirror/view"
import { addCursorAbove, copyLineUp } from "@codemirror/commands"

import { addNextOccurrence, boxSelection, columnBox, columnSelect, cursorsAtLineEnds, editorKeymap, multiCursor, skipOccurrence, type ColumnBox } from "./multi-cursor"

const FOO_DOC = "foo bar foo baz foo"
const TAB_SIZE = 4

function create(doc: string, ranges: [number, number][], main = ranges.length - 1) {
  return EditorState.create({
    doc,
    selection: EditorSelection.create(ranges.map(([anchor, head]) => EditorSelection.range(anchor, head)), main),
    extensions: [multiCursor, EditorState.tabSize.of(TAB_SIZE)],
  })
}

function run(command: StateCommand, state: EditorState) {
  let next = state
  const handled = command({ state, dispatch: transaction => { next = transaction.state } })
  return { handled, next }
}

const spans = (selection: EditorSelection) => selection.ranges.map(range => [range.anchor, range.head])

test("multiple selections stay apart", () => {
  expect(create(FOO_DOC, [[0, 3], [8, 11]]).selection.ranges).toHaveLength(2)
})

test("add next occurrence makes the new match the main range", () => {
  const { next } = run(addNextOccurrence, create(FOO_DOC, [[0, 3]]))
  expect(spans(next.selection)).toEqual([[0, 3], [8, 11]])
  expect(next.selection.mainIndex).toBe(1)
})

test.each<[string, [number, number][], number[][], number]>([
  ["one selection moves to the next match", [[0, 3]], [[8, 11]], 0],
  ["the last added selection moves on", [[0, 3], [8, 11]], [[0, 3], [16, 19]], 1],
])("skip occurrence: %s", (_, ranges, expected, mainIndex) => {
  const { next } = run(skipOccurrence, create(FOO_DOC, ranges))
  expect(spans(next.selection)).toEqual(expected)
  expect(next.selection.mainIndex).toBe(mainIndex)
})

test.each<[string, [number, number][], number[][]]>([
  ["a selection over three lines", [[1, 9]], [[3, 3], [6, 6], [9, 9]]],
  ["a selection ending at a line start", [[1, 7]], [[3, 3], [6, 6]]],
  ["one selection per line", [[0, 1], [4, 6]], [[1, 1], [6, 6]]],
])("cursors at line ends: %s", (_, ranges, expected) => {
  const { handled, next } = run(cursorsAtLineEnds, create("abc\nde\nfghi", ranges))
  expect(handled).toBe(true)
  expect(spans(next.selection)).toEqual(expected)
})

test("cursors at line ends ignores empty selections", () => {
  expect(run(cursorsAtLineEnds, create("abc\nde", [[1, 1], [5, 5]])).handled).toBe(false)
})

test.each<[string, string, ColumnBox, number[][], number]>([
  ["a short line gets a cursor at its end", "abcdef\nab\nabcdef", { anchor: { line: 1, column: 3 }, head: { line: 3, column: 5 } }, [[3, 5], [9, 9], [13, 15]], 2],
  ["a box drawn upward keeps the head line main", "abcdef\nabcdef", { anchor: { line: 2, column: 1 }, head: { line: 1, column: 3 } }, [[1, 3], [8, 10]], 0],
  ["a box drawn leftward keeps its direction", "abcdef\nabcdef", { anchor: { line: 1, column: 4 }, head: { line: 2, column: 2 } }, [[4, 2], [11, 9]], 1],
  ["tabs count as visual columns", "\tab\n    ab", { anchor: { line: 1, column: 4 }, head: { line: 2, column: 5 } }, [[1, 2], [8, 9]], 1],
])("box selection: %s", (_, doc, box, expected, mainIndex) => {
  const selection = boxSelection(create(doc, [[0, 0]]), box)
  expect(spans(selection)).toEqual(expected)
  expect(selection.mainIndex).toBe(mainIndex)
})

function stubView(state: EditorState) {
  const view = { state, scrollDOM: { clientHeight: 100 }, defaultLineHeight: 20, dispatch: (spec: TransactionSpec) => { view.state = view.state.update(spec).state } }
  return view as unknown as EditorView
}

test("column select grows one box until another selection change", () => {
  const view = stubView(create("abcdef\nabcdef\nabcdef", [[1, 1]]))
  for (const direction of ["right", "right", "down", "down"] as const) columnSelect(direction)(view)
  expect(spans(view.state.selection)).toEqual([[1, 3], [8, 10], [15, 17]])
  view.dispatch({ selection: { anchor: 0 } })
  expect(view.state.field(columnBox)).toBeNull()
  columnSelect("down")(view)
  expect(spans(view.state.selection)).toEqual([[0, 0], [7, 7]])
})

test("column select moves a page at a time and stops at the document edges", () => {
  const view = stubView(create(Array.from({ length: 10 }, () => "ab").join("\n"), [[0, 0]]))
  columnSelect("pageDown")(view)
  expect(view.state.field(columnBox)?.head).toEqual({ line: 6, column: 0 })
  columnSelect("pageDown")(view)
  columnSelect("left")(view)
  expect(view.state.field(columnBox)?.head).toEqual({ line: 10, column: 0 })
})

const keysFor = (run: unknown, platform: "linux" | "win" | "mac") =>
  editorKeymap.filter((binding: KeyBinding) => binding.run === run).map(binding => binding[platform] ?? binding.key)

test.each<[string, unknown, "linux" | "win" | "mac", string[]]>([
  ["add cursor on Linux", addCursorAbove, "linux", ["Shift-Alt-ArrowUp", "Ctrl-Shift-ArrowUp"]],
  ["add cursor on Windows", addCursorAbove, "win", ["Mod-Alt-ArrowUp"]],
  ["add cursor on Mac", addCursorAbove, "mac", ["Mod-Alt-ArrowUp"]],
  ["copy line on Linux", copyLineUp, "linux", ["Ctrl-Shift-Alt-ArrowUp"]],
  ["copy line on Windows", copyLineUp, "win", ["Shift-Alt-ArrowUp"]],
  ["copy line on Mac", copyLineUp, "mac", ["Shift-Alt-ArrowUp"]],
])("editor keymap binds VS Code's keys only: %s", (_, run, platform, expected) => {
  expect(keysFor(run, platform).filter(key => key !== undefined)).toEqual(expected)
})
