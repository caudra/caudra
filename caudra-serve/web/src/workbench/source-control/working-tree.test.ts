import { expect, test } from "bun:test"

import type { Tree } from "@/workbench/schema"
import { inWorktree } from "./working-tree"

const entry = (path: string, kind: "file" | "directory") => ({ path, kind, symlink: false, bytes: 0, ignored: false })
const CHILDREN: Record<string, Tree> = {
  "": { entries: [entry("src", "directory"), entry("README.md", "file"), entry("docs", "directory")], truncated: false },
  src: { entries: [entry("src/a.ts", "file"), entry("src/lib", "directory")], truncated: false },
  docs: { entries: [entry("docs/a.md", "file")], truncated: true },
}

test.each<[string, boolean | string]>([
  ["README.md", true],
  ["src/a.ts", true],
  ["src/gone.ts", false],
  ["gone/a.ts", false],
  ["README.md/a.ts", false],
  ["src", false],
  ["src/lib/b.ts", "src/lib"],
  ["docs/unlisted.md", true],
])("%s in the worktree answers %p", (path, expected) => {
  expect(inWorktree(CHILDREN, path)).toBe(expected)
})
