import { describe, expect, test } from "bun:test"

import type { Project, Worktree } from "@/projects/api"
import { WorkbenchError } from "./client"
import { boardWorktree, dirty, fileLocation, folderHolding, folderOf, notListed, noWorktreeReason, OUTSIDE_PROJECTS, pathBelow, PICK_WORKTREE, projectTree, receiveSnapshot, savedDocument, saveFailure, selectedWorktree, snapshot, statusDecorations, type Document } from "./model"
import type { GitStatus, Tree, TreeEntry } from "./schema"

const HASH = "a".repeat(64)
const NEXT_HASH = "b".repeat(64)
const VERSION = "c".repeat(32)
const NEXT_VERSION = "d".repeat(32)
const STREAMED_BYTES = 9 * 1024 * 1024
const ORIGINAL = "original\n"
const EDITED = "edited\n"
const EXTERNAL = "external\n"
const FAILURE = "The disk is full"
const FIRST_INSTANCE = "first-instance"
const SECOND_INSTANCE = "second-instance"
const text = (contents = ORIGINAL, hash = HASH) => ({ kind: "text" as const, contents, hash })
const doc = (draft = ORIGINAL): Document => ({ path: "src/main.rs", snapshot: text(), draft, revision: 0, saving: false, issue: null, error: null })
const entry = (path: string, kind: TreeEntry["kind"] = "directory", symlink = false): TreeEntry => ({ path, kind, symlink, bytes: 0, ignored: false })
const tree = (...entries: TreeEntry[]): Tree => ({ entries, truncated: false })
const EMPTY_STATUS: GitStatus = { branch: "main", conflicts: [], staged: [], unstaged: [], untracked: [], truncated: false, operation: null }

describe("file tree projection", () => {
  test.each(["__proto__", "constructor", "toString"])("an unloaded folder named %s is still a normal path", path => {
    expect(projectTree({ "": tree(entry(path)) }, new Set()).map(row => row.path)).toEqual([path])
  })

  test("loads only known children and compresses single-folder chains", () => {
    const children = { "": tree(entry("src"), entry("readme.md", "file")), src: tree(entry("src/app")), "src/app": tree(entry("src/app/main.rs", "file")) }
    expect(projectTree(children, new Set()).map(row => [row.path, row.label, row.depth])).toEqual([["src/app", "src/app", 0], ["readme.md", "readme.md", 0]])
    expect(projectTree(children, new Set(["src"])).map(row => row.path)).toEqual(["src/app", "src/app/main.rs", "readme.md"])
    expect(projectTree(children, new Set(["src/app"]))[1].depth).toBe(1)
  })

  test.each([true, false])("does not compress a partial directory or a symlink (%s)", truncated => {
    const children = { "": tree(entry("src")), src: { ...tree(entry("src/link", "directory", !truncated)), truncated } }
    expect(projectTree(children, new Set())[0].path).toBe("src")
  })

  test("newest first keeps folders on top as listed, then files by modified time, by path where they tie", () => {
    const file = (path: string, modified_ms: number) => ({ ...entry(path, "file"), modified_ms })
    const children = { "": tree(entry("drafts"), entry("archive"), file("a.md", 1), file("b.md", 3), file("c.md", 3), file("d.md", 2)) }
    expect(projectTree(children, new Set(), "newest").map(row => row.path)).toEqual(["drafts", "archive", "b.md", "c.md", "d.md", "a.md"])
  })

  test.each([
    [true, [["shot.png", true], ["shot.png.caudra.json", false], ["stray.png.caudra.json", false]]],
    [false, [["shot.png", true], ["stray.png.caudra.json", false]]],
  ])("a file with notes beside it is marked, and its notes file is listed only when shown (%s)", (sidecars, rows) => {
    const children = { "": tree(entry("shot.png", "file"), entry("shot.png.caudra.json", "file"), entry("stray.png.caudra.json", "file")) }
    expect(projectTree(children, new Set(), "name", sidecars).map(row => [row.path, row.annotated === true])).toEqual(rows)
  })

  test("decorates ancestors and gives the working tree status precedence", () => {
    const status: GitStatus = { ...EMPTY_STATUS, untracked: [{ path: "new.txt", status: "U" }], staged: [{ path: "src/app/main.rs", status: "A" }], unstaged: [{ path: "src/app/main.rs", status: "M" }, { path: "src/old.rs", status: "D" }] }
    expect(Object.fromEntries(statusDecorations(status))).toEqual({ "new.txt": "U", "src/app/main.rs": "M", "src/app": "M", src: "M", "src/old.rs": "D" })
  })
})

