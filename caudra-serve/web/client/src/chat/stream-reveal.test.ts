import { expect, test } from "bun:test"
import type { Element, ElementContent, Root } from "hast"

import { rehypeStreamReveal } from "./stream-reveal"

const text = (value: string): ElementContent => ({ type: "text", value })
const element = (tagName: string, children: ElementContent[], className?: string[]): Element => ({
  type: "element",
  tagName,
  properties: className ? { className } : {},
  children,
})

function revealed(...children: ElementContent[]): Root {
  const tree: Root = { type: "root", children }
  rehypeStreamReveal()(tree)
  return tree
}

function textOf(node: Root | ElementContent): string {
  if (node.type === "text") return node.value
  return "children" in node ? node.children.map((child) => textOf(child as ElementContent)).join("") : ""
}

test("each word becomes a span of its own while spaces stay text, and the text reads the same", () => {
  const prose = "Ship  the\nfix "
  const tree = revealed(element("p", [text(prose), element("strong", [text("now")])]))
  const paragraph = tree.children[0] as Element

  expect(paragraph.children.map((child) => (child.type === "element" ? child.tagName : textOf(child)))).toEqual(["span", "  ", "span", "\n", "span", " ", "strong"])
  expect((paragraph.children[0] as Element).properties.dataStreamWord).toBe(true)
  expect((paragraph.children[6] as Element).children[0]).toMatchObject({ tagName: "span", children: [text("now")] })
  expect(textOf(tree)).toBe(`${prose}now`)
})

test.each([
  ["a code block", element("pre", [element("code", [text("let x = 1")])])],
  ["inline code", element("code", [text("a b")])],
  ["inline math", element("code", [text("x + y")], ["language-math", "math-inline"])],
  ["a link", element("a", [text("https://example.com/a b")])],
])("%s stays whole", (_, node) => {
  const before = structuredClone(node)
  expect(revealed(element("p", [node])).children[0]).toEqual(element("p", [before]))
})
