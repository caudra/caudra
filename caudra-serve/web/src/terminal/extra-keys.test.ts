import { expect, test } from "bun:test"

import { APP_FN_KEY, APP_KEY_ROWS, extraKeyBytes, KEY_ROW, withAlt, withControl, withFn, type ExtraKey } from "#web/terminal/extra-keys"

const NORMAL = { applicationCursor: false, control: false, alt: false }
const APPLICATION = { ...NORMAL, applicationCursor: true }
const CONTROL = { ...NORMAL, control: true }
const ALT = { ...NORMAL, alt: true }
const BOTH = { ...NORMAL, control: true, alt: true }

test.each<[ExtraKey, typeof NORMAL, string]>([
  ["Escape", NORMAL, "\x1b"],
  ["Escape", CONTROL, "\x1b"],
  ["Escape", ALT, "\x1b"],
  ["Tab", NORMAL, "\t"],
  ["ArrowUp", NORMAL, "\x1b[A"],
  ["ArrowDown", NORMAL, "\x1b[B"],
  ["ArrowRight", NORMAL, "\x1b[C"],
  ["ArrowLeft", NORMAL, "\x1b[D"],
  ["ArrowUp", APPLICATION, "\x1bOA"],
  ["ArrowLeft", APPLICATION, "\x1bOD"],
  ["ArrowLeft", CONTROL, "\x1b[1;5D"],
  ["ArrowRight", { ...APPLICATION, control: true }, "\x1b[1;5C"],
  ["ArrowLeft", ALT, "\x1b[1;3D"],
  ["ArrowLeft", BOTH, "\x1b[1;7D"],
  ["Home", NORMAL, "\x1b[H"],
  ["End", NORMAL, "\x1b[F"],
  ["Home", APPLICATION, "\x1bOH"],
  ["End", CONTROL, "\x1b[1;5F"],
  ["PageUp", NORMAL, "\x1b[5~"],
  ["PageDown", APPLICATION, "\x1b[6~"],
  ["PageUp", ALT, "\x1b[5;3~"],
  ["PageDown", CONTROL, "\x1b[6;5~"]
])("%s in %o sends %j", (key, modes, bytes) => {
  expect(extraKeyBytes(key, modes)).toBe(bytes)
})

test.each([
  ["b", "\x1bb"],
  ["\x03", "\x1b\x03"],
  ["\x1b", "\x1b\x1b"],
  ["😀", "\x1b😀"],
  ["ls", "ls"],
  ["\x1b[A", "\x1b[A"]
])("Alt with %j sends %j", (typed, bytes) => {
  expect(withAlt(typed)).toBe(bytes)
})

test.each([
  ["c", "\x03"],
  ["C", "\x03"],
  ["a", "\x01"],
  ["z", "\x1a"],
  ["[", "\x1b"],
  ["\\", "\x1c"],
  ["_", "\x1f"],
  ["@", "\x00"],
  [" ", "\x00"],
  ["?", "\x7f"],
  ["1", "1"],
  ["é", "é"],
  ["ß", "ß"],
  ["ls", "ls"],
  ["\x1b[A", "\x1b[A"]
])("Ctrl with %j sends %j", (typed, bytes) => {
  expect(withControl(typed)).toBe(bytes)
})

test.each<[string, boolean, string]>([
  ["w", false, "\x1b[A"],
  ["W", false, "\x1b[A"],
  ["a", false, "\x1b[D"],
  ["s", true, "\x1bOB"],
  ["d", true, "\x1bOC"],
  ["p", false, "\x1b[5~"],
  ["n", true, "\x1b[6~"],
  ["t", false, "\t"],
  ["e", false, "\x1b"],
  ["i", false, "\x1b[2~"],
  ["h", false, "~"],
  ["u", false, "_"],
  ["l", false, "|"],
  [".", false, "\x1c"],
  ["b", false, "\x1bb"],
  ["F", false, "\x1bf"],
  ["x", false, "\x1bx"],
  ["1", false, "\x1bOP"],
  ["4", false, "\x1bOS"],
  ["5", false, "\x1b[15~"],
  ["6", false, "\x1b[17~"],
  ["9", false, "\x1b[20~"],
  ["0", false, "\x1b[21~"],
  ["c", false, "c"],
  ["ws", false, "ws"],
  ["\x1b[A", false, "\x1b[A"]
])("Fn with %j, application cursor %p, sends %j", (typed, applicationCursor, bytes) => {
  expect(withFn(typed, { applicationCursor })).toBe(bytes)
})

test("the page's row keeps its keys, labels and names", () => {
  expect(KEY_ROW.map(({ key, label, name }) => [key, label, name])).toEqual([
    ["Escape", "Esc", "Escape"],
    ["Control", "Ctrl", "Control"],
    ["Tab", "Tab", "Tab"],
    ["ArrowLeft", "←", "Left arrow"],
    ["ArrowUp", "↑", "Up arrow"],
    ["ArrowDown", "↓", "Down arrow"],
    ["ArrowRight", "→", "Right arrow"],
  ])
})

test("the app's rows are even and name every key and swipe once", () => {
  const faces = [APP_FN_KEY, ...APP_KEY_ROWS.flat().flatMap((key) => (key.popup ? [key, key.popup] : [key]))]
  expect(new Set(APP_KEY_ROWS.map((row) => row.length)).size).toBe(1)
  expect(new Set(faces.map(({ name }) => name)).size).toBe(faces.length)
})

test("Shift Tab, a swipe up from Tab, types back tab", () => {
  const tab = APP_KEY_ROWS.flat().find(({ name }) => name === "Tab")
  expect(tab?.popup?.press).toEqual({ text: "\x1b[Z" })
})
