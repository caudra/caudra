import { expect, test } from "bun:test"

import { lineDiff, listing, type DiffLine } from "#web/chat/diff"

const cases: [string, string, string, DiffLine[]][] = [
  ["a new file ending in a line break", "", "one\ntwo\n", [
    { kind: "added", text: "one" },
    { kind: "added", text: "two" },
  ]],
  ["an edit of files ending in line breaks", "one\ntwo\n", "one\nthree\n", [
    { kind: "same", text: "one" },
    { kind: "removed", text: "two" },
    { kind: "added", text: "three" },
  ]],
  ["a blank last line kept", "", "one\n\n", [
    { kind: "added", text: "one" },
    { kind: "added", text: "" },
  ]],
]

test.each(cases)("%s", (_name, before, after, expected) => {
  const { lines, total } = lineDiff(before, after)

  expect([...lines]).toEqual(expected)
  expect(total).toBe(expected.length)
})

test.each(cases)("the listing of %s reads the same lines lazily", (_name, before, after) => {
  const { lines, total } = listing(before, after)
  const expected: DiffLine[] = [
    ...(before === "" ? [] : before.replace(/\n$/, "").split("\n")).map((text): DiffLine => ({ kind: "removed", text })),
    ...(after === "" ? [] : after.replace(/\n$/, "").split("\n")).map((text): DiffLine => ({ kind: "added", text })),
  ]

  expect([...lines]).toEqual(expected)
  expect([...lines]).toEqual(expected)
  expect(total).toBe(expected.length)
})
