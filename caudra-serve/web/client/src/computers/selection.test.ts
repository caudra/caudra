import { expect, test } from "bun:test"

import { chooseAll, chosenKey, chosenOf, NO_SELECTION, prune, range, selectionSummary, toggle, type MachineSelection } from "@/computers/selection"
import { SELF_NODE, type NodeId } from "@/lib/node"

const WEB: NodeId = "nod_web2" as NodeId
const HUB = [chosenKey({ node: SELF_NODE, id: "a" }), chosenKey({ node: SELF_NODE, id: "b" }), chosenKey({ node: SELF_NODE, id: "c" }), chosenKey({ node: SELF_NODE, id: "d" })]
const OTHER = [chosenKey({ node: WEB, id: "a" }), chosenKey({ node: WEB, id: "e" })]

function keys(selection: MachineSelection): string[] {
  return [...selection.keys].sort()
}

test("a key names the machine and the id, and reads back as both", () => {
  expect(chosenOf(chosenKey({ node: WEB, id: "cmp_1" }))).toEqual({ node: WEB, id: "cmp_1" })
  expect(chosenKey({ node: SELF_NODE, id: "a" })).not.toBe(chosenKey({ node: WEB, id: "a" }))
})

test("a toggle chooses a row, a second leaves it, and each becomes where a range starts", () => {
  const once = toggle(NO_SELECTION, HUB[1]!)
  expect(keys(once)).toEqual([HUB[1]!])
  expect(once.anchor).toBe(HUB[1]!)
  expect(keys(toggle(once, HUB[1]!))).toEqual([])
})

test("a range adds every row between the anchor and the row in either direction, keeping the rest", () => {
  const anchored = toggle(toggle(NO_SELECTION, OTHER[0]!), HUB[3]!)
  expect(keys(range(anchored, HUB, HUB[1]!))).toEqual([...OTHER.slice(0, 1), ...HUB.slice(1, 4)].sort())
  expect(range(anchored, HUB, HUB[1]!).anchor).toBe(HUB[3]!)
})

test("a range from another machine's row toggles the row alone, as the anchor is not in its list", () => {
  const anchored = toggle(NO_SELECTION, OTHER[1]!)
  expect(keys(range(anchored, HUB, HUB[2]!))).toEqual([HUB[2]!, OTHER[1]!].sort())
})

test("choosing all of one machine's list keeps what other machines chose, and leaving them all drops only its rows", () => {
  const other = toggle(NO_SELECTION, OTHER[0]!)
  const all = chooseAll(other, HUB, true)
  expect(keys(all)).toEqual([...HUB, OTHER[0]!].sort())
  expect(keys(chooseAll(all, HUB, false))).toEqual([OTHER[0]!])
})

test("pruning drops rows no list shows and an anchor that went, and answers the same selection when nothing went", () => {
  const chosen = toggle(toggle(NO_SELECTION, HUB[0]!), OTHER[1]!)
  expect(prune(chosen, new Set([...HUB, ...OTHER]))).toBe(chosen)
  const pruned = prune(chosen, new Set(HUB))
  expect(keys(pruned)).toEqual([HUB[0]!])
  expect(pruned.anchor).toBeNull()
})

test.each([
  [[{ node: SELF_NODE }], "computer", "1 selected"],
  [[{ node: SELF_NODE }, { node: SELF_NODE }], "computer", "2 selected"],
  [[{ node: SELF_NODE }, { node: WEB }, { node: WEB }], "computer", "3 computers on 2 machines"],
  [[{ node: SELF_NODE }, { node: WEB }], "template", "2 templates on 2 machines"],
] as const)("the bar counts %p %s as %p", (chosen, noun, summary) => {
  expect(selectionSummary(chosen, noun)).toBe(summary)
})
