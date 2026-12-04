import { expect, test } from "bun:test"

import { deckFile, handoutNotes, MAX_NOTES, MAX_PAGES, printPages, STEP_MARKER, type PrintOptions } from "./drawing-print"
import { NO_SLIDES, NOT_A_DRAWING, NOTES_CUT, noSuchSlide, tooManyPages } from "./drawing-words"

const SIDE = 100
const OPTIONS: PrintOptions = { steps: false, theme: "light", notes: "none", format: "pdf" }
const NOTES = `Open with the goal.${STEP_MARKER}Then the plan.${STEP_MARKER}  `

const frame = (id: string, name: string | null, x: number, slide: Record<string, unknown> = {}) => ({ id, type: "frame", name, x, y: 0, width: SIDE, height: SIDE / 2, customData: { slide } })
const shape = (id: string, frameId: string, x: number, step?: number) => ({ id, type: "rectangle", frameId, x, y: 0, width: 10, height: 10, ...(step !== undefined && { customData: { slide: { step } } }) })
/** Three slides shown, the second with two steps, and one hidden between them. */
const DECK = {
  elements: [
    frame("a", "1 Goal", 0, { notes: NOTES }),
    frame("b", "2 Plan", 200),
    shape("b1", "b", 210, 1),
    shape("b2", "b", 230, 2),
    frame("h", "3 Backup", 400, { hidden: true }),
    frame("c", null, 600),
  ],
}

const summary = (options: Partial<PrintOptions>) => printPages(DECK, { ...OPTIONS, ...options }).map(({ id, title, step, heading, notes }) => ({ id, title, step, heading, notes }))

test("a print holds each shown slide once, at its last step, in Present's order", () => {
  expect(summary({})).toEqual([
    { id: "slide-1-0", title: "1 Goal", step: null, heading: true, notes: null },
    { id: "slide-2-2", title: "2 Plan", step: 2, heading: true, notes: null },
    { id: "slide-3-0", title: "Slide 3", step: null, heading: true, notes: null },
  ])
})

test("a print with steps holds every step, and only a slide's first page heads it", () => {
  expect(summary({ steps: true, slides: [2] })).toEqual([
    { id: "slide-2-0", title: "2 Plan", step: 0, heading: true, notes: null },
    { id: "slide-2-1", title: "2 Plan", step: 1, heading: false, notes: null },
    { id: "slide-2-2", title: "2 Plan", step: 2, heading: false, notes: null },
  ])
})

test("a print of one step stops at the slide's last", () => {
  expect(summary({ slides: [2], step: 1 }).map(({ step }) => step)).toEqual([1])
  expect(summary({ slides: [2], step: 9 }).map(({ step }) => step)).toEqual([2])
})

test("a handout puts the notes on the last page of their slide", () => {
  expect(summary({ notes: "handout", slides: [1] })[0]!.notes).toBe("Open with the goal.\n\nThen the plan.")
})

test("pages take their slide's size", () => {
  expect(printPages(DECK, OPTIONS).map(({ width, height }) => [width, height])).toEqual([
    [SIDE, SIDE / 2],
    [SIDE, SIDE / 2],
    [SIDE, SIDE / 2],
  ])
})

test.each([
  [[0], noSuchSlide(0, 3)],
  [[4], noSuchSlide(4, 3)],
  [[1.5], noSuchSlide(1.5, 3)],
])("a print refuses slide %p", (slides, message) => {
  expect(() => printPages(DECK, { ...OPTIONS, slides })).toThrow(message)
})

test.each([
  [MAX_PAGES, true],
  [MAX_PAGES + 1, false],
])("a print of %p slides holds them: %p", (count, holds) => {
  const deck = { elements: Array.from({ length: count }, (_, index) => frame(`f${index}`, `${index + 1}`, index * 200)) }
  const print = () => printPages(deck, OPTIONS)
  if (holds) expect(print()).toHaveLength(count)
  else expect(print).toThrow(tooManyPages(MAX_PAGES))
})

test("a print of a drawing without slides says so", () => {
  expect(() => printPages({ elements: [shape("a", "none", 0)] }, OPTIONS)).toThrow(NO_SLIDES)
})

test("a handout cuts notes past the most it prints", () => {
  const notes = handoutNotes("a".repeat(MAX_NOTES + 1))!
  expect(notes).toBe(`${"a".repeat(MAX_NOTES)}${NOTES_CUT}`)
})

test.each([
  [null, null],
  ["", null],
  [`${STEP_MARKER}  ${STEP_MARKER}`, null],
  ["Say hello.", "Say hello."],
  [`One.${STEP_MARKER}\nTwo.`, "One.\n\nTwo."],
])("handout notes of %p", (notes, expected) => {
  expect(handoutNotes(notes)).toBe(expected)
})

test.each(["not json", "[]", '{"elements":{}}', "null"])("%p is no deck", (text) => {
  expect(() => deckFile(text)).toThrow(NOT_A_DRAWING)
})
