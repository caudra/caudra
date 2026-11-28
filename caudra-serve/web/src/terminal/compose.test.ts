import { expect, test } from "bun:test"

import { composedSteps, type ComposedStep } from "#web/terminal/compose"

const LINE = "git status"
const LINES = "first line\nsecond line"
const ENTER: ComposedStep = { type: "\r" }

test.each<[string, string, boolean, ComposedStep[]]>([
  ["one line inserts as typed", LINE, false, [{ type: LINE }]],
  ["one line sends as typed, then Enter", LINE, true, [{ type: LINE }, ENTER]],
  ["lines insert as one paste", LINES, false, [{ paste: LINES }]],
  ["lines send as one paste, then Enter", LINES, true, [{ paste: LINES }, ENTER]],
  ["a carriage return alone counts as a line break", "a\rb", false, [{ paste: "a\rb" }]],
  ["nothing inserts nothing", "", false, []],
  ["nothing sends Enter", "", true, [ENTER]],
])("%s", (_, text, enter, steps) => {
  expect(composedSteps(text, enter)).toEqual(steps)
})
