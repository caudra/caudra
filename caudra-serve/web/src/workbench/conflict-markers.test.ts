import { afterEach, expect, test } from "bun:test"
import { EditorState, Text, type Extension, type TransactionSpec } from "@codemirror/state"
import { EditorView } from "@codemirror/view"
import { history, undo } from "@codemirror/commands"

import { compareConflict, conflictMarkers, conflicts, parseConflicts, type Conflict } from "./conflict-markers"

const TWO_WAY = "a\n<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> topic\nz\n"
const DIFF3 = "<<<<<<< HEAD\nours\n||||||| base\nold\n=======\ntheirs\n>>>>>>> topic\n"
const TWO_BLOCKS = "<<<<<<< HEAD\none\n=======\nuno\n>>>>>>> topic\nmiddle\n<<<<<<< HEAD\ntwo\n=======\ndos\n>>>>>>> topic\n"
const NO_TRAILING_BREAK = "a\n<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> topic"

type Lines = { start: number; base: number | null; separator: number; end: number }

const views: EditorView[] = []

afterEach(() => {
  for (const view of views.splice(0)) view.destroy()
  document.body.replaceChildren()
})

function lines(doc: Text, found: readonly Conflict[]): Lines[] {
  const number = (position: number) => doc.lineAt(position).number
  return found.map(({ start, base, separator, end }) => ({ start: number(start), base: base === null ? null : number(base), separator: number(separator), end: number(end) }))
}

/** Splits on "\n" only, so a CRLF file keeps its "\r" in each line as an editor set to "\n" would. */
const text = (doc: string) => Text.of(doc.split("\n"))

test.each<[string, string, Lines[]]>([
  ["a two-way block", TWO_WAY, [{ start: 2, base: null, separator: 4, end: 6 }]],
  ["a diff3 block with its base", DIFF3, [{ start: 1, base: 3, separator: 5, end: 7 }]],
  ["two blocks, the second with empty sides", "<<<<<<< a\n=======\n>>>>>>> b\nx\n<<<<<<<\nours\n=======\ntheirs\n>>>>>>>\n",
    [{ start: 1, base: null, separator: 2, end: 3 }, { start: 5, base: null, separator: 7, end: 9 }]],
  ["CRLF line ends", "<<<<<<< HEAD\r\nours\r\n=======\r\ntheirs\r\n>>>>>>> topic\r\n", [{ start: 1, base: null, separator: 3, end: 5 }]],
  ["a start marker inside a block starts it again", "<<<<<<< outer\na\n<<<<<<< inner\nb\n=======\nc\n>>>>>>> inner\nd\n=======\ne\n>>>>>>> outer\n",
    [{ start: 3, base: null, separator: 5, end: 7 }]],
  ["markers inside strings", "const start = \"<<<<<<< HEAD\"\nconst middle = '======='\nconst end = `>>>>>>> topic`\n", []],
  ["indented markers", "  <<<<<<< HEAD\nours\n  =======\ntheirs\n  >>>>>>> topic\n", []],
  ["runs of eight", "<<<<<<<< HEAD\nours\n========\ntheirs\n>>>>>>>> topic\n", []],
  ["a marker joined to its label", "<<<<<<<HEAD\nours\n=======\ntheirs\n>>>>>>>topic\n", []],
  ["an unterminated block", "<<<<<<< HEAD\nours\n=======\ntheirs\n", []],
  ["an end marker before the separator", "<<<<<<< HEAD\nours\n>>>>>>> topic\n=======\n", []],
  ["markers without a start", "=======\n>>>>>>> topic\n", []],
])("parse %s", (_, doc, expected) => {
  const parsed = text(doc)
  expect(lines(parsed, parseConflicts(parsed))).toEqual(expected)
})

test.each<[string, string, TransactionSpec["changes"]]>([
  ["typing inside a side", TWO_WAY, { from: TWO_WAY.indexOf("ours"), insert: "x" }],
  ["a new line inside a side", TWO_WAY, { from: TWO_WAY.indexOf("ours"), insert: "line\n" }],
  ["text before every block", TWO_BLOCKS, { from: 0, insert: "top\n\n" }],
  ["deleting a separator", TWO_WAY, { from: TWO_WAY.indexOf("======="), to: TWO_WAY.indexOf("theirs") }],
  ["editing a marker's label", TWO_WAY, { from: TWO_WAY.indexOf("HEAD"), to: TWO_WAY.indexOf("HEAD") + 4, insert: "main" }],
  ["typing before a marker", TWO_WAY, { from: TWO_WAY.indexOf("<<<<<<<"), insert: " " }],
  ["joining a marker to the line above", TWO_WAY, { from: TWO_WAY.indexOf("<<<<<<<") - 1, to: TWO_WAY.indexOf("<<<<<<<") }],
  ["pasting a block", "x\n", { from: 2, insert: DIFF3 }],
  ["typing the end marker of an open block", "<<<<<<< HEAD\nours\n=======\ntheirs\n", { from: 33, insert: ">>>>>>> topic\n" }],
])("after %s the blocks match a fresh parse", (_, doc, changes) => {
  const state = EditorState.create({ doc, extensions: conflicts }).update({ changes }).state
  expect(state.field(conflicts)).toEqual(parseConflicts(state.doc))
})

