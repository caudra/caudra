import { afterEach, expect, test } from "bun:test"
import { EditorSelection, EditorState, Text, type Extension } from "@codemirror/state"
import { EditorView } from "@codemirror/view"

import { MAX_MATCHES, OCCURRENCE_CLASS, findOccurrences, mirrorOccurrences, occurrence, occurrences, selectedOccurrence, type Occurrence } from "./occurrences"

const DOC = "foo food foo.bar foo_x"
const POINTER = "select.pointer"

const views: EditorView[] = []
afterEach(() => {
  for (const view of views.splice(0)) view.destroy()
})

function mount(doc: string, ...extensions: Extension[]) {
  const view = new EditorView({ parent: document.body, state: EditorState.create({ doc, extensions: [occurrences, ...extensions] }) })
  views.push(view)
  return view
}

const select = (view: EditorView, anchor: number, head = anchor, userEvent: string | null = POINTER) =>
  view.dispatch({ selection: EditorSelection.single(anchor, head), userEvent: userEvent ?? undefined })

const highlighted = (view: EditorView) => [...view.dom.querySelectorAll(`.${OCCURRENCE_CLASS}`)].map(mark => mark.textContent)

test.each<[string, [number, number][], Occurrence | null]>([
  ["a cursor in a word picks the whole word", [[1, 1]], { text: "foo", wholeWord: true }],
  ["a cursor at a word's end picks that word", [[3, 3]], { text: "foo", wholeWord: true }],
  ["a cursor between spaces picks nothing", [[23, 23]], null],
  ["a selection picks its text", [[4, 6]], { text: "fo", wholeWord: false }],
  ["a blank selection picks nothing", [[3, 4]], null],
  ["two cursors pick nothing", [[1, 1], [5, 5]], null],
])("%s", (_, ranges, expected) => {
  const doc = `${DOC}  `
  const state = EditorState.create({ doc, selection: EditorSelection.create(ranges.map(([anchor, head]) => EditorSelection.range(anchor, head))), extensions: EditorState.allowMultipleSelections.of(true) })
  expect(selectedOccurrence(state)).toEqual(expected)
})

test("a selection longer than CodeMirror's limit picks nothing", () => {
  const doc = "x".repeat(201)
  expect(selectedOccurrence(EditorState.create({ doc, selection: { anchor: 0, head: doc.length } }))).toBeNull()
})

test.each<[string, Occurrence, string[]]>([
  ["a word matches only where it stands alone", { text: "foo", wholeWord: true }, ["foo", "foo"]],
  ["a selection matches inside words too", { text: "foo", wholeWord: false }, ["foo", "foo", "foo", "foo"]],
])("%s", (_, query, expected) => {
  const doc = Text.of([DOC])
  const state = EditorState.create({ doc })
  expect(findOccurrences(doc, query, 0, doc.length, state.charCategorizer(0))!.map(({ from, to }) => doc.sliceString(from, to))).toEqual(expected)
})

test("more matches than the limit find none", () => {
  const doc = Text.of([Array.from({ length: MAX_MATCHES + 1 }, () => "a").join(" ")])
  const categorize = EditorState.create({ doc }).charCategorizer(0)
  expect(findOccurrences(doc, { text: "a", wholeWord: true }, 0, doc.length, categorize)).toBeNull()
  expect(findOccurrences(doc, { text: "a", wholeWord: true }, 0, doc.length, categorize, MAX_MATCHES + 1)).toHaveLength(MAX_MATCHES + 1)
})

test("a click in a word highlights it and its other whole-word matches", () => {
  const view = mount(DOC)
  select(view, 1)
  expect(highlighted(view)).toEqual(["foo", "foo"])
})

test("a selection highlights its other matches but not itself", () => {
  const view = mount(DOC)
  select(view, 0, 3)
  expect(highlighted(view)).toEqual(["foo", "foo", "foo"])
})

test("a selection set by code clears the highlight", () => {
  const view = mount(DOC)
  select(view, 1)
  select(view, 5, 5, null)
  expect(highlighted(view)).toEqual([])
})

test("a mirrored editor highlights what its sibling picks, without handing it back", () => {
  const pair: { left: EditorView | null; right: EditorView | null } = { left: null, right: null }
  pair.left = mount(DOC, mirrorOccurrences(() => pair.right))
  pair.right = mount("bar foo", mirrorOccurrences(() => pair.left))
  select(pair.left, 14)
  expect(highlighted(pair.right)).toEqual(["bar"])
  expect(pair.left.state.field(occurrence)).toEqual({ text: "bar", wholeWord: true })
  select(pair.right, 5)
  expect(highlighted(pair.left)).toEqual(["foo", "foo"])
})
