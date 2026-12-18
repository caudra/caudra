import { expect, test } from "@jest/globals"

import { stackPins, type FoldSpan } from "~/chat/pinned-fold"

const OUTER: FoldSpan = { top: 0, bottom: 40, end: 1000, height: 44 }
const INNER: FoldSpan = { top: 100, bottom: 140, end: 500, height: 40 }
const DEEPEST: FoldSpan = { top: 200, bottom: 240, end: 400, height: 40 }
const ENDING: FoldSpan = { top: 0, bottom: 40, end: 130, height: 40 }
const AFTER_ENDING: FoldSpan = { top: 132, bottom: 138, end: 400, height: 40 }

test.each([
  { name: "nothing pins while every header is in sight", spans: [OUTER, INNER], line: 30, pins: [] },
  { name: "an inner header still in sight below the outer bar stays unpinned", spans: [OUTER, INNER], line: 50, pins: [{ index: 0, shift: 0 }] },
  { name: "an inner header hidden under the outer bar pins below it", spans: [OUTER, INNER], line: 120, pins: [{ index: 0, shift: 0 }, { index: 1, shift: 0 }] },
  { name: "headers pin outermost first whatever order they registered in", spans: [DEEPEST, OUTER, INNER], line: 200, pins: [{ index: 1, shift: 0 }, { index: 2, shift: 0 }, { index: 0, shift: 0 }] },
  { name: "the end of an inner fold pushes its bar up", spans: [OUTER, INNER], line: 430, pins: [{ index: 0, shift: 0 }, { index: 1, shift: -14 }] },
  { name: "an inner fold leaves once its end passes its line", spans: [OUTER, INNER], line: 460, pins: [{ index: 0, shift: 0 }] },
  { name: "a fold after one being pushed out never stacks under it", spans: [ENDING, AFTER_ENDING], line: 100, pins: [{ index: 0, shift: -10 }] },
])("$name", ({ spans, line, pins }) => {
  expect(stackPins(spans, line)).toEqual(pins)
})
