import { expect, test } from "bun:test"

import { workflowArgs } from "~/chat/workflow-args"

const TEXT = "how does smol schedule blocking work"

test.each([
  ["no text", "", undefined],
  ["only spaces", "   ", undefined],
  ["plain text", ` ${TEXT} `, { query: TEXT, objective: TEXT }],
  ["a JSON object", '{"query": "smol", "breadth": 3}', { query: "smol", breadth: 3 }],
  ["JSON that is not an object", "[1, 2]", { query: "[1, 2]", objective: "[1, 2]" }],
  ["JSON null", "null", { query: "null", objective: "null" }],
])("%s", (_, text, expected) => {
  expect(workflowArgs(text)).toEqual(expected)
})
