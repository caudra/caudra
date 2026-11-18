import { expect, test } from "bun:test"

import { extraKeyBytes, withControl, type ExtraKey } from "#web/terminal/extra-keys"

const NORMAL = { applicationCursor: false, control: false }
const APPLICATION = { applicationCursor: true, control: false }
const CONTROL = { applicationCursor: false, control: true }

test.each<[ExtraKey, typeof NORMAL, string]>([
  ["Escape", NORMAL, "\x1b"],
  ["Escape", CONTROL, "\x1b"],
  ["Tab", NORMAL, "\t"],
  ["ArrowUp", NORMAL, "\x1b[A"],
  ["ArrowDown", NORMAL, "\x1b[B"],
  ["ArrowRight", NORMAL, "\x1b[C"],
  ["ArrowLeft", NORMAL, "\x1b[D"],
  ["ArrowUp", APPLICATION, "\x1bOA"],
  ["ArrowLeft", APPLICATION, "\x1bOD"],
  ["ArrowLeft", CONTROL, "\x1b[1;5D"],
  ["ArrowRight", { applicationCursor: true, control: true }, "\x1b[1;5C"]
])("%s in %o sends %j", (key, modes, bytes) => {
  expect(extraKeyBytes(key, modes)).toBe(bytes)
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
