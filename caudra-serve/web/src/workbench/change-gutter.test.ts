import { afterEach, expect, test } from "bun:test"
import { history, undo } from "@codemirror/commands"
import { EditorState } from "@codemirror/state"
import { EditorView, runScopeHandlers } from "@codemirror/view"
import { javascript } from "@codemirror/lang-javascript"

import { fallbackStructure } from "#web/diff/model"
import { changeGutter, changeHunks, changeState, revertChange, setChanges } from "./change-gutter"
import { editing } from "./editing"
import { UNSAVED_HUNK } from "./hunk-actions"

const OLD = "export const value = 1\n"
const NEXT = "export const value = 2\n"
const views: EditorView[] = []

afterEach(() => {
  for (const view of views.splice(0)) view.destroy()
  document.body.replaceChildren()
})

function create(old: string, next: string) {
  const view = new EditorView({ parent: document.body, state: EditorState.create({ doc: next,
    extensions: [history(), changeGutter, javascript(), editing({ path: "file.ts" }), EditorState.lineSeparator.of(next.includes("\r\n") ? "\r\n" : "\n")],
  }) })
  view.dispatch({ effects: setChanges.of({ old, structure: fallbackStructure(old, next) }) })
  views.push(view)
  return view
}

test.each<[string, string, string, "added" | "modified" | "deleted", number, boolean]>([
  ["addition", "a\n", "a\nb\n", "added", 2, false],
  ["modification", "a\n", "b\n", "modified", 1, false],
  ["deletion at line one", "a\nb\n", "b\n", "deleted", 1, false],
  ["deletion with changed final newline", "a\nb", "a", "modified", 1, false],
  ["deletion before final empty line", "a\nb\n", "a\n", "deleted", 2, false],
  ["deletion of all text", "a", "", "deleted", 1, false],
])("marks %s", (_, old, next, kind, line, below) => {
  const state = EditorState.create({ doc: next })
  const hunks = changeHunks(state, { old, structure: fallbackStructure(old, next) })
  expect(hunks.flatMap(hunk => hunk.marks).map(mark => ({ kind: mark.kind, line: state.doc.lineAt(mark.at).number, below: mark.below }))).toEqual([{ kind, line, below }])
})

test("a pure deletion past the final line places its wedge below it", () => {
  const state = EditorState.create({ doc: "a" })
  const structure = fallbackStructure("a\nb", "a")
  structure.hunks[0]!.rows = [["=", 1, 1], ["-", 2, []]]
  const hunks = changeHunks(state, { old: "a\nb", structure })
  expect(hunks[0]!.marks).toEqual([{ at: state.doc.length, kind: "deleted", below: true }])
})

test("hunks and markers map through edits without resetting on an action update", () => {
  const view = create(OLD, NEXT)
  const source = view.state.field(changeState).source!
  view.dispatch({ changes: { from: 0, insert: "prefix\n" } })
  view.dispatch({ effects: setChanges.of({ ...source, stageDisabled: UNSAVED_HUNK }) })
  const hunk = view.state.field(changeState).hunks[0]!
  expect(hunk.to).toBe(view.state.doc.length)
  expect(view.state.doc.lineAt(hunk.marks[0]!.at).number).toBe(2)
})

test("an equal changes value preserves the field, markers and open peek", () => {
  const view = create(OLD, NEXT)
  runScopeHandlers(view, new KeyboardEvent("keydown", { key: "F3", altKey: true }), "editor")
  const before = view.state.field(changeState)
  const marker = view.dom.querySelector(".cm-change-marker")
  const peek = view.dom.querySelector(".cm-change-peek")
  view.dispatch({ effects: setChanges.of({ ...before.source! }) })
  expect(view.state.field(changeState) === before).toBe(true)
  expect(view.dom.querySelector(".cm-change-marker") === marker).toBe(true)
  expect(view.dom.querySelector(".cm-change-peek") === peek).toBe(true)
})

test.each<[string, string, string]>([
  ["modification", OLD, NEXT],
  ["addition", "a\n", "a\nb\n"],
  ["deletion at start", "a\nb\n", "b\n"],
  ["deletion at end", "a\nb", "a"],
  ["empty draft", "a", ""],
  ["empty index", "", "a"],
  ["CRLF", "a\r\nb\r\n", "a\r\nc\r\n"],
  ["last newline added", "a", "a\n"],
  ["last newline removed", "a\n", "a"],
])("revert and undo preserve %s", (_, old, next) => {
  const view = create(old, next)
  expect(revertChange(view, 0)).toBe(true)
  expect(view.state.sliceDoc()).toBe(old)
  view.contentDOM.blur()
  expect(undo(view)).toBe(true)
  expect(view.state.sliceDoc()).toBe(next)
})

test("keyboard peek is labelled, keeps focus through replies, and returns it on Escape", async () => {
  const view = create(OLD, NEXT)
  const key = new KeyboardEvent("keydown", { key: "F3", altKey: true, bubbles: true })
  expect(runScopeHandlers(view, key, "editor")).toBe(true)
  const peek = view.dom.querySelector<HTMLElement>(".cm-change-peek")!
  expect(peek.getAttribute("role")).toBe("group")
  expect(peek.getAttribute("aria-label")).toBe("Change 1 of 1")
  expect(peek.querySelector(".cm-change-old")?.textContent).toBe(OLD.trimEnd())
  expect(peek.querySelector(".cm-change-old span")).not.toBeNull()
  expect(document.activeElement).toBe(peek)
  view.dispatch({ effects: setChanges.of({ ...view.state.field(changeState).source!, stageDisabled: UNSAVED_HUNK }) })
  await Promise.resolve()
  expect(document.activeElement).toBe(peek)
  peek.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }))
  expect(view.dom.querySelector(".cm-change-peek")).toBeNull()
  expect(document.activeElement).toBe(view.contentDOM)
})

test("stage chord coexists with multi-cursor chords and refuses dirty drafts", () => {
  const view = create(OLD, NEXT)
  const staged: number[] = []
  const source = view.state.field(changeState).source!
  const stage = (hunk: { index: number }) => staged.push(hunk.index)
  const chord = () => {
    runScopeHandlers(view, new KeyboardEvent("keydown", { key: "k", ctrlKey: true }), "editor")
    runScopeHandlers(view, new KeyboardEvent("keydown", { key: "s", ctrlKey: true, altKey: true }), "editor")
  }
  view.dispatch({ effects: setChanges.of({ ...source, stage, stageDisabled: UNSAVED_HUNK }) })
  chord()
  expect(staged).toEqual([])
  view.dispatch({ effects: setChanges.of({ ...source, stage }) })
  chord()
  expect(staged).toEqual([0])
})

test("next and previous change wrap, including a cursor past the last hunk", () => {
  const lines = Array.from({ length: 30 }, (_, index) => `line ${index}`)
  const old = lines.join("\n")
  lines[1] = "first change"
  lines[20] = "second change"
  const view = create(old, lines.join("\n"))
  const next = (back = false) => runScopeHandlers(view, new KeyboardEvent("keydown", { key: "F3", altKey: true, shiftKey: back }), "editor")
  view.dispatch({ selection: { anchor: view.state.doc.length } })
  next()
  expect(view.state.field(changeState).open).toBe(0)
  next(true)
  expect(view.state.field(changeState).open).toBe(1)
  next()
  expect(view.state.field(changeState).open).toBe(0)
})
