import { expect, test } from "bun:test"

import { ariaKeys, editorAction, keyTitle, pickedColor, type EditorAction } from "./keys"

const press = (init: KeyboardEventInit) => new KeyboardEvent("keydown", init)

test.each<[string, KeyboardEventInit, boolean, EditorAction | null]>([
  ["R picks the rectangle", { key: "r", code: "KeyR" }, false, "tool-rect"],
  ["its digit does too", { key: "2", code: "Digit2" }, false, "tool-rect"],
  ["a Cyrillic layout goes by the key's place", { key: "к", code: "KeyR" }, false, "tool-rect"],
  ["AZERTY digits go by the key's place", { key: "é", code: "Digit2" }, false, "tool-rect"],
  ["V and 1 select", { key: "1", code: "Digit1" }, false, "tool-select"],
  ["M places markers", { key: "m", code: "KeyM" }, false, "tool-marker"],
  ["0 erases", { key: "0", code: "Digit0" }, false, "tool-eraser"],
  ["Alt+R is no tool key", { key: "r", code: "KeyR", altKey: true }, false, null],
  ["Shift+R is no tool key", { key: "R", code: "KeyR", shiftKey: true }, false, null],
  ["Ctrl+Z undoes off a Mac", { key: "z", code: "KeyZ", ctrlKey: true }, false, "undo"],
  ["Cmd+Z undoes on a Mac", { key: "z", code: "KeyZ", metaKey: true }, true, "undo"],
  ["Ctrl+Z does nothing on a Mac", { key: "z", code: "KeyZ", ctrlKey: true }, true, null],
  ["Mod+Shift+Z redoes", { key: "Z", code: "KeyZ", metaKey: true, shiftKey: true }, true, "redo"],
  ["Ctrl+Y redoes off a Mac", { key: "y", code: "KeyY", ctrlKey: true }, false, "redo"],
  ["Ctrl+Y does nothing on a Mac", { key: "y", code: "KeyY", ctrlKey: true }, true, null],
  ["Mod+Shift+> is larger", { key: ">", code: "Period", ctrlKey: true, shiftKey: true }, false, "size-up"],
  ["Mod+Shift+< is smaller, by the Comma key", { key: ",", code: "Comma", ctrlKey: true, shiftKey: true }, false, "size-down"],
  ["Mod+Backspace clears", { key: "Backspace", code: "Backspace", metaKey: true }, true, "clear"],
  ["Backspace deletes", { key: "Backspace", code: "Backspace" }, true, "delete"],
  ["Shift+arrow nudges further", { key: "ArrowLeft", code: "ArrowLeft", shiftKey: true }, false, "nudge-far"],
  ["? opens the help", { key: "?", code: "Slash", shiftKey: true }, false, "help"]
])("%s", (_, init, mac, action) => {
  expect(editorAction(press(init), mac)).toBe(action)
})

test.each<[string, KeyboardEventInit, ReturnType<typeof pickedColor>]>([
  ["W picks yellow", { key: "w", code: "KeyW" }, "yellow"],
  ["R picks blue", { key: "r", code: "KeyR" }, "blue"],
  ["another key picks none", { key: "x", code: "KeyX" }, null]
])("while picking a color, %s", (_, init, color) => {
  expect(pickedColor(press(init), false)).toBe(color)
})

test.each<[EditorAction, boolean, string, string]>([
  ["tool-rect", false, "Rectangle (R or 2)", "R 2"],
  ["redo", false, "Redo (Ctrl+Shift+Z or Ctrl+Y)", "Control+Shift+Z Control+Y"],
  ["redo", true, "Redo (⌘+Shift+Z)", "Meta+Shift+Z"]
])("%s shows its keys (Mac: %p)", (action, mac, title, aria) => {
  expect(keyTitle(action, mac)).toBe(title)
  expect(ariaKeys(action, mac)).toBe(aria)
})
