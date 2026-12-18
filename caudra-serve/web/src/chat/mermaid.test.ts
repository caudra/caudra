import { describe, expect, test } from "bun:test"
import { detectType, load, render } from "pele/lazy"

import { diagramNode, settledLines } from "#web/chat/mermaid"

const STYLED = 'flowchart LR\n  A[Draft] --> B[Done]\n  classDef hot fill:#ff0000\n  class A hot'
const HOT_FILL = "#ff0000"
const REMOTE_FILL = '<svg xmlns="http://www.w3.org/2000/svg"><rect style="fill:url(http://example.com/x.png)"/></svg>'

async function drawn(text: string): Promise<DocumentFragment> {
  expect(await load(detectType(text))).toBe(true)
  return diagramNode(render(text, { links: false, images: false }).svg)
}

describe("diagram SVG from Pele", () => {
  test("a classDef fill is set through the style object", async () => {
    const fragment = await drawn(STYLED)
    const filled = [...fragment.querySelectorAll<SVGElement>("*")].filter((element) => element.style.fill === HOT_FILL)
    expect(filled).not.toHaveLength(0)
    expect(fragment.querySelector("[data-pele-style]")).toBeNull()
  })

  test("a style that loads a remote resource is dropped", () => {
    const rect = diagramNode(REMOTE_FILL).querySelector<SVGElement>("rect")!
    expect(rect.style.fill).toBe("")
  })

  test("text that is no diagram has no type to load", () => {
    expect(detectType("just some words")).toBeNull()
  })
})

describe("a diagram still being written", () => {
  test.each([
    ["flowchart LR", ""],
    ["flowchart LR\n  A --> B", ""],
    ["flowchart LR\n  A --> B\n  B --> C", "flowchart LR\n  A --> B"],
    ["flowchart LR\n  A --> B\n  B --> C\n", "flowchart LR\n  A --> B\n  B --> C"],
  ])("draws only its finished lines: %p", (text, drawable) => {
    expect(settledLines(text)).toBe(drawable)
  })
})
