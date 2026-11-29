import { expect, test } from "bun:test"

import { fontFamilyOf, visitCodePoints } from "./fonts"

const A = 0x61
const B = 0x62
const C = 0x63
const D = 0x64
const MIDDLE = 0x4e2d
const GRINNING = 0x1f600

test.each([
  ["each character the served fonts hold", "abc", 5, [[A, true], [B, true], [C, true]]],
  ["each character they do not hold", "a中b中", 5, [[A, true], [MIDDLE, false], [B, true], [MIDDLE, false]]],
  ["a character past the basic plane once", "a😀b", 5, [[A, true], [GRINNING, false], [B, true]]],
  ["no line break, which draws nothing", "a\r\nb\nc\rd", 5, [[A, true], [B, true], [C, true], [D, true]]],
  ["every character of a family the web UI does not serve", "ab", 2, [[A, false], [B, false]]],
  ["every character of a text without a family", "ab", null, [[A, false], [B, false]]],
])("a text visits %s", (_, text, family, visited) => {
  const seen: [number, boolean][] = []
  visitCodePoints(text, family, (code, served) => seen.push([code, served]))
  expect(seen).toEqual(visited as [number, boolean][])
})

test.each([
  ["its own family", { fontFamily: 7 }, 7],
  ["null when it names none", {}, null],
  ["null when its family is null", { fontFamily: null }, null],
  ["the family its legacy font names", { font: "20px Cascadia", fontFamily: 7 }, 3],
  ["Excalifont when its legacy font names no family", { font: "20px Lilita One", fontFamily: 7 }, 5],
])("a text draws in %s", (_, element, family) => {
  expect(fontFamilyOf(element)).toBe(family)
})