describe("file drafts and save conflicts", () => {
  test("disk replacements advance revisions without advancing for an unchanged save", () => {
    const current = { ...doc(), revision: 7 }
    expect(receiveSnapshot(current, text(EXTERNAL, NEXT_HASH)).revision).toBe(8)
    expect(receiveSnapshot(current, text()).revision).toBe(7)
    expect(savedDocument(current, ORIGINAL, NEXT_HASH).revision).toBe(7)
  })
  test("refreshes clean files but never replaces an unsaved draft", () => {
    expect(receiveSnapshot(doc(), text(EXTERNAL, NEXT_HASH))).toMatchObject({ draft: EXTERNAL, issue: null })
    const current = doc(EDITED)
    expect(receiveSnapshot(current, text(EXTERNAL, NEXT_HASH))).toMatchObject({ draft: EDITED, snapshot: text(), issue: "external" })
    expect(receiveSnapshot(current, text())).toBe(current)
  })

  test("a 412 retains the draft and original hash until the user resolves it", () => {
    const failed = saveFailure({ ...doc(EDITED), saving: true }, new WorkbenchError(412, "Conflict"))
    expect(failed).toMatchObject({ draft: EDITED, snapshot: text(), saving: false, issue: "conflict" })
    expect(receiveSnapshot(failed, text(EXTERNAL, NEXT_HASH)).issue).toBe("conflict")
    expect(receiveSnapshot(failed, text(EXTERNAL, NEXT_HASH), true)).toMatchObject({ draft: EXTERNAL, snapshot: text(EXTERNAL, NEXT_HASH), issue: null })
  })

  test("a completed save only marks the submitted contents as saved", () => {
    const submitted = savedDocument(doc(EDITED), EDITED, NEXT_HASH)
    expect(dirty(submitted)).toBe(false)
    const continued = savedDocument(doc(EXTERNAL), EDITED, NEXT_HASH)
    expect(continued.snapshot).toEqual(text(EDITED, NEXT_HASH))
    expect(continued.draft).toBe(EXTERNAL)
    expect(dirty(continued)).toBe(true)
  })

  test("a restored draft becomes clean when a save completed while its panel remounted", () => {
    const restored = receiveSnapshot(doc(EDITED), text(EDITED, NEXT_HASH))
    expect(restored.snapshot).toEqual(text(EDITED, NEXT_HASH))
    expect(restored.issue).toBeNull()
    expect(dirty(restored)).toBe(false)
  })

  test("an ordinary save failure preserves edits without suggesting a conflict", () => {
    expect(saveFailure(doc(EDITED), new WorkbenchError(503, FAILURE))).toMatchObject({ draft: EDITED, issue: null, error: FAILURE })
  })

  test("invalid UTF-8 is not silently decoded and written with replacement characters", () => {
    expect(snapshot({ status: 200, hash: HASH, etag: HASH, binary: false, bytes: new Uint8Array([0xff]).buffer, contentType: "text/plain", contentRange: null }).kind).toBe("binary")
  })
})

describe("streamed files", () => {
  const stream = (version: string) => ({ kind: "stream" as const, contentType: "application/pdf", bytes: STREAMED_BYTES, version })
  const changed: Document = { ...doc(""), snapshot: stream(VERSION), issue: "external" }
  const failed: Document = { ...doc(""), snapshot: stream(VERSION), issue: "removed", error: FAILURE }

  test.each<[string, Document, string, boolean, Document["issue"]]>([
    ["the version it holds keeps a changed file noticed", changed, VERSION, false, "external"],
    ["the version it holds clears a failed read", failed, VERSION, false, null],
    ["a new version replaces it", changed, NEXT_VERSION, false, null],
    ["a reload replaces it at any version", changed, VERSION, true, null],
  ])("%s", (_, held, version, reload, issue) => {
    const received = receiveSnapshot(held, stream(version), reload)
    expect(received.snapshot).toEqual(stream(version))
    expect(received).toMatchObject({ issue, error: null })
  })

  test("a draft whose file became a stream keeps its edits and notices the change", () => {
    expect(receiveSnapshot(doc(EDITED), stream(VERSION))).toMatchObject({ draft: EDITED, snapshot: text(), issue: "external" })
  })
})

test.each([["src/a.ts:42", "src/a.ts", 42], ["file:with:colon:2", "file:with:colon", 2], ["a.txt", "a.txt", 1], ["a:0", "a", 1]])("deep link %s", (value, path, line) => {
  expect(fileLocation(String(value))).toEqual({ path, line })
})

test.each([
  ["a relative path", "src/a.ts", "src/a.ts"],
  ["an absolute path inside", "/repo/src/a.ts", "src/a.ts"],
  ["an absolute path elsewhere", "/tmp/caudra/a.ts", null],
  ["a sibling sharing the root's prefix", "/repository/a.ts", null],
  ["the root itself", "/repo", null],
])("pathBelow takes %s", (_, path, below) => {
  expect(pathBelow("/repo", path)).toBe(below)
})

