import { expect, test } from "bun:test"

import { slugger } from "./heading-ids"

test.each([
  ["Install", "install"],
  ["Getting Started", "getting-started"],
  ["What's new in v2.0?", "whats-new-in-v20"],
  ["snake_case and kebab-case", "snake_case-and-kebab-case"],
  ["  Padded  ", "--padded--"],
  ["Ünïcödé Straße", "ünïcödé-straße"],
  ["C++ & Rust!", "c--rust"],
  ["`code` *em*", "code-em"],
])("the heading %p gets the anchor %p", (text, slug) => {
  expect(slugger()(text)).toBe(slug)
})

test("repeated headings are numbered after the first, skipping a number another heading took", () => {
  const slug = slugger()

  expect(["Usage", "Usage", "Usage-1", "Usage"].map(slug)).toEqual(["usage", "usage-1", "usage-1-1", "usage-2"])
})
