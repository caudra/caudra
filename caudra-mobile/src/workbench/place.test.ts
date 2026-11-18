import { expect, test } from "bun:test"

import type { ToolCallState } from "@/chat/types"
import { callFile, worktreeFile } from "./place"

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

test.each<[string, Pick<ToolCallState, "kind" | "rawInput">, string | null]>([
  ["a read's file", { kind: "read", rawInput: { filePath: "src/a.ts" } }, "src/a.ts"],
  ["an edit's file", { kind: "edit", rawInput: { path: "b.md" } }, "b.md"],
  ["a snake-cased argument", { kind: "edit", rawInput: { file_path: "c.md" } }, "c.md"],
  ["no file for a search", { kind: "search", rawInput: { path: "src" } }, null],
  ["no file for an empty path", { kind: "read", rawInput: { filePath: "" } }, null],
  ["no file without arguments", { kind: "read", rawInput: null }, null],
])("%s", (_, call, expected) => {
  expect(callFile(call)).toBe(expected)
})
