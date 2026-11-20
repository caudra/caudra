import { expect, test } from "bun:test"

import { extraKeyBytes, withAlt, withControl, type ExtraKey } from "#web/terminal/extra-keys"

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
