import { expect, test } from "bun:test"

import type { ToolOutput } from "@/acp/structured"

import { outputFile, worktreeFile } from "./place"

const ROOT = "/home/me/project"

test.each<[string, string, string | null, string | null]>([
  ["an absolute path inside", `${ROOT}/src/main.rs`, null, "src/main.rs"],
  ["a path relative to the session's directory", "main.rs", `${ROOT}/src`, "src/main.rs"],
  ["a relative path without a directory, from the root", "README.md", null, "README.md"],
  ["a path through dots", `${ROOT}/src/./../lib/x.ts`, null, "lib/x.ts"],
  ["a root with a trailing slash", `${ROOT}/a.txt`, null, "a.txt"],
  ["the root itself", ROOT, null, null],
  ["a sibling with the root's name as prefix", `${ROOT}-other/a.txt`, null, null],
  ["a path that climbs out", "../../etc/passwd", `${ROOT}/src`, null],
  ["a path elsewhere", "/etc/passwd", ROOT, null],
])("%s", (_, path, cwd, expected) => {
  expect(worktreeFile(path, cwd, ROOT)).toBe(expected)
})

const DRIVE_ROOT = "C:\\Users\\me\\project"

test.each<[string, string, string | null, string | null]>([
  ["an absolute drive path inside", `${DRIVE_ROOT}\\src\\main.rs`, null, "src/main.rs"],
  ["a drive letter in another case", "c:\\Users\\me\\project\\README.md", null, "README.md"],
  ["a path relative to the session's directory", "main.rs", `${DRIVE_ROOT}\\src`, "src/main.rs"],
  ["a relative path with forward slashes", "src/lib.rs", null, "src/lib.rs"],
  ["a path that climbs out", "..\\..\\secret.txt", `${DRIVE_ROOT}\\src`, null],
  ["another drive", "D:\\project\\a.txt", null, null],
])("on Windows, %s", (_, path, cwd, expected) => {
  expect(worktreeFile(path, cwd, DRIVE_ROOT)).toBe(expected)
})

test("a root given with a trailing slash still holds its files", () => {
  expect(worktreeFile(`${ROOT}/a.txt`, null, `${ROOT}/`)).toBe("a.txt")
})

test.each<[string, ToolOutput, ReturnType<typeof outputFile>]>([
  ["a read, at its first line", { ReadCode: { path: "src/a.ts", start_line: 12, lines: [], total_lines: 40, instructions: null } }, { path: "src/a.ts", line: 12 }],
  ["a write", { WriteCode: { path: "src/b.ts", byte_count: 3, lines: [] } }, { path: "src/b.ts" }],
  ["an edit", { Diff: { path: "src/c.ts", before: "a", after: "b", summary: "" } }, { path: "src/c.ts" }],
  ["a patch of one file", { Patch: { files: [{ path: "src/d.ts", patch: "", additions: 1, deletions: 0 }] } }, { path: "src/d.ts" }],
  ["a patch of two files", { Patch: { files: [{ path: "src/d.ts", patch: "", additions: 1, deletions: 0 }, { path: "src/e.ts", patch: "", additions: 1, deletions: 0 }] } }, null],
  ["a command", { Shell: { stdout: "", stderr: "", exit_code: 0 } } as unknown as ToolOutput, null],
])("%s names its file", (_, output, expected) => {
  expect(outputFile(output)).toEqual(expected)
})
