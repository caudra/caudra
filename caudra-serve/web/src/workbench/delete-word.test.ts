import { expect, test } from "bun:test"
import { EditorSelection, EditorState, type Transaction } from "@codemirror/state"

import { deleteComponentBackward } from "./delete-word"

function run(doc: string, ranges: [number, number][], readOnly = false) {
  let state = EditorState.create({
    doc,
    selection: EditorSelection.create(ranges.map(([anchor, head]) => EditorSelection.range(anchor, head))),
    extensions: [EditorState.allowMultipleSelections.of(true), EditorState.readOnly.of(readOnly)],
  })
  const ran = deleteComponentBackward({ state, dispatch: (transaction: Transaction) => { state = transaction.state } })
  return { ran, doc: state.doc.toString(), heads: state.selection.ranges.map((range) => range.head) }
}

test.each<[string, string, [number, number][], string, number[]]>([
  ["a path component with its slash", "open src/lib/", [[13, 13]], "open src/", [9]],
  ["the blanks after a word with it", "let value  ", [[11, 11]], "let ", [4]],
  ["the selection instead of a word", "keep this text", [[5, 10]], "keep text", [5]],
  ["the line break at a line's start", "one\ntwo", [[4, 4]], "onetwo", [3]],
  ["a word before each cursor", "a.b c.d", [[3, 3], [7, 7]], " ", [0, 1]],
])("ctrl+w in an editor deletes %s", (_, doc, ranges, left, heads) => {
  expect(run(doc, ranges)).toEqual({ ran: true, doc: left, heads })
})

test.each([
  ["at the start of the file", 0, false],
  ["in a read-only editor", 4, true],
] as const)("ctrl+w deletes nothing %s", (_, caret, readOnly) => {
  expect(run("text", [[caret, caret]], readOnly)).toEqual({ ran: false, doc: "text", heads: [caret] })
})
