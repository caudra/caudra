import { describe, expect, test } from "bun:test"

import { fenceClosed, markdownBlocks, markdownTail } from "@/chat/markdown-blocks"

const BUDGET = 400
const STEP = BUDGET / 4
const FENCE = "```ts"
const DEFINITION = "[ref]: https://example.com"
const CITING = "See [the docs][ref]."

function paragraphs(count: number): string {
  return Array.from({ length: count }, (_, at) => `Paragraph ${at} weighs one more part of the plan.`).join("\n\n")
}

function lines(count: number, mark = ""): string {
  return Array.from({ length: count }, (_, at) => `${mark}line ${at} of the block`).join("\n")
}

describe("markdownTail", () => {
  test("text within the budget is kept whole", () => {
    const text = paragraphs(2)
    expect(markdownTail(text, BUDGET)).toBe(text)
  })

  test("keeps the newest whole blocks within the budget", () => {
    const text = paragraphs(40)
    const tail = markdownTail(text, BUDGET)
    expect(tail.length).toBeLessThanOrEqual(BUDGET)
    expect(text.endsWith(tail)).toBe(true)
    expect(markdownBlocks(text).slice(-markdownBlocks(tail).length)).toEqual(markdownBlocks(tail))
  })

  test("a fence longer than the budget opens again where its kept lines start", () => {
    const text = `${paragraphs(1)}\n\n${FENCE}\n${lines(40)}`
    const tail = markdownTail(text, BUDGET)
    const [opener, ...kept] = tail.split("\n")
    expect(opener).toBe(FENCE)
    expect(kept[0]).toStartWith("line ")
    expect(text.endsWith(kept.join("\n"))).toBe(true)
    expect(tail.length).toBeLessThanOrEqual(BUDGET + FENCE.length + 1)
  })

  test("a fence the cut does not cross stays as it was", () => {
    const text = `${FENCE}\n${lines(3)}\n\`\`\`\n\n${paragraphs(40)}`
    expect(markdownTail(text, BUDGET)).not.toContain(FENCE)
  })

  test("one line longer than the budget is cut within the budget", () => {
    const text = "word ".repeat(BUDGET)
    const tail = markdownTail(text, BUDGET)
    expect(tail.length).toBeLessThanOrEqual(BUDGET)
    expect(text.endsWith(tail)).toBe(true)
  })

  test("a list longer than the budget is cut at the start of an item", () => {
    const tail = markdownTail(lines(60, "- "), BUDGET)
    expect(tail).toStartWith("- line ")
    expect(tail.length).toBeLessThanOrEqual(BUDGET)
  })

  test("link definitions the cut drops come along", () => {
    const text = `${DEFINITION}\n\n${paragraphs(40)}\n\n${CITING}`
    const tail = markdownTail(text, BUDGET)
    expect(tail).toStartWith(`${DEFINITION}\n\n`)
    expect(tail).toEndWith(CITING)
  })

  test("its start moves in steps, so the blocks before the last keep their text between them", () => {
    const text = paragraphs(60)
    const starts = new Set<number>()
    let previous: string[] = []
    let moves = 0
    for (let end = BUDGET; end <= text.length; end++) {
      const tail = markdownTail(text.slice(0, end), BUDGET)
      expect(tail.length).toBeLessThanOrEqual(BUDGET)
      starts.add(end - tail.length)
      const settled = markdownBlocks(tail).slice(0, -1)
      if (settled.some((block, at) => previous[at] !== undefined && previous[at] !== block)) moves++
      previous = settled
    }
    const steps = Math.ceil((text.length - BUDGET) / STEP)
    expect(starts.size).toBeLessThanOrEqual(steps + 1)
    expect(moves).toBeLessThanOrEqual(steps)
  })
})

describe("fenceClosed", () => {
  test.each([
    ["```mermaid", false],
    ["```mermaid\nflowchart LR\n  A --> B", false],
    ["```mermaid\nflowchart LR\n  A --> B\n``", false],
    ["````mermaid\nflowchart LR\n```", false],
    ["```mermaid\nflowchart LR\n  A --> B\n```", true],
    ["~~~mermaid\nflowchart LR\n~~~~", true],
  ])("%s closed: %p", (source, closed) => {
    expect(fenceClosed(source)).toBe(closed)
  })
})
