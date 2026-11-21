import { expect, test } from "bun:test"

import type { DeferredOutput, OutputPage } from "@/acp/structured"

import { checkPage, OUTPUT_CHANGED, PAGE_INCOMPLETE, previewCaption, readablePreview } from "./deferred-output"

const DEFERRED: DeferredOutput = { deferred: true, bytes: 4, handle: "output" }
const PAGE: OutputPage = { handle: "output", bytes: 4, offset: 0, nextOffset: 2, text: "λ" }

test("a first page previews its string values as text, never as JSON", () => {
  expect(readablePreview('{"Plain":{"text":"done"},"x":"')).toBe("done")
})

test("a preview says how much of how large an output it shows", () => {
  expect(previewCaption(4096, 3 * 1024 * 1024)).toBe("Preview · the first 4,096 characters of 3.0 MiB")
})

test.each<[string, OutputPage, number, string | null]>([
  ["the next whole page", PAGE, 0, null],
  ["the last page", { ...PAGE, offset: 2, nextOffset: null, text: "ab" }, 2, null],
  ["another call's output", { ...PAGE, handle: "other" }, 0, OUTPUT_CHANGED],
  ["a page from elsewhere", PAGE, 1, OUTPUT_CHANGED],
  ["a page that goes back", { ...PAGE, offset: 2, nextOffset: 2 }, 2, OUTPUT_CHANGED],
  ["a page shorter than it says", { ...PAGE, text: "a" }, 0, PAGE_INCOMPLETE],
])("%s is %p", (_, page, start, problem) => {
  const checked = () => checkPage(page, DEFERRED, start)
  if (problem === null) expect(checked).not.toThrow()
  else expect(checked).toThrow(problem)
})
