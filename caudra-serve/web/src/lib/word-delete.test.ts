import { afterEach, beforeAll, expect, test } from "bun:test"

import { componentStart, deleteWordOnCtrlW } from "#web/lib/word-delete"

const MARK = "^"
const STOPPED_SHORT = "a press stopped somewhere the marks do not"

/** happy-dom has no `execCommand`, so these tests take the path a browser takes when it refuses the command. */
beforeAll(() => {
  document.execCommand = () => false
})
afterEach(() => document.body.replaceChildren())

/** fish's notation, as the TUI's tests use it: each `^` is where a press must stop. */
function marked(line: string): { text: string; stops: number[] } {
  const stops: number[] = []
  let text = ""
  for (const char of line) {
    if (char === MARK) stops.push(text.length)
    else text += char
  }
  return { text, stops }
}

test.each([
  ["braces and slashes", "^echo ^/^foo/^bar{^aaa,^bbb,^ccc}^bak/^"],
  ["a run of slashes", "^echo ^bak ^///^"],
  ["an at of its own", "^aaa ^@ ^@^aaa^"],
  ["a letter of its own", "^aaa ^a ^@^aaa^"],
  ["runs of ats", "^aaa ^@@@ ^@@^aa^"],
  ["ats inside and outside", "^aa^@@  ^aa@@^a^"],
  ["a windows path", "^C:\\^Users\\^me^"],
  ["dots do not separate", "^file.tar.gz^"],
  ["dashes and underscores do not separate", "^kebab-case_and_snake^"],
  ["a mention of a path", "^@^src/^main.rs^"],
])("a press stops where fish stops: %s", (_, line) => {
  const { text, stops } = marked(line)
  let at = stops.at(-1)!
  for (const expected of stops.slice(0, -1).reverse()) {
    at = componentStart(text.slice(0, at))
    expect(at, STOPPED_SHORT).toBe(expected)
  }
})

function field(tag: "input" | "textarea", value: string, start: number, end = start) {
  const element = document.createElement(tag)
  element.value = value
  document.body.append(element)
  element.focus()
  element.setSelectionRange(start, end)
  element.onkeydown = deleteWordOnCtrlW
  return element
}

function press(target: Element, init: KeyboardEventInit = { key: "w", code: "KeyW", ctrlKey: true }) {
  const event = new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init })
  target.dispatchEvent(event)
  return event
}

test.each([
  ["input", "git commit -m", 13, "git commit "],
  ["textarea", "see src/lib/", 12, "see src/"],
  ["textarea", "first line\nsecond", 17, "first line\n"],
  ["textarea", "first line\nsecond", 11, "first linesecond"],
  ["textarea", "word   ", 7, ""],
  ["input", "", 0, ""],
] as const)("ctrl+w in <%s> deletes back from the caret in %j", (tag, value, caret, left) => {
  const element = field(tag, value, caret)
  const event = press(element)
  expect([element.value, event.defaultPrevented]).toEqual([left, true])
})

test("ctrl+w deletes the selection when there is one, and tells the page the text changed", () => {
  const element = field("textarea", "keep this text", 5, 10)
  let typed = ""
  element.addEventListener("input", (event) => { typed = (event as InputEvent).inputType })
  press(element)
  expect([element.value, typed]).toEqual(["keep text", "deleteWordBackward"])
})

test("ctrl+w in a read-only field deletes nothing but still keeps the window open", () => {
  const element = field("input", "fixed", 5)
  element.readOnly = true
  const event = press(element)
  expect([element.value, event.defaultPrevented]).toEqual(["fixed", true])
})

test("ctrl+w outside a text field keeps the window open", () => {
  const element = document.createElement("div")
  element.addEventListener("keydown", deleteWordOnCtrlW)
  document.body.append(element)
  expect(press(element).defaultPrevented).toBe(true)
})

test.each([
  ["command+w", { key: "w", code: "KeyW", metaKey: true }],
  ["alt+w, which closes a tab of the page", { key: "w", code: "KeyW", altKey: true }],
  ["ctrl+shift+w", { key: "W", code: "KeyW", ctrlKey: true, shiftKey: true }],
] as const)("%s is left alone", (_, init) => {
  const element = field("input", "two words", 9)
  const event = press(element, init)
  expect([element.value, event.defaultPrevented]).toEqual(["two words", false])
})

test("a key something else took is left alone", () => {
  const element = field("input", "two words", 9)
  const editor = document.createElement("div")
  editor.addEventListener("keydown", (event) => event.preventDefault(), { capture: true })
  editor.append(element)
  document.body.append(editor)
  element.focus()
  element.setSelectionRange(9, 9)
  press(element)
  expect(element.value).toBe("two words")
})
