import { expect, test } from "bun:test"

import { NO_SELECTION, pick, pickOf, type Pick, type Selection } from "./selection"

const KEYS = ["a", "b", "c", "d", "e"]
const listed = (selection: Selection) => KEYS.filter(key => selection.paths.has(key))
const selected = (paths: string[], anchor: string | null): Selection => ({ paths: new Set(paths), anchor })

test.each<[string, Selection, string, Pick, string[], string | null]>([
  ["a plain pick keeps only the row", selected(["a", "c"], "a"), "d", "only", ["d"], "d"],
  ["a toggle adds a row", selected(["a"], "a"), "c", "toggle", ["a", "c"], "c"],
  ["a toggle drops a picked row", selected(["a", "c"], "a"), "c", "toggle", ["a"], "c"],
  ["a range runs down from the anchor", selected(["b"], "b"), "d", "range", ["b", "c", "d"], "b"],
  ["a range runs up from the anchor", selected(["d"], "d"), "b", "range", ["b", "c", "d"], "d"],
  ["a range replaces what was picked outside it", selected(["a", "e"], "c"), "d", "range", ["c", "d"], "c"],
  ["an added range keeps what was picked", selected(["a", "c"], "c"), "e", "add", ["a", "c", "d", "e"], "c"],
  ["a range with no anchor picks the row and anchors there", NO_SELECTION, "c", "range", ["c"], "c"],
  ["a range whose anchor was hidden starts again at the row", selected(["gone"], "gone"), "b", "range", ["b"], "b"],
])("%s", (_, before, path, how, paths, anchor) => {
  const after = pick(before, KEYS, path, how)
  expect(listed(after)).toEqual(paths)
  expect(after.anchor).toBe(anchor)
})

test("a pick of a row no longer listed leaves a range as it was", () => {
  const before = selected(["a"], "a")
  expect(pick(before, KEYS, "gone", "range")).toBe(before)
})

test.each<[string, { shiftKey: boolean; ctrlKey: boolean; metaKey: boolean }, Pick]>([
  ["no modifier", { shiftKey: false, ctrlKey: false, metaKey: false }, "only"],
  ["Ctrl", { shiftKey: false, ctrlKey: true, metaKey: false }, "toggle"],
  ["Command", { shiftKey: false, ctrlKey: false, metaKey: true }, "toggle"],
  ["Shift", { shiftKey: true, ctrlKey: false, metaKey: false }, "range"],
  ["Ctrl+Shift", { shiftKey: true, ctrlKey: true, metaKey: false }, "add"],
])("%s makes the pick %p", (_, keys, how) => {
  expect(pickOf(keys)).toBe(how)
})
