import { expect, test } from "bun:test"
import { formatProblems, problemLine } from "./problem-report"
import type { Problem } from "./problems"

const ROOT = "/work/app"
const LIB = "src/lib.rs"
const VIEW = "web/view.tsx"
const LIB_LINES = ["fn main() {", "\tlet value = total()", "}"]

const problem = (path: string, line: number, character: number, end: number, message: string, code = "error"): Problem => ({
  path,
  diagnostic: { range: { start: { line, character }, end: { line, character: end } }, severity: "error", message, source: "syntax", code, exactness: "exact", provider: "graph" },
})

test("a problem line reads like compiler output", () => {
  expect(problemLine(problem(LIB, 1, 20, 20, "missing `;`", "missing"))).toBe("src/lib.rs:2:21: error (syntax/missing): missing `;`")
})

test("a report groups files, keeps tabs under the caret and says what checked the code", () => {
  const text = formatProblems({
    problems: [problem(LIB, 1, 13, 18, "unexpected `total`"), problem(VIEW, 0, 4, 4, "missing `)`", "missing")],
    files: { [LIB]: { lines: LIB_LINES, unsaved: true }, [VIEW]: { truncated: true } },
    root: ROOT,
    branch: "main",
    total: 5,
    complete: false,
  })
  expect(text).toBe(`## Syntax problems in \`/work/app\` (branch \`main\`)

2 of 5 problems (filtered) in 2 files. Found by Caudra code intel, which parses each file with tree-sitter and does no type checking or linting. A parser can reject valid code it does not support. Paths are relative to the worktree root. Lines and columns start at 1.

The worktree is not fully indexed yet, so other files may have problems too.

### \`src/lib.rs\`

Checked from unsaved editor contents, so the file on disk may differ.

- src/lib.rs:2:14: error (syntax/error): unexpected \`total\`
  \`\`\`rs
  2 | \tlet value = total()
    | \t            ^^^^^
  \`\`\`

### \`web/view.tsx\`

Checked from the file on disk. The checker stopped early, so the file has more problems than these.

- web/view.tsx:1:5: error (syntax/missing): missing \`)\`
`)
})

test("a long line is clipped around the problem and backticks lengthen the fence", () => {
  const line = `${"a".repeat(200)}\`\`\`x${"b".repeat(200)}`
  const text = formatProblems({ problems: [problem(LIB, 0, 203, 204, "unexpected `x`")], files: { [LIB]: { lines: [line] } }, complete: true })
  const block = text.slice(text.indexOf("````"))
  const [, source, caret] = block.split("\n")
  expect(source.startsWith("  1 | …")).toBe(true)
  expect(source.endsWith("…")).toBe(true)
  expect(caret.indexOf("^") - "  1 | ".length).toBe(source.indexOf("x") - "  1 | ".length)
  expect(text).not.toContain("not fully indexed")
})
