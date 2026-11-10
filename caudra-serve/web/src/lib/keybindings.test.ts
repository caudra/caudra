import { expect, test } from "bun:test"

import { dispatchKey, keyContext, matchesKey, shellContext, type KeyContext } from "@/lib/keybindings"

const SHELL: KeyContext = { typing: false, terminal: false, dialog: false, online: true }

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
