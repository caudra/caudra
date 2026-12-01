import { expect, test } from "bun:test"

import { findMatches, highlight } from "./pdf-find"

const ITEMS = ["Caudra media", "review", "", "CAUDRA"]

function spansOf(items: string[]) {
  return items.map((item) => {
    const span = document.createElement("span")
    span.textContent = item
    return span
  })
}

test("matches ignore case and cross from one text item to the next", () => {
  expect(findMatches(ITEMS, "caudra")).toEqual([[{ item: 0, start: 0, end: 6 }], [{ item: 3, start: 0, end: 6 }]])
  expect(findMatches(ITEMS, "media review")).toEqual([
    [
      { item: 0, start: 7, end: 12 },
      { item: 1, start: 0, end: 6 }
    ]
  ])
  expect(findMatches(ITEMS, "review caudra"), "an empty item adds no space").toEqual([
    [
      { item: 1, start: 0, end: 6 },
      { item: 3, start: 0, end: 6 }
    ]
  ])
  expect(findMatches(ITEMS, "")).toEqual([])
})

test("highlighting marks every match, the selected one apart, and clearing it leaves the text as it was", () => {
  const spans = spansOf(ITEMS)
  const selected = highlight(spans, ITEMS, "caudra", 1)
  expect(spans.map((span) => span.querySelectorAll(".highlight").length)).toEqual([1, 0, 0, 1])
  expect(selected === spans[3]!.querySelector(".highlight.selected")).toBe(true)
  expect(spans[0]!.querySelector(".selected")).toBeNull()
  expect(spans.map((span) => span.textContent)).toEqual(ITEMS)

  highlight(spans, ITEMS, "media review")
  expect(spans.map((span) => span.querySelector(".highlight")?.className)).toEqual([
    "highlight appended begin",
    "highlight appended end",
    undefined,
    undefined
  ])

  expect(highlight(spans, ITEMS, "")).toBeNull()
  expect(spans.some((span) => span.querySelector(".highlight"))).toBe(false)
  expect(spans.map((span) => span.textContent)).toEqual(ITEMS)
})
