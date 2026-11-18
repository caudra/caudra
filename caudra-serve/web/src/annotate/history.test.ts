import { expect, test } from "bun:test"

import { canRedo, canUndo, commit, redo, startHistory, undo } from "./history"
import type { Mark } from "@/annotate/marks"

const marker = (n: number): Mark => ({ kind: "marker", color: "red", size: "medium", at: { x: n, y: n }, n })

test("undo and redo step through commits, and a new commit drops what was undone", () => {
  const [one, two, three] = [[marker(1)], [marker(1), marker(2)], [marker(3)]]
  const history = commit(commit(startHistory([]), one), two)
  const back = undo(history)
  expect(back.list).toBe(one)
  expect(redo(back).list).toBe(two)
  const branched = commit(back, three)
  expect(canRedo(branched)).toBe(false)
  expect(undo(branched).list).toBe(one)
})

test("committing the same list records nothing", () => {
  const history = startHistory([marker(1)])
  expect(commit(history, history.list)).toBe(history)
})

test("undo takes off the marks the editor opened with one at a time, and redo puts them back", () => {
  const opened = startHistory([marker(1), marker(2)])
  const once = undo(opened)
  expect(once.list).toEqual([marker(1)])
  const empty = undo(once)
  expect(empty.list).toEqual([])
  expect(canUndo(empty)).toBe(false)
  expect(undo(empty)).toBe(empty)
  expect(redo(redo(empty)).list).toEqual(opened.list)
})
