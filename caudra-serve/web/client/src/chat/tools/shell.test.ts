import { expect, test } from "bun:test"

import { byteSize } from "./output"
import { cutLine, filteredLine, REDUCTION_LABELS, reductionFacts } from "./shell"

const FILTER = { stages: ["dedupe", "trim"], unfiltered_utf8_bytes: 4000, filtered_utf8_bytes: 1000 }

test.each([
  [512, "512 bytes"],
  [1025, "2 KiB"],
  [3 * 1024 * 1024, "3.0 MiB"],
])("%d bytes read as %p", (bytes, words) => {
  expect(byteSize(bytes)).toBe(words)
})

test("a stream says it was cut only when it was, and how much of it shows", () => {
  expect(cutLine("stdout", "λ", 2048, true)).toBe("stdout cut · showing the last 2 bytes of 2 KiB")
  expect(cutLine("stdout", "λ", 2048, false)).toBeNull()
})

test("a filtered output says how much smaller it got, and the facts behind it", () => {
  expect(filteredLine(FILTER)).toBe("Filtered · 75% smaller")
  expect(filteredLine({ ...FILTER, unfiltered_utf8_bytes: 0, filtered_utf8_bytes: 0 })).toBe("Filtered · 0% smaller")
  expect(reductionFacts(FILTER).map((fact) => fact.label)).toEqual([REDUCTION_LABELS.printed, REDUCTION_LABELS.read, REDUCTION_LABELS.filters])
  expect(reductionFacts({ ...FILTER, stages: [] })).toHaveLength(2)
})
