import { describe, expect, test } from "bun:test"
import { NodeType, type addedNodeMutation, type serializedNodeWithId } from "@rrweb/types"
import { addsRegions } from "./regions"

const text = (id: number): serializedNodeWithId => ({ type: NodeType.Text, id, textContent: "7" })
const element = (
  id: number,
  tagName: string,
  childNodes: serializedNodeWithId[] = [],
  extra: Partial<serializedNodeWithId> = {}
): serializedNodeWithId =>
  ({ type: NodeType.Element, id, tagName, attributes: {}, childNodes, ...extra }) as serializedNodeWithId
const add = (node: serializedNodeWithId): addedNodeMutation => ({ parentId: 1, nextId: null, node })

describe("addsRegions", () => {
  test("a batch of text and plain elements leaves the regions alone", () => {
    expect(addsRegions([add(text(5)), add(element(6, "td", [element(7, "span", [text(8)])]))])).toBe(
      false
    )
  })

  test.each(["canvas", "iframe"])("finds a %s nested anywhere in an added subtree", (tag) => {
    const nested = element(9, "div", [element(10, "section", [text(11), element(12, tag)])])
    expect(addsRegions([add(text(5)), add(nested)])).toBe(true)
  })

  test("a shadow host counts, since a document query cannot see inside it", () => {
    expect(addsRegions([add(element(13, "my-widget", [], { isShadowHost: true }))])).toBe(true)
  })

  test("an empty batch changes nothing", () => {
    expect(addsRegions([])).toBe(false)
  })
})
