import { expect, test } from "bun:test"

import type { ChangeView } from "@/acp/changes"
import { COUNTED_LINES } from "@/chat/budget"

import { diffLines, fileEdits, fileKeys, fileLine, filesOf, MAX_DIFF_CHARS, patchLines, resolvedPath, sameFile, writtenLines, writtenSize, type DiffLine, type KeyedFile } from "./edit"

const SIZE_CAP = 10
const PATCH = "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,2 +1,2 @@\n-old\n+new\n same"
const STRUCTURE: Omit<ChangeView["structure"], "hunks"> = { version: 1, engine: "line", stat: { added: 2, removed: 1 }, old_hash: "a".repeat(64), new_hash: "b".repeat(64), moves: [] }

function view(hunks: ChangeView["structure"]["hunks"], excerpt?: ChangeView["excerpt"]): ChangeView {
  return { before: "fn a() {}\nfn b() {}\nfn c() {}", after: "fn a() {}\nfn bb() {}\nfn c() {}\nfn d() {}", structure: { ...STRUCTURE, hunks }, ...(excerpt && { excerpt }) }
}

test.each([
  ["a write", { path: "new.rs", lines: ["one", "two"], byte_count: 7 }, [{ path: "new.rs", before: "", after: "one\ntwo", additions: 2, deletions: 0 }]],
  ["a diff whose summary is a patch", { path: "src/lib.rs", before: "old", after: "new", summary: PATCH }, [{ path: "src/lib.rs", before: "old", after: "new", additions: 1, deletions: 1 }]],
  ["a diff whose summary is no patch", { path: "src/lib.rs", before: "old", after: "new", summary: "Replaced one line" }, [{ path: "src/lib.rs", before: "old", after: "new" }]],
])("%s lists the files it changed, counted where it can be", (_, value, files) => {
  expect(filesOf(value as Parameters<typeof filesOf>[0])).toEqual(files)
})

test.each([
  ["src/lib.rs", "src/lib.rs", true],
  ["/repo/src/lib.rs", "src/lib.rs", true],
  ["src/lib.rs", "/repo/src/lib.rs", true],
  ["src/lib.rs", "src/main.rs", false],
])("%p and %p name the same file: %p", (path, named, same) => {
  expect(sameFile(path, named)).toBe(same)
})

test("a changed line reads as removed then added, numbered as in the file, under a hunk line naming its scope", () => {
  const listed = diffLines(view([{ before_start: 1, after_start: 1, kind: "Edited", scope: "mod parse", folds: [], rows: [["=", 1, 1], ["~", 2, 2, [], []], ["+", 4, []]] }]))
  expect(listed.total).toBe(5)
  expect([...listed.lines]).toEqual<DiffLine[]>([
    { kind: "hunk", line: null, text: "mod parse" },
    { kind: "context", line: 1, text: "fn a() {}" },
    { kind: "removed", line: 2, text: "fn b() {}" },
    { kind: "added", line: 2, text: "fn bb() {}" },
    { kind: "added", line: 4, text: "fn d() {}" },
  ])
})

test("a view of excerpts numbers each line as in the whole file, a removed one on the old side", () => {
  const excerpt = { old: [[1, 41]], new: [[1, 91]] } as ChangeView["excerpt"]
  const lines = [...diffLines(view([{ before_start: 1, after_start: 1, kind: "Edited", folds: [], rows: [["-", 3, []], ["+", 2, []]] }], excerpt)).lines]
  expect(lines.map(({ kind, line }) => [kind, line])).toEqual([["hunk", null], ["removed", 43], ["added", 92]])
  expect(fileLine(excerpt, "new", 1)).toBe(91)
  expect(fileLine(undefined, "old", 7)).toBe(7)
})

test("a patch reads line by line by what its first character says", () => {
  expect([...patchLines(PATCH).lines].map((line) => line.kind)).toEqual(["removed", "added", "hunk", "removed", "added", "context"])
})

test("a new file reads as every line added, numbered from the first", () => {
  expect(writtenLines("one\r\ntwo")).toMatchObject({ total: 2, uncounted: false })
  expect([...writtenLines("one\r\ntwo").lines]).toEqual<DiffLine[]>([{ kind: "added", line: 1, text: "one" }, { kind: "added", line: 2, text: "two" }])
})

test("a text too long to count reads its first lines without reading the rest", () => {
  const listed = writtenLines("line\n".repeat(COUNTED_LINES * 2), "context")
  expect(listed).toMatchObject({ total: COUNTED_LINES + 1, uncounted: true })
  const [first] = listed.lines
  expect(first).toEqual<DiffLine>({ kind: "context", line: 1, text: "line" })
})

