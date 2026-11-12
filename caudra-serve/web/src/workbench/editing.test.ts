import { afterEach, expect, test } from "bun:test"
import { EditorSelection, EditorState } from "@codemirror/state"
import { CompletionContext, completionStatus, type CompletionSource } from "@codemirror/autocomplete"
import { EditorView, runScopeHandlers } from "@codemirror/view"
import { undo } from "@codemirror/commands"

import { editing, reading } from "./editing"

const DOC = "let name = value"
const NAME: [number, number] = [4, 8]
const VALUE: [number, number] = [11, 16]
const PATH = "src/main.ts"

const views: EditorView[] = []

afterEach(() => {
  for (const view of views.splice(0)) view.destroy()
  document.body.replaceChildren()
})

function create(ranges: [number, number][]) {
  const view = new EditorView({ parent: document.body, state: EditorState.create({
    doc: DOC,
    selection: EditorSelection.create(ranges.map(([anchor, head]) => EditorSelection.range(anchor, head))),
    extensions: editing({ path: PATH }),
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

test("typing never opens completion and Ctrl-Space does", () => {
  const view = create([[DOC.length, DOC.length]])
  view.dispatch(view.state.update(view.state.replaceSelection(" v"), { userEvent: "input.type" }))
  expect(completionStatus(view.state)).toBeNull()
  expect(runScopeHandlers(view, new KeyboardEvent("keydown", { key: " ", ctrlKey: true }), "editor")).toBe(true)
  expect(completionStatus(view.state)).not.toBeNull()
})

test("completion offers the document's words", async () => {
  const { state } = create([[DOC.length, DOC.length]])
  const typed = state.update(state.replaceSelection(" va")).state
  const context = new CompletionContext(typed, typed.doc.length, true)
  const results = await Promise.all(typed.languageDataAt<CompletionSource>("autocomplete", typed.doc.length).map(source => source(context)))
  expect(results.flatMap(result => result?.options.map(option => option.label) ?? [])).toContain("value")
})

function show(doc: string, path = PATH) {
  const view = new EditorView({ parent: document.body, state: EditorState.create({ doc, extensions: reading({ path }) }) })
  views.push(view)
  return view.contentDOM
}

test.each([
  ["zero width space", "\u200b"], ["left-to-right mark", "\u200e"], ["right-to-left mark", "\u200f"],
  ["left-to-right embedding", "\u202a"], ["right-to-left embedding", "\u202b"], ["pop directional formatting", "\u202c"],
  ["left-to-right override", "\u202d"], ["right-to-left override", "\u202e"],
  ["left-to-right isolate", "\u2066"], ["right-to-left isolate", "\u2067"], ["first strong isolate", "\u2068"], ["pop directional isolate", "\u2069"],
  ["byte order mark", "\ufeff"],
])("a %s is shown", (_, character) => {
  expect(show(`a${character}b`).querySelectorAll(".cm-specialChar")).toHaveLength(1)
})

test.each([["zero width non-joiner", "\u200c"], ["zero width joiner", "\u200d"]])("a %s is left as text", (_, character) => {
  expect(show(`a${character}b`).querySelector(".cm-specialChar")).toBeNull()
})

test.each<[string, string, number]>([
  ["code", PATH, 1],
  ["Markdown", "README.md", 0],
  ["MDX", "docs/page.mdx", 0],
])("trailing spaces in %s", (_, path, marked) => {
  expect(show("line  \nnext", path).querySelectorAll(".cm-trailingSpace")).toHaveLength(marked)
})
