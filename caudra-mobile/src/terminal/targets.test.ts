import { expect, test } from "bun:test"

import type { OpenTarget } from "@/terminal/open"

import { targetPlace } from "./targets"
import { testNodeId } from "@/test/ids"

const NODE = testNodeId("node")
const TARGET: OpenTarget = { worktree: "tree", root: "/repo", branch: "main", loose: false, path: "src/main.rs", line: 4, column: 2 }

test("a file opens in its worktree on the terminal's machine, at its line", () => {
  expect(targetPlace(NODE, TARGET)).toEqual({ node: NODE, worktree: "tree", path: "src/main.rs", line: 4 })
})

test("a loose file without a line opens on the terminal's machine alone", () => {
  expect(targetPlace(NODE, { ...TARGET, loose: true, line: null })).toEqual({ node: NODE, worktree: "tree", path: "src/main.rs" })
})
