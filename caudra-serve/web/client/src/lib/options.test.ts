import { expect, test } from "bun:test"

import { matchingOptions } from "@/lib/options"

const option = (value: string, label = value) => ({ value, label })
const GROUPS = [{ options: [option("embed-large"), option("embed-small")] }, { label: "Other models", options: [option("x/chat", "Chat")] }]

test.each([
  ["", ["embed-large", "embed-small", "x/chat"]],
  ["LARGE embed", ["embed-large"]],
  ["x/", ["x/chat"]],
  ["other", ["x/chat"]],
  ["missing", []],
])("%p matches options by label, value, and heading", (query, values) => {
  const matching = matchingOptions(GROUPS, query)

  expect(matching.flatMap(({ options }) => options.map(({ value }) => value))).toEqual(values)
  expect(matching.every(({ options }) => options.length > 0)).toBe(true)
})