test("folderHolding picks the folder that holds an absolute path most closely", () => {
  const scratch = { id: "scratch", root: "/tmp/caudra/repo-a-b" }
  const nested = { id: "nested", root: "/tmp/caudra/repo-a-b/apps" }
  expect(folderHolding("/tmp/caudra/repo-a-b/apps/todo/ui/index.tsx", [scratch, nested])).toEqual({ folder: nested, path: "todo/ui/index.tsx" })
  expect(folderHolding("/tmp/caudra/repo-a-b/notes.md", [scratch, nested])).toEqual({ folder: scratch, path: "notes.md" })
  expect(folderHolding("/etc/hosts", [scratch])).toBeNull()
  expect(folderHolding("notes.md", [scratch])).toBeNull()
})

test("resolves the server-listed session worktree before directory heuristics", () => {
  const projects: Project[] = [{ id: "p", name: "project", root: "/main", sessions: [], worktrees: [
    { id: "main", main: true, root: "/main", branch: "main", sessions: [] },
    { id: "branch", main: false, root: "/branch", branch: "feature", sessions: [{ id: "s", title: "Session", cwd: "/symlink", updated_at: 1 }] },
  ] }]
  expect(selectedWorktree(projects, "s", "/main/src")?.id).toBe("branch")
  expect(selectedWorktree(projects, null, "/main/src")?.id).toBe("main")
  expect(selectedWorktree(projects, null, "/main-other")).toBeNull()
})

const OUTSIDE: Project = { id: "notes", name: "notes", root: "/notes", sessions: [], worktrees: null }

test.each([null, "s"])("worktree selection for session %s stays within its instance", sessionId => {
  const projects: Project[] = [{ id: "p", name: "project", root: "/main", sessions: [], worktrees: [
    { id: "tree", main: true, root: "/main", branch: "main", instance: FIRST_INSTANCE, sessions: [{ id: "s", title: "Session", cwd: "/main", updated_at: 1 }] },
    { id: "tree", main: true, root: "/main", branch: "main", instance: SECOND_INSTANCE, sessions: [] },
  ] }]
  expect(selectedWorktree(projects, sessionId, "/main/src", SECOND_INSTANCE)?.instance).toBe(SECOND_INSTANCE)
  expect(selectedWorktree(projects, sessionId, "/main/src", "missing-instance")).toBeNull()
})

test("a project outside git is browsed as a folder, and a worktree inside it wins", () => {
  const nested: Project = { id: "app", name: "app", root: "/notes/app", sessions: [], worktrees: [{ id: "main", main: true, root: "/notes/app", branch: "main", sessions: [] }] }
  expect(selectedWorktree([OUTSIDE, nested], null, "/notes/docs")).toBe(folderOf(OUTSIDE))
  expect(selectedWorktree([OUTSIDE, nested], null, "/notes/app/src")?.id).toBe("main")
  expect(folderOf(OUTSIDE)).toMatchObject({ id: OUTSIDE.id, root: OUTSIDE.root, branch: null, folder: true })
})

const BOARD_MAIN: Worktree = { id: "main", main: true, root: "/app", branch: "main", sessions: [] }
const BOARD_LINKED: Worktree = { id: "linked", main: false, root: "/app-linked", branch: "feature", sessions: [] }
const BOARD_PROJECTS: Project[] = [OUTSIDE, { id: "app", name: "app", root: "/app/sub", sessions: [], worktrees: [BOARD_MAIN, BOARD_LINKED] }]

test.each<[string, Worktree | null, (string | null)[], string | undefined]>([
  ["the worktree found already", BOARD_LINKED, [null, "/app"], BOARD_LINKED.id],
  ["the main checkout of the project the session is in", null, ["/app/sub/docs", null], BOARD_MAIN.id],
  ["the main checkout of the picked project", null, [null, "/app/sub"], BOARD_MAIN.id],
  ["none outside git", null, ["/notes", "/notes"], undefined],
  ["none with nothing open or picked", null, [null, null], undefined],
])("the palette's board is %s", (_, worktree, cwds, board) => {
  expect(boardWorktree(worktree, cwds.map(cwd => ({ projects: BOARD_PROJECTS, cwd })))?.id).toBe(board)
})

test.each<[string, Project[] | null, string | null, string | null, string | null]>([
  ["nothing open or picked asks for a pick", null, null, null, PICK_WORKTREE],
  ["a picked folder outside every project names it", [OUTSIDE], null, "/elsewhere", notListed("elsewhere")],
  ["a session outside every project says it keeps running", [OUTSIDE], "s", "/elsewhere", OUTSIDE_PROJECTS],
  ["projects still being listed say nothing yet", null, "s", "/notes", null],
])("%s", (_name, projects, sessionId, cwd, reason) => {
  expect(noWorktreeReason(projects, sessionId, cwd)).toBe(reason)
})
