import { expect, test } from "bun:test"

import type { Project, Worktree } from "@/projects/api"
import type { OpenTarget } from "@/terminal/open"

import { isWebLink, targetPlace } from "./targets"

const NODE = "n".repeat(43)
const TARGET: OpenTarget = { worktree: "tree", root: "/repo", branch: "main", loose: false, path: "src/main.rs", line: 4, column: 2 }
const TREE: Worktree = { id: "tree", root: "/repo", branch: "main", main: true, sessions: [], instance: "second" }
const PROJECT: Project = { id: "repo", root: "/repo", name: "repo", worktrees: [TREE], sessions: [] }

test.each([
  ["https://caudra.ai/docs", true],
  ["HTTP://example.test", true],
  ["javascript:alert(1)", false],
  ["file:///etc/passwd", false],
  ["intent://scan#Intent;end", false],
  ["https://", false],
])("%s is a web link: %p", (url, web) => {
  expect(isWebLink(url)).toBe(web)
})

test("a file opens in the instance that lists its worktree, at its line", () => {
  expect(targetPlace([PROJECT], NODE, TARGET)).toEqual({ node: NODE, worktree: "tree", path: "src/main.rs", instance: "second", line: 4 })
})

test("a loose file without a line opens on the terminal's machine alone", () => {
  expect(targetPlace(null, NODE, { ...TARGET, loose: true, line: null })).toEqual({ node: NODE, worktree: "tree", path: "src/main.rs" })
})
