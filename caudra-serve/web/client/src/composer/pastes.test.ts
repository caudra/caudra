import { expect, test } from "bun:test"

import type { Draft } from "@/composer/draft"
import {
  EDIT_PASTE_TITLE,
  chipAt,
  chipRanges,
  disjoint,
  editChipLabel,
  expandSelection,
  expandedText,
  foldPaste,
  foldRanges,
  linesLabel,
  pasteLabel,
  referencedPastes,
  replacePaste,
  shouldFold,
  snapCaret,
  type Paste,
  type SnapDirection
} from "@/composer/pastes"

const LOG: Paste = { id: 1, text: "one\ntwo\nthree" }
const DIFF: Paste = { id: 2, text: "-a\n+b\n c\n" }
const LOG_LABEL = "[Pasted 3 lines #1]"
const DIFF_LABEL = "[Pasted 4 lines #2]"
const BEFORE = "See "
const BETWEEN = " and "
const AFTER = " please"
const TWO_CHIPS: Draft = { text: `${BEFORE}${LOG_LABEL}${BETWEEN}${DIFF_LABEL}${AFTER}`, attachments: [], pastes: [LOG, DIFF] }
const LOG_START = BEFORE.length
const LOG_END = LOG_START + LOG_LABEL.length

test.each([
  ["150 units on one line", "a".repeat(150), false],
  ["151 units on one line", "a".repeat(151), true],
  ["75 emoji, 150 units", "😀".repeat(75), false],
  ["76 emoji, 152 units", "😀".repeat(76), true],
  ["two lines", "a\nb", false],
  ["three lines", "a\nb\nc", true],
  ["two lines and a trailing newline", "a\nb\n", true],
  ["three CRLF lines", "a\r\nb\r\nc", true],
  ["three CR lines", "a\rb\rc", true],
  ["two CRLF lines", "a\r\nb", false],
  ["whitespace across many lines", " \n\t\n \n ".repeat(60), false],
  ["empty text", "", false]
])("a paste of %s folds: %p", (_, text, folds) => {
  expect(shouldFold(text)).toBe(folds)
})

test.each([
  ["one long line", { id: 4, text: "a".repeat(200) }, "[Pasted 1 line #4]"],
  ["no text", { id: 7, text: "" }, "[Pasted 1 line #7]"],
  ["three lines", LOG, LOG_LABEL],
  ["a trailing newline", DIFF, DIFF_LABEL]
])("the label of %s is %s", (_, paste, label) => {
  expect(pasteLabel(paste)).toBe(label)
})

test.each([
  ["a label with another line count", "[Pasted 2 lines #1]"],
  ["a singular label for many lines", "[Pasted 3 line #1]"],
  ["a label naming an unknown id", "[Pasted 3 lines #9]"],
  ["a label with a padded id", "[Pasted 3 lines #01]"]
])("%s is prose", (_, label) => {
  const draft: Draft = { text: `${label} ${LOG_LABEL}`, attachments: [], pastes: [LOG] }
  expect(chipRanges(draft)).toEqual([{ start: label.length + 1, end: label.length + 1 + LOG_LABEL.length, id: LOG.id }])
  expect(expandedText(draft).text).toBe(`${label} ${LOG.text}`)
})

test("labels without pastes are prose", () => {
  expect(chipRanges({ text: LOG_LABEL, attachments: [] })).toEqual([])
})

test("several chips expand in order, each range over its own text", () => {
  const { text, ranges } = expandedText(TWO_CHIPS)
  expect(text).toBe(`${BEFORE}${LOG.text}${BETWEEN}${DIFF.text}${AFTER}`)
  expect(ranges.map(({ start, end }) => text.slice(start, end))).toEqual([LOG.text, DIFF.text])
})

test("expanded text folds back into the same text and pastes", () => {
  const { text, ranges } = expandedText(TWO_CHIPS)
  expect(foldRanges(text, ranges)).toEqual(TWO_CHIPS)
})

