import { expect, test } from "bun:test"

import { altLetterContext, CHAT_KEYS, dispatchKey, EDITOR_KEYS, editorContext, keyContext, matchesKey, shellContext, type KeyContext } from "#web/lib/keybindings"

const SHELL: KeyContext = { typing: false, editor: false, terminal: false, dialog: false, online: true }

test.each([
  ["linux", false, { ctrlKey: true }, true],
  ["mac", true, { metaKey: true }, true],
  ["wrong modifier", true, { ctrlKey: true }, false],
  ["extra modifier", false, { ctrlKey: true, altKey: true }, false],
  ["extra shift", false, { ctrlKey: true, shiftKey: true }, false],
] as const)("mod shortcut matches %s", (_, mac, modifiers, matched) => {
  expect(matchesKey(new KeyboardEvent("keydown", { key: "b", ...modifiers }), "mod+b", mac)).toBe(matched)
})

test.each([
  ["mac option letter", { key: "∑", code: "KeyW" }, true],
  ["non-latin layout", { key: "ц", code: "KeyW" }, true],
  ["latin letter wins over position", { key: "z", code: "KeyW" }, false],
] as const)("alt letter shortcut matches %s", (_, keys, matched) => {
  expect(matchesKey(new KeyboardEvent("keydown", { ...keys, altKey: true }), "alt+w", true)).toBe(matched)
})

test.each([
  ["linux", false, { key: "z", code: "KeyZ", altKey: true }, true],
  ["windows altgr", false, { key: "z", code: "KeyZ", altKey: true, ctrlKey: true }, false],
  ["mac option", true, { key: "Ω", code: "KeyZ", altKey: true }, true],
  ["mac command", true, { key: "z", code: "KeyZ", metaKey: true }, false],
] as const)("word wrap key matches %s", (_, mac, keys, matched) => {
  expect(matchesKey(new KeyboardEvent("keydown", keys), EDITOR_KEYS.wordWrap, mac)).toBe(matched)
})

test.each([
  ["a code editor", "cm", true],
  ["the page", "page", true],
  ["a text field", "input", false],
] as const)("editor keys work in %s", (_, place, works) => {
  const root = document.createElement("div")
  if (place === "cm") root.className = "cm-editor"
  const target = place === "input" ? document.createElement("input") : document.createElement("div")
  root.append(target)
  expect(editorContext(keyContext(target, true))).toBe(works)
})

test.each(["input", "textarea", "select", "div"])("typing in %s keeps its own keys", (tag) => {
  const element = document.createElement(tag)
  if (tag === "div") element.setAttribute("contenteditable", "true")
  const event = new KeyboardEvent("keydown", { key: "n", ctrlKey: true, cancelable: true })
  let ran = false
  dispatchKey(event, [{ id: "new", keys: "ctrl+n", label: "New session", when: shellContext, run: () => { ran = true } }], keyContext(element, true), false)
  expect([ran, event.defaultPrevented]).toEqual([false, false])
})

test.each(["typing", "terminal", "dialog"] as const)("when clauses protect %s", (field) => {
  const event = new KeyboardEvent("keydown", { key: "?", shiftKey: true, cancelable: true })
  let ran = false
  dispatchKey(event, [{ id: "help", keys: "?", label: "Help", when: shellContext, run: () => { ran = true } }], { ...SHELL, [field]: true }, false)
  expect([ran, event.defaultPrevented]).toEqual([false, false])
})

test("a matching enabled action prevents the browser default, a reservation does not", () => {
  let calls = 0
  const key = () => new KeyboardEvent("keydown", { key: "n", ctrlKey: true, cancelable: true })
  const handled = key()
  const reserved = key()
  const binding = { id: "new", keys: "ctrl+n", label: "New", when: shellContext }
  dispatchKey(handled, [{ ...binding, run: () => { calls++ } }], SHELL, false)
  dispatchKey(reserved, [binding], SHELL, false)
  expect([calls, handled.defaultPrevented, reserved.defaultPrevented]).toEqual([1, true, false])
})

test.each([
  ["page", {}, false, true],
  ["text field", { typing: true }, false, true],
  ["text field on a mac", { typing: true }, true, false],
  ["page on a mac", {}, true, true],
  ["terminal", { terminal: true }, false, false],
  ["dialog", { dialog: true }, false, false],
] as const)("whether an Alt+letter key works in a %s", (_, context, mac, opens) => {
  expect(altLetterContext({ ...SHELL, ...context }, mac)).toBe(opens)
})

test.each([
  ["linux", false, { key: "t", code: "KeyT", altKey: true }, true],
  ["mac option", true, { key: "†", code: "KeyT", altKey: true }, true],
  ["ctrl, which opens a browser tab", false, { key: "t", code: "KeyT", ctrlKey: true }, false],
] as const)("the todo list key matches %s", (_, mac, keys, matched) => {
  expect(matchesKey(new KeyboardEvent("keydown", keys), CHAT_KEYS.todos, mac)).toBe(matched)
})
