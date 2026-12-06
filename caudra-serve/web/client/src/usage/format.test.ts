import { expect, test } from "bun:test"

import { formatPart, fraction } from "@/usage/format"

test.each([
  [null, "—"],
  [0, "0%"],
  [0.004, "<1%"],
  [0.5, "50%"],
  [0.996, ">99%"],
  [1, "100%"],
])("a part of %p reads %p", (share, shown) => {
  expect(formatPart(share)).toBe(shown)
})

test("a part of nothing has no share", () => {
  expect(fraction(0, 0)).toBeNull()
  expect(fraction(1, 4)).toBe(0.25)
})