test.each([
  ["out of bounds", [{ start: 0, end: 99 }]],
  ["empty", [{ start: 2, end: 2 }]],
  ["negative", [{ start: -1, end: 2 }]],
  ["fractional", [{ start: 0.5, end: 2 }]],
  ["reversed", [{ start: 3, end: 1 }]]
])("a range %s stays prose", (_, ranges) => {
  expect(foldRanges("abcdef", ranges)).toEqual({ text: "abcdef", attachments: [] })
})

test("as the server reads ranges, one starting before the end of the one kept before it is dropped", () => {
  expect(foldRanges("abcdef", [{ start: 2, end: 5 }, { start: 0, end: 3 }])).toEqual({
    text: "ab[Pasted 1 line #1]f",
    attachments: [],
    pastes: [{ id: 1, text: "cde" }]
  })
})

test("a range that splits an emoji is dropped, and the ranges after it still fold", () => {
  const text = "😀abc😀de"
  expect(foldRanges(text, [{ start: 1, end: 3 }, { start: 2, end: 6 }, { start: 3, end: 5 }, { start: 7, end: 9 }])).toEqual({
    text: "😀a[Pasted 1 line #1]😀[Pasted 1 line #2]",
    attachments: [],
    pastes: [{ id: 1, text: "bc" }, { id: 2, text: "de" }]
  })
})

test("folded ranges take ids above every label the text names", () => {
  const text = `${LOG_LABEL} abc`
  expect(foldRanges(text, [{ start: text.length - 3, end: text.length }]).pastes).toEqual([{ id: 2, text: "abc" }])
})

test("a fold takes an id above every one held or named, normalising line ends", () => {
  const draft: Draft = { text: "[Pasted 9 lines #5]", attachments: [], pastes: [LOG] }
  expect(foldPaste(draft, "a\r\nb\rc")).toEqual({ pastes: [LOG, { id: 6, text: "a\nb\nc" }], label: "[Pasted 3 lines #6]" })
  expect(foldPaste({ text: "", attachments: [] }, "x").label).toBe("[Pasted 1 line #1]")
})

test.each([
  ["the largest safe integer", Number.MAX_SAFE_INTEGER, 2],
  ["one past it", Number.MAX_SAFE_INTEGER + 1, 2],
  ["far past it", 1e30, 2]
])("a typed label naming %s leaves the next fold a free safe id", (_, named, id) => {
  const draft: Draft = { text: `[Pasted 1 line #${BigInt(named)}] ${LOG_LABEL}`, attachments: [], pastes: [LOG] }
  const folded = foldPaste(draft, "x")
  expect(folded.pastes.at(-1)?.id).toBe(id)
  const twice = foldPaste({ ...draft, text: `${draft.text}${folded.label}`, pastes: folded.pastes }, "y")
  expect(twice.pastes.at(-1)?.id).toBe(id + 1)
})

test.each([
  ["one", "1 line"],
  ["", "1 line"],
  [LOG.text, "3 lines"]
])("the lines label of %j is %s, and names the chip's edit", (text, lines) => {
  expect(linesLabel(text)).toBe(lines)
  expect(editChipLabel(text)).toBe(`${EDIT_PASTE_TITLE}, ${lines}`)
})

test("a prose label keeps its meaning after the next fold", () => {
  const draft: Draft = { text: LOG_LABEL, attachments: [] }
  const { pastes, label } = foldPaste(draft, LOG.text)
  expect(chipRanges({ ...draft, text: `${draft.text}${label}`, pastes }).map((chip) => chip.id)).toEqual([2])
})

const LOG_CHIP = { start: LOG_START, end: LOG_END, id: LOG.id }

test("replacing a paste mints a new id and keeps the old paste for undo", () => {
  const edited = "one\ntwo"
  const replaced = replacePaste(TWO_CHIPS, LOG_CHIP, edited)!
  expect(replaced).toEqual({ pastes: [LOG, DIFF, { id: 3, text: edited }], label: "[Pasted 2 lines #3]" })
  const undone = { ...TWO_CHIPS, pastes: replaced.pastes }
  expect(expandedText(undone).text).toBe(expandedText(TWO_CHIPS).text)
})

