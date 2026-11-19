import { expect, test } from "bun:test"

import type { Draft } from "@/composer/draft"
import { chipRanges, expandedText, pasteLabel } from "@/composer/pastes"
import { chipDeletion, foldedChange, insertion, linesLabel, replaceChip, savePaste } from "./paste-edits"

const PASTE = "one\ntwo\nthree"
const EDITED = "four\nfive\nsix\nseven"
const LABEL = pasteLabel({ id: 1, text: PASTE })
const EMOJI = "😀"
const NEAR_EMOJI = "😃"

function folded(text: string): Draft {
  return { text: `see ${LABEL} now`, attachments: [], pastes: [{ id: 1, text }] }
}

test.each([
  { name: "typing at the caret", before: "ab", after: "aXb", selection: { start: 1, end: 1 }, expected: { start: 1, end: 1, text: "X" } },
  { name: "replacing the selection", before: "abcd", after: "aXd", selection: { start: 1, end: 3 }, expected: { start: 1, end: 3, text: "X" } },
  { name: "a stale selection falls back to the diff", before: "abc", after: "abXc", selection: { start: 0, end: 0 }, expected: { start: 2, end: 2, text: "X" } },
  { name: "no selection reads the diff", before: "abc", after: "aXYc", selection: undefined, expected: { start: 1, end: 2, text: "XY" } },
  { name: "the diff never splits a surrogate pair", before: EMOJI, after: NEAR_EMOJI + EMOJI, selection: undefined, expected: { start: 0, end: 0, text: NEAR_EMOJI } },
])("insertion reads $name", ({ before, after, selection, expected }) => {
  expect(insertion(before, after, selection)).toEqual(expected)
})

test("a multi-line insertion at the caret folds into a chip after which the caret lands", () => {
  const draft: Draft = { text: "see  now", attachments: [] }
  const change = foldedChange(draft, `see ${PASTE} now`, { start: 4, end: 4 })!
  expect(change.draft).toEqual({ text: `see ${LABEL} now`, attachments: [], pastes: [{ id: 1, text: PASTE }] })
  expect(change.caret).toBe(4 + LABEL.length)
  expect(expandedText(change.draft).text).toBe(`see ${PASTE} now`)
})

test.each(["see X now", "see one\ntwo now", "see \n\n\n now"])("an insertion that does not fold leaves the change alone (%j)", (after) => {
  expect(foldedChange({ text: "see  now", attachments: [] }, after, { start: 4, end: 4 })).toBeNull()
})

test("a paste beside a chip takes a new id and keeps the chip", () => {
  const change = foldedChange(folded(PASTE), `see ${LABEL}${EDITED} now`, { start: 4 + LABEL.length, end: 4 + LABEL.length })!
  expect(chipRanges(change.draft).map((chip) => chip.id)).toEqual([1, 2])
})

test.each([
  { name: "Backspace at the end of a label", after: `see ${LABEL.slice(0, -1)} now`, selection: { start: 4 + LABEL.length - 1, end: 4 + LABEL.length }, text: "see  now", caret: 4 },
  { name: "a selection across a label", after: "seow", selection: { start: 2, end: 4 + LABEL.length + 2 }, text: "seow", caret: 2 },
])("$name deletes the whole chip", ({ after, selection, text, caret }) => {
  expect(chipDeletion(folded(PASTE), after, selection)).toEqual({ draft: { ...folded(PASTE), text }, caret })
})

test.each([
  { name: "a deletion beside a chip", after: `see ${LABEL} no`, selection: { start: 4 + LABEL.length + 3, end: 4 + LABEL.length + 4 } },
  { name: "an insertion into a label", after: `see ${LABEL.replace("#", "# ")} now`, selection: undefined },
])("$name leaves the change alone", ({ after, selection }) => {
  expect(chipDeletion(folded(PASTE), after, selection)).toBeNull()
})

test("saving a chip swaps its label for a new paste's and keeps the old one for undo", () => {
  const saved = savePaste(folded(PASTE), 1, EDITED)!
  expect(saved.text).toBe(`see ${pasteLabel({ id: 2, text: EDITED })} now`)
  expect(saved.pastes).toEqual([{ id: 1, text: PASTE }, { id: 2, text: EDITED }])
  expect(expandedText(saved).text).toBe(`see ${EDITED} now`)
})

test("replacing a chip puts text in place of its label", () => {
  expect(replaceChip(folded(PASTE), 1, PASTE)!.text).toBe(`see ${PASTE} now`)
  expect(replaceChip(folded(PASTE), 1, "")!.text).toBe("see  now")
})

test("a chip the draft no longer holds is neither saved nor replaced", () => {
  const broken = { ...folded(PASTE), text: "see [Pasted 3 lines #1 now" }
  expect(savePaste(broken, 1, EDITED)).toBeNull()
  expect(replaceChip(broken, 1, "")).toBeNull()
})

test.each([
  ["one", "1 line"],
  [PASTE, "3 lines"],
])("linesLabel counts %j as %s", (text, expected) => {
  expect(linesLabel(text)).toBe(expected)
})
