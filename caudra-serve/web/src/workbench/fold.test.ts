import { afterEach, expect, test } from "bun:test"
import { history } from "@codemirror/commands"
import { javascript } from "@codemirror/lang-javascript"
import { foldAll, foldedRanges } from "@codemirror/language"
import { EditorState } from "@codemirror/state"
import { EditorView, lineNumbers, runScopeHandlers } from "@codemirror/view"

import { fallbackStructure } from "#web/diff/model"
import { changeGutter, changeMarkers, changeState, setChanges } from "./change-gutter"
import { editing } from "./editing"
import { folding } from "./fold"

const DOC = "function first() {\n  const word = 1\n  return word\n}\n\n\n\n\nfunction second() {\n  return word\n}\n"
const CHANGED = DOC.replace("return word", "return 2")
const SECOND_WORD = DOC.indexOf("word", DOC.indexOf("word") + 1)
const BRACKET_KEY_CODE = { "[": 219, "]": 221 }
const FIRST_LINES = "1–4"
const SECOND_FUNCTION_LINE = 9
const views: EditorView[] = []

type Key = KeyboardEventInit & { key: string }

const CTRL_K: Key = { key: "k", ctrlKey: true }
const fold = (bracket: "[" | "]"): Key => ({ key: bracket === "[" ? "{" : "}", keyCode: BRACKET_KEY_CODE[bracket], ctrlKey: true, shiftKey: true })

afterEach(() => {
  for (const view of views.splice(0)) view.destroy()
  document.body.replaceChildren()
})

function create(doc = DOC, old?: string) {
  const view = new EditorView({ parent: document.body, state: EditorState.create({ doc,
    extensions: [history(), changeGutter, folding, javascript(), editing({ path: "file.js" })],
  }) })
  if (old !== undefined) view.dispatch({ effects: setChanges.of({ old, structure: fallbackStructure(old, doc) }) })
  views.push(view)
  return view
}

const press = (view: EditorView, keys: Key[]) => keys.map(key => runScopeHandlers(view, new KeyboardEvent("keydown", key), "editor"))
const foldedCount = (view: EditorView) => foldedRanges(view.state).size

test.each<[string, boolean, Key[], number]>([
  ["Ctrl+K Ctrl+0 folds every function", false, [CTRL_K, { key: "0", ctrlKey: true }], 2],
  ["Ctrl+K Ctrl+J unfolds every function", true, [CTRL_K, { key: "j", ctrlKey: true }], 0],
  ["Ctrl+Shift+[ folds the function at the cursor", false, [fold("[")], 1],
  ["Ctrl+Shift+] unfolds the function at the cursor", true, [fold("]")], 1],
])("%s", (_, foldedFirst, keys, folded) => {
  const view = create()
  if (foldedFirst) foldAll(view)
  expect(press(view, keys)).toEqual(keys.map(() => true))
  expect(foldedCount(view)).toBe(folded)
})

test("Ctrl+K Ctrl+D still skips to the next occurrence beside the fold chords", () => {
  const view = create()
  view.dispatch({ selection: { anchor: DOC.indexOf("word"), head: DOC.indexOf("word") + "word".length } })
  press(view, [CTRL_K, { key: "d", ctrlKey: true }])
  expect(view.state.selection.main.from).toBe(SECOND_WORD)
})

test("Ctrl+K Ctrl+R still reverts the change at the cursor beside the fold chords", () => {
  const view = create(CHANGED, DOC)
  view.dispatch({ selection: { anchor: CHANGED.indexOf("return 2") } })
  press(view, [CTRL_K, { key: "r", ctrlKey: true }])
  expect(view.state.sliceDoc()).toBe(DOC)
})

test("the chevron names its lines, folds on click, and the placeholder unfolds", () => {
  const view = create()
  const marker = () => view.dom.querySelector<HTMLButtonElement>(".cm-fold-marker")!
  expect(marker().getAttribute("aria-label")).toBe(`Fold lines ${FIRST_LINES}`)
  marker().click()
  expect(foldedCount(view)).toBe(1)
  expect(marker().getAttribute("aria-label")).toBe(`Unfold lines ${FIRST_LINES}`)
  const placeholder = view.dom.querySelector<HTMLButtonElement>(".cm-foldPlaceholder")!
  expect(placeholder.getAttribute("aria-label")).toBe("Unfold")
  placeholder.click()
  expect(foldedCount(view)).toBe(0)
})

test("a change inside a fold marks the fold's first line, and showing it unfolds", () => {
  const view = create(CHANGED, DOC)
  const markedLines = () => {
    const lines: number[] = []
    changeMarkers(view.state).between(0, view.state.doc.length, from => { lines.push(view.state.doc.lineAt(from).number) })
    return lines
  }
  expect(markedLines()).toEqual([3])
  foldAll(view)
  expect(markedLines()).toEqual([1])
  press(view, [{ key: "F3", altKey: true }])
  expect(view.state.field(changeState).open).toBe(0)
  expect(foldedCount(view)).toBe(1)
  expect(view.state.doc.lineAt(foldedRanges(view.state).iter().from).number).toBe(SECOND_FUNCTION_LINE)
})

test("the gutters expose their buttons and keep the line numbers hidden", () => {
  const view = new EditorView({ parent: document.body, state: EditorState.create({ doc: DOC, extensions: [lineNumbers(), folding, javascript()] }) })
  views.push(view)
  view.dispatch({})
  expect(view.dom.querySelector(".cm-gutters")?.hasAttribute("aria-hidden")).toBe(false)
  expect(view.dom.querySelector(".cm-lineNumbers")?.getAttribute("aria-hidden")).toBe("true")
})