test.each<[string, string[], KeyedFile[], string | null, string[]]>([
  ["a file keeps its key when the files are reordered", ["b.rs", "a.rs"], [{ key: "a.rs", path: "a.rs" }, { key: "b.rs", path: "b.rs" }], null, ["b.rs", "a.rs"]],
  ["a file named absolute once applied keeps the key it was proposed under", ["/repo/a.rs"], [{ key: "a.rs", path: "a.rs" }], null, ["a.rs"]],
  ["a path listed twice gets a key per listing", ["a.rs", "a.rs"], [], null, ["a.rs", "a.rs#1"]],
  ["a new file gets its path as its key", ["c.rs"], [{ key: "a.rs", path: "a.rs" }], null, ["c.rs"]],
  ["a path two proposed files could both be gets a key of its own", ["/repo/src/a.rs"], [{ key: "a.rs", path: "a.rs" }, { key: "src/a.rs", path: "src/a.rs" }], null, ["/repo/src/a.rs"]],
  ["a proposed file two applied paths could both be keeps its key for neither", ["/x/a.rs", "/y/a.rs"], [{ key: "a.rs", path: "a.rs" }], null, ["/x/a.rs", "/y/a.rs"]],
  ["paths made absolute against the working directory find their own proposals", ["/repo/src/a.rs", "/repo/a.rs"], [{ key: "a.rs", path: "a.rs" }, { key: "src/a.rs", path: "src/a.rs" }], "/repo", ["src/a.rs", "a.rs"]],
  ["a path elsewhere than the working directory says keeps no proposal by its tail", ["/other/a.rs"], [{ key: "a.rs", path: "a.rs" }], "/repo", ["/other/a.rs"]],
  ["a new key never takes one a proposal held", ["x"], [{ key: "x", path: "y" }], null, ["x#1"]],
])("%s", (_, paths, prior, cwd, keys) => {
  expect(fileKeys(paths, prior, cwd, true).map((file) => file.key)).toEqual(keys)
})

test("where only part of either list shows, only the same path keeps its key", () => {
  const prior = [{ key: "a.rs", path: "a.rs" }, { key: "b.rs", path: "b.rs" }]
  expect(fileKeys(["/repo/src/a.rs", "b.rs"], prior, null, false).map((file) => file.key)).toEqual(["/repo/src/a.rs", "b.rs"])
  expect(fileKeys(["/repo/src/a.rs"], prior, "/repo/src", false).map((file) => file.key)).toEqual(["a.rs"])
  expect(fileKeys(["/repo/a.rs"], prior, "/repo/src", false).map((file) => file.key)).toEqual(["/repo/a.rs"])
})

test.each([
  ["src/a.rs", "/repo", "/repo/src/a.rs"],
  ["./src/../a.rs", "/repo/sub", "/repo/sub/a.rs"],
  ["/abs/a.rs", "/repo", "/abs/a.rs"],
  ["a.rs", null, "a.rs"],
  ["a.rs", "C:\\repo", "a.rs"],
])("%p against %p is %p", (path, cwd, resolved) => {
  expect(resolvedPath(path, cwd)).toBe(resolved)
})

test("a new file reads from its lines as written, never joined, and a summary too large to diff is not counted", () => {
  const lines = ["one", "two"]
  const [written] = fileEdits({ path: "new.rs", lines, byte_count: 7 })
  expect(written).toEqual({ path: "new.rs", before: "", lines, additions: 2, deletions: 0 })
  expect([...writtenLines(lines).lines].map((line) => line.text)).toEqual(lines)
  expect(writtenLines(lines).total).toBe(2)
  const summary = `@@ -1 +1 @@\n${"+x\n".repeat(MAX_DIFF_CHARS)}`
  expect(fileEdits({ path: "big.rs", before: "", after: "", summary })[0]).toEqual({ path: "big.rs", before: "", after: "" })
  expect(filesOf({ path: "big.rs", before: "", after: "", summary })[0]!.additions).toBe(MAX_DIFF_CHARS)
})

test.each([
  ["lines and the breaks between them", ["ab", "c"], 4],
  ["a line of exactly the cap", ["x".repeat(SIZE_CAP)], SIZE_CAP],
  ["two lines whose break makes exactly the cap", ["x".repeat(SIZE_CAP - 1), ""], SIZE_CAP],
  ["a line one past the cap", ["x".repeat(SIZE_CAP + 1)], SIZE_CAP + 1],
  ["a line of exactly the cap and then a huge one", ["x".repeat(SIZE_CAP), "y".repeat(SIZE_CAP * 100)], SIZE_CAP + 1 + SIZE_CAP * 100],
  ["many short lines", Array.from({ length: 1000 }, () => "x"), SIZE_CAP + 1],
])("the size of %s, counted until past the cap", (_, lines, size) => {
  expect(writtenSize(lines, SIZE_CAP)).toBe(size)
})
