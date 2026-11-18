import { describe, expect, test } from "bun:test"

import type { FileChange } from "@/acp/changes"
import { changeTotals, changeTree, unreportedEditsExplanation, type ChangeNode } from "#web/changes/tree"

const change = (path: string, additions = 1, deletions = 0): FileChange => ({
  path,
  kind: "modified",
  additions,
  deletions
})

function shape(nodes: ChangeNode[]): unknown[] {
  return nodes.map((node) =>
    node.kind === "file" ? node.name : { [node.name]: shape(node.children) }
  )
}

test.each([
  ["shell", "shell command", "shell commands"],
  ["task", "subagent", "subagents"],
  ["code", "code snippet", "code snippets"],
  ["workflow", "workflow call", "workflow calls"],
  ["memory", "memory operation", "memory operations"],
  ["plan", "plan operation", "plan operations"],
  ["batch", "batch", "batches"],
  ["server.update", "call to the server.update tool", "calls to the server.update tool"]
])("unreported %s calls have plain singular and plural labels", (tool, singular, plural) => {
  expect(unreportedEditsExplanation([{ tool, count: 1 }])).toContain(`1 ${singular} ran this turn`)
  expect(unreportedEditsExplanation([{ tool, count: 2 }])).toContain(`2 ${plural} ran this turn`)
})

describe("changed file tree", () => {
  test.each<[string, string[], unknown[]]>([
    ["a lone file", ["README.md"], ["README.md"]],
    [
      "a chain of single directories folds into one row",
      ["crates/web/src/lib.rs"],
      [{ "crates/web/src": ["lib.rs"] }]
    ],
    [
      "a directory with two entries stays",
      ["src/a/one.rs", "src/b/two.rs", "src/main.rs"],
      [{ src: [{ a: ["one.rs"] }, { b: ["two.rs"] }, "main.rs"] }]
    ],
    [
      "folding stops where the tree branches",
      ["web/src/chat/a.ts", "web/src/chat/b.ts", "web/README.md"],
      [{ web: [{ "src/chat": ["a.ts", "b.ts"] }, "README.md"] }]
    ],
    ["directories list before files", ["z.ts", "a/b.ts"], [{ a: ["b.ts"] }, "z.ts"]]
  ])("%s", (_, paths, expected) => {
    expect(shape(changeTree(paths.map((path) => change(path))))).toEqual(expected)
  })

  test("a folded directory keeps its deepest path, and each file its own", () => {
    const [directory] = changeTree([change("a/b/c.ts")])
    expect(directory).toMatchObject({ kind: "directory", name: "a/b", path: "a/b" })
    expect(directory.kind === "directory" && directory.children[0].path).toBe("a/b/c.ts")
  })

  test("totals add every file's lines", () => {
    expect(changeTotals([change("a", 3, 1), change("b", 2, 4)])).toEqual({
      additions: 5,
      deletions: 5
    })
  })
})