function mount(doc: string, ...extensions: Extension[]) {
  const view = new EditorView({ parent: document.body, state: EditorState.create({ doc, extensions: [history(), conflictMarkers, ...extensions] }) })
  views.push(view)
  return view
}

const actions = (view: EditorView) => [...view.dom.querySelectorAll<HTMLElement>(".cm-conflict-actions")]
const labels = (row: HTMLElement) => [...row.querySelectorAll("button")].map(button => button.textContent)

function click(row: HTMLElement, label: string) {
  const button = [...row.querySelectorAll("button")].find(candidate => candidate.textContent === label)
  if (!button) throw new Error(`no ${label} button`)
  button.click()
}

test.each<[string, string, string, string]>([
  ["Accept Current keeps ours", TWO_WAY, "Accept Current", "a\nours\nz\n"],
  ["Accept Incoming keeps theirs", TWO_WAY, "Accept Incoming", "a\ntheirs\nz\n"],
  ["Accept Both keeps ours then theirs", TWO_WAY, "Accept Both", "a\nours\ntheirs\nz\n"],
  ["Accept Current leaves out the diff3 base", DIFF3, "Accept Current", "ours\n"],
  ["Accept Incoming at the end of a file without a final line break", NO_TRAILING_BREAK, "Accept Incoming", "a\ntheirs"],
])("%s as one undo step", (_, doc, label, expected) => {
  const view = mount(doc)
  click(actions(view)[0], label)
  expect(view.state.doc.toString()).toBe(expected)
  expect(actions(view)).toHaveLength(0)
  undo(view)
  expect(view.state.doc.toString()).toBe(doc)
})

test("typing right after an accept is a separate undo step", () => {
  const view = mount(TWO_WAY)
  click(actions(view)[0], "Accept Incoming")
  const accepted = view.state.doc.toString()
  view.dispatch(view.state.replaceSelection("x"), { userEvent: "input.type" })
  undo(view)
  expect(view.state.doc.toString()).toBe(accepted)
})

test("accepting a side keeps CRLF line ends", () => {
  const view = mount("<<<<<<< HEAD\r\nours\r\n=======\r\ntheirs\r\n>>>>>>> topic\r\nz\r\n", EditorState.lineSeparator.of("\r\n"))
  click(actions(view)[0], "Accept Both")
  expect(view.state.sliceDoc()).toBe("ours\r\ntheirs\r\nz\r\n")
})

test("each block gets its own actions", () => {
  const view = mount(TWO_BLOCKS)
  click(actions(view)[1], "Accept Incoming")
  expect(view.state.doc.toString()).toBe("<<<<<<< HEAD\none\n=======\nuno\n>>>>>>> topic\nmiddle\ndos\n")
  click(actions(view)[0], "Accept Current")
  expect(view.state.doc.toString()).toBe("one\nmiddle\ndos\n")
})

test("Compare shows only with a handler and names the block", () => {
  expect(labels(actions(mount(TWO_BLOCKS))[0])).toEqual(["Accept Current", "Accept Incoming", "Accept Both"])
  const compared: number[] = []
  const view = mount(TWO_BLOCKS, compareConflict.of(index => compared.push(index)))
  click(actions(view)[1], "Compare")
  expect(compared).toEqual([1])
})

test.each<[string, Extension[], string[]]>([
  ["a read-only editor has no accept actions", [EditorState.readOnly.of(true)], []],
  ["a read-only editor keeps Compare", [EditorState.readOnly.of(true), compareConflict.of(() => undefined)], ["Compare"]],
])("%s", (_, extensions, expected) => {
  expect(actions(mount(TWO_WAY, ...extensions)).map(labels)).toEqual(expected.length ? [expected] : [])
})

test("the status counts blocks and steps through them, wrapping", () => {
  const view = mount(TWO_BLOCKS)
  // happy-dom fires selectionchange inside the editor's own update once it has focus.
  view.focus = () => undefined
  const status = () => view.dom.querySelector<HTMLElement>(".cm-conflict-status")
  const step = (label: string) => {
    status()!.querySelector<HTMLElement>(`[aria-label="${label}"]`)!.click()
    return view.state.doc.lineAt(view.state.selection.main.head).number
  }
  expect(status()?.querySelector("span")?.textContent).toBe("2 conflicts")
  expect([step("Next conflict"), step("Next conflict"), step("Next conflict"), step("Previous conflict"), step("Previous conflict")]).toEqual([7, 1, 7, 1, 7])
  click(actions(view)[0], "Accept Current")
  expect(status()?.querySelector("span")?.textContent).toBe("1 conflict")
  click(actions(view)[0], "Accept Current")
  expect(status()).toBeNull()
})

test("a file without markers gets no status", () => {
  expect(mount("plain\n").dom.querySelector(".cm-conflict-status")).toBeNull()
})
