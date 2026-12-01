import { expect, jest, test } from "bun:test"

import { comparedText, MAX_TEXT_LINES, TEXT_DEADLINE_MS, TEXT_TOO_LONG, TOO_MANY_LINES } from "./text-diff"
import { textAnswer } from "./text"

const lines = (count: number) => new TextEncoder().encode(Array.from({ length: count }, (_, index) => `line ${index}`).join("\n"))

test("a side past the line limit is refused before the sides are compared", () => {
  expect(comparedText({ old: lines(1), next: lines(MAX_TEXT_LINES + 1), encoding: null })).toEqual({ encoding: "utf-8", refused: TOO_MANY_LINES })
})

test("sides within the line limit are decoded and compared", () => {
  const answer = comparedText({ old: lines(MAX_TEXT_LINES), next: lines(2), encoding: null })
  expect("structure" in answer && [answer.next, answer.structure.stat.removed > 0]).toEqual(["line 0\nline 1", true])
})

test("a comparison that runs past the deadline is refused and its worker ended", async () => {
  const ended: boolean[] = []
  const silent = { postMessage() {}, terminate: () => ended.push(true) } as unknown as Worker
  jest.useFakeTimers()
  try {
    const answer = textAnswer(silent, { old: null, next: null, encoding: null }, new AbortController().signal)
    jest.advanceTimersByTime(TEXT_DEADLINE_MS)
    expect(await answer.catch((error: Error) => error.message)).toBe(TEXT_TOO_LONG)
  } finally {
    jest.useRealTimers()
  }
  expect(ended).toEqual([true])
})
