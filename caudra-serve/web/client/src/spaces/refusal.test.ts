import { expect, test } from "bun:test"
import refusals from "./fixtures/refusals.json"
import { refusalSchema } from "./refusal"

test.each(refusals)("parses the Rust refusal %j", (refusal) => {
  expect<unknown>(refusalSchema.parse(refusal)).toEqual(refusal)
})

test("the Rust fixture holds every kind of refusal", () => {
  expect(new Set(refusals.map(({ refusal }) => refusal)).size).toBe(refusalSchema.options.length)
})
