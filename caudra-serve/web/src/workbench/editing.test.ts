import { afterEach, expect, test } from "bun:test"
import { EditorSelection, EditorState } from "@codemirror/state"
import { EditorView } from "@codemirror/view"
import { undo } from "@codemirror/commands"

import { editing } from "./editing"

const DOC = "let name = value"
const NAME: [number, number] = [4, 8]
const VALUE: [number, number] = [11, 16]

const views: EditorView[] = []

afterEach(() => {
  for (const view of views.splice(0)) view.destroy()
  document.body.replaceChildren()
})

function create(ranges: [number, number][]) {
  const view = new EditorView({ parent: document.body, state: EditorState.create({
    doc: DOC,
    selection: EditorSelection.create(ranges.map(([anchor, head]) => EditorSelection.range(anchor, head))),
    extensions: editing(),
  }) })
  views.push(view)
  return view
}

/** Types `text` as the browser announces it, before it would change the page. */
function type(view: EditorView, text: string) {
  const event = new InputEvent("beforeinput", { inputType: "insertText", data: text, cancelable: true, bubbles: true })
  view.contentDOM.dispatchEvent(event)
  return event
}

test.each<[string, string, [number, number][], string]>([
  ["a bracket wraps the selection", "(", [NAME], "let (name) = value"],
  ["a quote wraps the selection", "\"", [NAME], "let \"name\" = value"],
  ["every selection wraps", "[", [NAME, VALUE], "let [name] = [value]"],
  ["other text replaces the selection", "x", [NAME], "let x = value"],
])("typing over a selection: %s", (_, text, ranges, expected) => {
  const view = create(ranges)
  expect(type(view, text).defaultPrevented).toBe(true)
  expect(view.state.sliceDoc()).toBe(expected)
})

test("undo puts the selection's text back", () => {
  const view = create([NAME, VALUE])
  type(view, "(")
  undo(view)
  expect(view.state.sliceDoc()).toBe(DOC)
})

test("typing at a cursor is left to the browser", () => {
  const view = create([[NAME[0], NAME[0]]])
  expect(type(view, "(").defaultPrevented).toBe(false)
  expect(view.state.sliceDoc()).toBe(DOC)
})
