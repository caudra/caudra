import { expect, test } from "bun:test"
import { EditorState } from "@codemirror/state"
import { offsetAt, positionAt, visibleRange } from "./positions"

const TEXT = "const 名 = '🦀';\n你好🦀\n"
test.each(["\n", "\r\n"])("UTF-16 positions round-trip with %j line endings", separator => {
  const state = EditorState.create({ doc: TEXT.replaceAll("\n", separator), extensions: EditorState.lineSeparator.of(separator) })
  expect(state.sliceDoc()).toBe(TEXT.replaceAll("\n", separator))
  for (let offset = 0; offset <= state.doc.length; offset++) expect(offsetAt(state.doc, positionAt(state.doc, offset))).toBe(offset)
  expect(positionAt(state.doc, state.doc.line(2).to)).toEqual({ line: 1, character: 4 })
  expect(offsetAt(state.doc, { line: 1, character: 2 })).toBe(state.doc.line(2).from + 2)
})

test("missing-token ranges stay visible at EOF and before a surrogate pair", () => {
  const { doc } = EditorState.create({ doc: "🦀" })
  expect(visibleRange(doc, { start: { line: 0, character: 0 }, end: { line: 0, character: 0 } })).toEqual({ from: 0, to: 2 })
  expect(visibleRange(doc, { start: { line: 0, character: 2 }, end: { line: 0, character: 2 } })).toEqual({ from: 0, to: 2 })
  expect(visibleRange(EditorState.create().doc, { start: { line: 0, character: 0 }, end: { line: 0, character: 0 } })).toEqual({ from: 0, to: 0 })
})
