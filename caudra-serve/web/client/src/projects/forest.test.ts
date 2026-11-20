import { expect, test } from "bun:test"

import type { Project, Worktree } from "@/projects/api"
import { subtree, worktreeForest, worktreeOutline, type WorktreeNode } from "@/projects/forest"

const MAIN = "/work/app"
const ELSEWHERE = "/work/notes"

const linked = (id: string, madeIn?: string, worksIn = madeIn): Worktree => ({
  id,
  root: `/work/app.worktrees/${id}`,
  branch: id,
  main: false,
  sessions: [],
  origin: madeIn === undefined ? null : { session: `s-${id}`, title: id, cwd: worksIn ?? madeIn, added_in: madeIn },
})
const inside = (id: string) => `/work/app.worktrees/${id}/src`
const project = (...worktrees: Worktree[]): Project => ({
  id: "app",
  root: MAIN,
  name: "app",
  worktrees: [{ id: "app", root: MAIN, branch: "main", main: true, sessions: [] }, ...worktrees],
  sessions: [],
})

type Shape = [string, number, Shape[]]
const shape = (node: WorktreeNode): Shape => [node.worktree.id, node.depth, node.children.map(shape)]

test.each<[string, Worktree[], Shape[]]>([
  ["made by nobody known", [linked("a"), linked("b")], [["a", 0, []], ["b", 0, []]]],
  ["made from the main checkout", [linked("a", `${MAIN}/src`)], [["a", 0, []]]],
  ["made outside the project", [linked("a", ELSEWHERE)], [["a", 0, []]]],
  [
    "made from another linked worktree",
    [linked("a"), linked("b", inside("a")), linked("c", inside("b")), linked("d", inside("a"))],
    [["a", 0, [["b", 1, [["c", 2, []]]], ["d", 1, []]]]],
  ],
  ["made in a linked worktree its maker has since left", [linked("a"), linked("c"), linked("b", inside("a"), inside("c"))], [["a", 0, [["b", 1, []]]], ["c", 0, []]]],
  ["listed before the worktree it was made in", [linked("b", inside("a")), linked("a")], [["a", 0, [["b", 1, []]]]]],
  ["made in each other", [linked("a", inside("b")), linked("b", inside("a"))], [["a", 0, [["b", 1, []]]]]],
  [
    "made in a worktree made in each other",
    [linked("c", inside("a")), linked("a", inside("b")), linked("b", inside("a"))],
    [["a", 0, [["c", 1, []], ["b", 1, []]]]],
  ],
])("worktrees %s nest as their origins say", (_, worktrees, expected) => {
  expect(worktreeForest(project(...worktrees)).map(shape)).toEqual(expected)
})

test("a project outside git has no worktrees to nest", () => {
  expect(worktreeForest({ id: "notes", root: ELSEWHERE, name: "notes", worktrees: null, sessions: [] })).toEqual([])
})

test("an outline lists the main checkout, then each linked worktree followed by the ones under it", () => {
  const outline = worktreeOutline(project(linked("b", inside("a")), linked("a"), linked("c")))
  expect(outline.map(({ worktree, depth }) => [worktree.id, depth])).toEqual([["app", 0], ["a", 0], ["b", 1], ["c", 0]])
})

test("a subtree lists a worktree, then everything under it", () => {
  const [root] = worktreeForest(project(linked("a"), linked("b", inside("a")), linked("c", inside("b")), linked("d")))
  expect(subtree(root!).map((worktree) => worktree.id)).toEqual(["a", "b", "c"])
})
