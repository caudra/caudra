import { expect, test } from "bun:test"

import { badgeRefs, relativeTime } from "./format"

const NOW_MS = 1_700_000_000_000
const NOW = NOW_MS / 1000

test.each<[number, string]>([
  [0, "now"],
  [90, "1 minute ago"],
  [3 * 3600, "3 hours ago"],
  [2 * 24 * 3600, "2 days ago"],
  [400 * 24 * 3600, "last year"],
])("%p seconds ago reads %p", (elapsed, expected) => {
  expect(relativeTime(NOW - elapsed, NOW_MS)).toBe(expected)
})

test("a detached HEAD takes no badge, and the first other ref does", () => {
  const branch = { kind: "branch" as const, name: "topic" }
  const tag = { kind: "tag" as const, name: "v1" }
  expect(badgeRefs([{ kind: "head", name: "HEAD" }, branch, tag])).toEqual({ shown: branch, hidden: [tag] })
  expect(badgeRefs([])).toEqual({ shown: null, hidden: [] })
})