test.each([
  ["an unknown id", { ...LOG_CHIP, id: 9 }],
  ["a moved range", { ...LOG_CHIP, start: LOG_START + 1, end: LOG_END + 1 }]
])("a chip with %s is not replaced", (_, chip) => {
  expect(replacePaste(TWO_CHIPS, chip, "x")).toBeNull()
})

test("orphaned pastes are not referenced", () => {
  expect(referencedPastes({ ...TWO_CHIPS, text: `${BEFORE}${DIFF_LABEL}` })).toEqual([DIFF])
})

test.each([
  [LOG_START, LOG.id],
  [LOG_START + 3, LOG.id],
  [LOG_END, undefined],
  [LOG_START - 1, undefined]
])("the chip at offset %i is %p", (offset, id) => {
  expect(chipAt(TWO_CHIPS, offset)?.id).toBe(id)
})

test.each<[number, SnapDirection, number]>([
  [LOG_START + 2, "backward", LOG_START],
  [LOG_START + 2, "forward", LOG_END],
  [LOG_START + 2, "nearest", LOG_START],
  [LOG_END - 2, "nearest", LOG_END],
  [LOG_START, "forward", LOG_START],
  [LOG_END, "backward", LOG_END],
  [1, "forward", 1]
])("offset %i snapped %s lands on %i", (offset, direction, snapped) => {
  expect(snapCaret(TWO_CHIPS, offset, direction)).toBe(snapped)
})

test.each([
  ["prose only", 0, 3, BEFORE.slice(0, 3)],
  ["a whole chip", LOG_START, LOG_END, LOG.text],
  ["part of a chip", LOG_START + 3, LOG_END + 2, `${LOG.text}${BETWEEN.slice(0, 2)}`],
  ["inside one chip", LOG_START + 1, LOG_START + 2, LOG.text],
  ["everything", 0, TWO_CHIPS.text.length, expandedText(TWO_CHIPS).text]
])("copying %s takes its expanded text", (_, start, end, copied) => {
  expect(expandSelection(TWO_CHIPS, start, end)).toBe(copied)
})

test.each([
  ["keeps ids when none is taken", { text: "", attachments: [] }, TWO_CHIPS.text, [LOG, DIFF]],
  [
    "moves only the ids taken",
    { text: LOG_LABEL, attachments: [], pastes: [LOG] },
    `${BEFORE}[Pasted 3 lines #3]${BETWEEN}${DIFF_LABEL}${AFTER}`,
    [{ ...LOG, id: 3 }, DIFF]
  ],
  [
    "moves ids only named in prose",
    { text: "[Pasted 1 line #2]", attachments: [] },
    `${BEFORE}${LOG_LABEL}${BETWEEN}[Pasted 4 lines #3]${AFTER}`,
    [LOG, { ...DIFF, id: 3 }]
  ]
])("joining after a draft that %s", (_, before, text, pastes) => {
  expect(disjoint(before, TWO_CHIPS)[1]).toEqual({ text, pastes })
})

test("joining drops the pastes only undo could bring back from the draft added", () => {
  expect(disjoint({ text: "", attachments: [] }, { ...TWO_CHIPS, text: DIFF_LABEL })[1].pastes).toEqual([DIFF])
})

test("joining before a draft whose prose names a chip's id moves the chip, and drops an undo-only paste it names", () => {
  const orphan: Paste = { id: 7, text: "gone" }
  const [kept, added] = disjoint({ ...TWO_CHIPS, pastes: [LOG, DIFF, orphan] }, { text: `${LOG_LABEL} [Pasted 1 line #7]`, attachments: [] })
  expect(kept).toEqual({ text: `${BEFORE}[Pasted 3 lines #8]${BETWEEN}${DIFF_LABEL}${AFTER}`, pastes: [{ ...LOG, id: 8 }, DIFF] })
  expect(added).toEqual({ text: `${LOG_LABEL} [Pasted 1 line #7]`, pastes: [] })
})
