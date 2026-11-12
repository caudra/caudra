import { expect, test } from "bun:test"
import { indentUnit } from "@codemirror/language"
import { EditorState, Text } from "@codemirror/state"

import { detectIndentation, indentation } from "./indentation"

const SAMPLED_LINES = 1000
const TAB = "\t"

const lines = (...text: string[]) => Text.of(text)
const repeated = (count: number, line: string) => Array.from({ length: count }, () => line)

test.each<[string, Text, string]>([
  ["tabs", lines("fn main() {", "\tlet a = 1", "\tif a {", "\t\treturn", "\t}", "}"), TAB],
  ["four spaces", lines("def f():", "    if x:", "        return 1", "    return 2"), "    "],
  ["eight spaces", lines("int f() {", "        return 1;", "}", "int g() {", "        return 2;", "}"), " ".repeat(8)],
  ["yaml at two", lines("server:", "  port: 80", "  tls:", "    cert: a", "    key: b", "client:", "  retries: 3"), "  "],
  ["more tabbed lines than spaced", lines("a", "\tb", "\tc", "\td", "    e", "    f"), TAB],
  ["more spaced lines than tabbed", lines("a", "\tb", "    c", "    d", "        e"), "    "],
  ["nested blocks over a stray step", lines("a", "    b", "        c", "            d", "e", "  f", "  g"), "    "],
  ["one indented line", lines("a", "    b"), "    "],
  ["an odd step", lines("a", "   b"), "  "],
  ["an empty file", lines(""), "  "],
  ["blank lines only", lines("", "   ", "\t", ""), "  "],
  ["only the first lines", Text.of([...repeated(SAMPLED_LINES / 2, "a"), ...repeated(SAMPLED_LINES / 2, "\tb"), ...repeated(SAMPLED_LINES, "    c")]), TAB],
])("detects %s", (_, doc, unit) => {
  expect(detectIndentation(doc).unit).toBe(unit)
})

test.each<[string, string, number]>([
  ["spaces set the tab width", "a\n    b", 4],
  ["two spaces", "a\n  b", 2],
  ["tabs keep the default width", "a\n\tb", 4],
])("the state follows the text: %s", (_, doc, tabSize) => {
  const state = EditorState.create({ doc, extensions: indentation })
  expect(state.tabSize).toBe(tabSize)
  expect(state.facet(indentUnit)).toBe(detectIndentation(state.doc).unit)
})

test("a replaced text is read again and an edit is not", () => {
  const state = EditorState.create({ doc: "a\n    b", extensions: indentation })
  const replaced = state.update({ changes: { from: 0, to: state.doc.length, insert: "a\n\tb" } }).state
  expect(replaced.facet(indentUnit)).toBe(TAB)
  const edited = replaced.update({ changes: { from: 0, to: replaced.doc.length, insert: "a\n  b" }, userEvent: "input.paste" }).state
  expect(edited.facet(indentUnit)).toBe(TAB)
})
