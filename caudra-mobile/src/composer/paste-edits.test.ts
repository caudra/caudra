import { expect, test } from "bun:test"

import type { Draft } from "@/composer/draft"
import { chipRanges, expandedText, pasteLabel } from "@/composer/pastes"
import { holdsChip, insertion, linesLabel, previewLine, replaceChip, savePaste, textChange } from "./paste-edits"

const PASTE = "one\ntwo\nthree"
const EDITED = "four\nfive\nsix\nseven"
const LABEL = pasteLabel({ id: 1, text: PASTE })
const CHIP = { start: 4, end: 4 + LABEL.length, id: 1 }
const EMOJI = "😀"
const NEAR_EMOJI = "😃"
const DICTATED = "a long dictated sentence that goes on ".repeat(5)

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

test("a three-line insertion at the caret folds into a chip after which the caret lands", () => {
  const change = textChange({ text: "see  now", attachments: [] }, `see ${PASTE} now`, { start: 4, end: 4 }, "")
  expect(change.draft).toEqual({ text: `see ${LABEL} now`, attachments: [], pastes: [{ id: 1, text: PASTE }] })
  expect(change.caret).toBe(4 + LABEL.length)
  expect(expandedText(change.draft).text).toBe(`see ${PASTE} now`)
})

test.each(["see X now", "see one\ntwo now", "see \n\n\n now", `see ${DICTATED} now`])("an insertion that does not fold is kept as typed (%j)", (after) => {
  expect(textChange({ text: "see  now", attachments: [] }, after, { start: 4, end: 4 }, "")).toEqual({ draft: { text: after, attachments: [] }, caret: null, lost: "" })
})

test("an undo that brings back the lines the previous change removed stays text", () => {
  const before: Draft = { text: `see ${PASTE} now`, attachments: [] }
  const cut = textChange(before, "see  now", { start: 4, end: 4 + PASTE.length }, "")
  expect(cut.lost).toBe(PASTE)
  const undone = textChange(cut.draft, before.text, { start: 4, end: 4 }, cut.lost)
  expect(undone).toEqual({ draft: before, caret: null, lost: "" })
})

test("a paste beside a chip takes a new id and keeps the chip", () => {
  const change = textChange(folded(PASTE), `see ${LABEL}${EDITED} now`, { start: CHIP.end, end: CHIP.end }, "")
  expect(chipRanges(change.draft).map((chip) => chip.id)).toEqual([1, 2])
})

test.each([
  { name: "Backspace at the end of a label", after: `see ${LABEL.slice(0, -1)} now`, selection: { start: CHIP.end - 1, end: CHIP.end }, text: "see  now", caret: 4 },
  { name: "a selection across a label", after: "seow", selection: { start: 2, end: CHIP.end + 2 }, text: "seow", caret: 2 },
])("$name deletes the whole chip", ({ after, selection, text, caret }) => {
  expect(textChange(folded(PASTE), after, selection, "")).toMatchObject({ draft: { ...folded(PASTE), text }, caret })
})

test.each([
  { name: "a deletion beside a chip", after: `see ${LABEL} no`, selection: { start: CHIP.end + 3, end: CHIP.end + 4 } },
  { name: "an insertion into a label", after: `see ${LABEL.replace("#", "# ")} now`, selection: undefined },
])("$name is kept as typed", ({ after, selection }) => {
  expect(textChange(folded(PASTE), after, selection, "")).toMatchObject({ draft: { ...folded(PASTE), text: after }, caret: null })
})

test("saving a chip swaps its label for a new paste's and keeps the old one for undo", () => {
  const saved = savePaste(folded(PASTE), CHIP, EDITED)!
  expect(saved.text).toBe(`see ${pasteLabel({ id: 2, text: EDITED })} now`)
  expect(saved.pastes).toEqual([{ id: 1, text: PASTE }, { id: 2, text: EDITED }])
  expect(expandedText(saved).text).toBe(`see ${EDITED} now`)
})

test("replacing a chip puts text in place of its label", () => {
  expect(replaceChip(folded(PASTE), CHIP, PASTE)!.text).toBe(`see ${PASTE} now`)
  expect(replaceChip(folded(PASTE), CHIP, "")!.text).toBe("see  now")
})

test("of two identical labels, only the targeted one changes", () => {
  const twice = { ...folded(PASTE), text: `${LABEL} and ${LABEL}` }
  const second = { start: LABEL.length + 5, end: 2 * LABEL.length + 5, id: 1 }
  expect(replaceChip(twice, second, "")!.text).toBe(`${LABEL} and `)
})

test("a chip that moved or broke is neither saved nor replaced", () => {
  const moved = { ...folded(PASTE), text: `see more ${LABEL} now` }
  const broken = { ...folded(PASTE), text: "see [Pasted 3 lines #1 now" }
  for (const draft of [moved, broken]) {
    expect(holdsChip(draft, CHIP)).toBe(false)
    expect(savePaste(draft, CHIP, EDITED)).toBeNull()
    expect(replaceChip(draft, CHIP, "")).toBeNull()
  }
})

test.each([
  ["one", "1 line"],
  [PASTE, "3 lines"],
])("linesLabel counts %j as %s", (text, expected) => {
  expect(linesLabel(text)).toBe(expected)
})

test.each([
  { text: "\n  first  \nsecond", expected: "first" },
  { text: "x".repeat(79) + EMOJI, expected: "x".repeat(79) },
  { text: "x".repeat(100), expected: "x".repeat(80) },
])("previewLine shows the first line that is not blank, cut short ($expected)", ({ text, expected }) => {
  expect(previewLine(text)).toBe(expected)
})
