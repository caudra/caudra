import { afterEach, expect, test } from "bun:test"
import { findNext, findPrevious, gotoLine } from "@codemirror/search"
import { EditorState } from "@codemirror/state"
import { EditorView, type Command, type KeyBinding } from "@codemirror/view"

import { find, findKeymap, openReplacePanel, openUnshifted } from "./find"

type Platform = "linux" | "win" | "mac"

const REPLACE_FIELD = "input[name=replace]"
const SEARCH_FIELD = "input[name=search]"

const views: EditorView[] = []

afterEach(() => {
  for (const view of views.splice(0)) view.destroy()
  document.body.replaceChildren()
})

function create(readOnly: boolean) {
  const view = new EditorView({ parent: document.body, state: EditorState.create({ doc: "needle", extensions: [find, EditorState.readOnly.of(readOnly)] }) })
  views.push(view)
  return view
}

/** The commands `key` runs on `platform`, as CodeMirror picks a binding's platform key over its `key`. */
const commandsFor = (key: string, platform: Platform) =>
  findKeymap.filter((binding: KeyBinding) => (binding[platform] ?? binding.key) === key).map(binding => binding.run)

test.each<[string, string, Platform, Command[]]>([
  ["Mod-d is left to adding the next occurrence", "Mod-d", "linux", []],
  ["Mod-Shift-l is left to Mod-F2", "Mod-Shift-l", "linux", []],
  ["Ctrl-g goes to a line on Linux", "Ctrl-g", "linux", [gotoLine]],
  ["Ctrl-g goes to a line on Windows", "Ctrl-g", "win", [gotoLine]],
  ["Ctrl-g goes to a line on Mac", "Ctrl-g", "mac", [gotoLine]],
  ["Mod-g finds nothing on Linux", "Mod-g", "linux", []],
  ["Mod-g finds nothing on Windows", "Mod-g", "win", []],
  ["Mod-g finds the next match on Mac", "Mod-g", "mac", [findNext]],
  ["F3 finds the next match", "F3", "linux", [findNext]],
  ["Mod-f opens the panel", "Mod-f", "linux", [openUnshifted]],
  ["Mod-h opens Replace on Linux", "Mod-h", "linux", [openReplacePanel]],
  ["Mod-Alt-f opens Replace on Mac", "Mod-Alt-f", "mac", [openReplacePanel]],
  ["Mod-h is left to macOS", "Mod-h", "mac", []],
])("find keymap: %s", (_, key, platform, expected) => {
  expect(commandsFor(key, platform)).toEqual(expected)
})

test("Shift steps back where the key steps forward", () => {
  expect(findKeymap.filter(binding => binding.run === findNext).map(binding => binding.shift)).toEqual([findPrevious, findPrevious])
})

test.each<[string, boolean, boolean]>([
  ["Ctrl+F opens the panel", false, true],
  ["Ctrl+Shift+F is left to the project search", true, false],
])("%s", (_, shiftKey, opened) => {
  const view = create(false)
  const event = new KeyboardEvent("keydown", { key: "f", code: "KeyF", ctrlKey: true, shiftKey, cancelable: true, bubbles: true })

  view.contentDOM.dispatchEvent(event)

  expect(event.defaultPrevented).toBe(opened)
  expect(view.dom.querySelector(SEARCH_FIELD) !== null).toBe(opened)
})

test("open replace focuses Replace", () => {
  const view = create(false)

  openReplacePanel(view)

  expect(document.activeElement).toBe(view.dom.querySelector(REPLACE_FIELD))
})

test("a read-only text's panel has Find and no Replace", () => {
  const view = create(true)

  openReplacePanel(view)

  expect(view.dom.querySelector(SEARCH_FIELD)).not.toBeNull()
  expect(view.dom.querySelector(REPLACE_FIELD)).toBeNull()
})
