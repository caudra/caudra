import { expect, test } from "bun:test"

import { documentLink, imageBeside } from "./markdown-links"

const FILE = "docs/guide/README.md"

test.each([
  ["#install", { kind: "anchor", id: "install" }],
  ["#caf%C3%A9", { kind: "anchor", id: "café" }],
  ["README.md#usage", { kind: "anchor", id: "usage" }],
  ["./setup.md", { kind: "file", path: "docs/guide/setup.md", fragment: null }],
  ["../api/a.md#install", { kind: "file", path: "docs/api/a.md", fragment: "install" }],
  ["../../shot.png", { kind: "file", path: "shot.png", fragment: null }],
  ["/CHANGELOG.md", { kind: "file", path: "CHANGELOG.md", fragment: null }],
  ["my%20notes.md", { kind: "file", path: "docs/guide/my notes.md", fragment: null }],
  ["../../../etc/passwd", null],
  ["#", null],
  ["https://example.com/a.md", null],
  ["mailto:me@example.com", null],
  ["//example.com/a.md", null],
])("the link %p leads to %p", (href, link) => {
  expect(documentLink(href, FILE)).toEqual(link as ReturnType<typeof documentLink>)
})

test("a file at the worktree's top resolves links beside it", () => {
  expect(documentLink("docs/a.md", "README.md")).toEqual({ kind: "file", path: "docs/a.md", fragment: null })
  expect(documentLink("../a.md", "README.md")).toBeNull()
})

test("an image beside a worktree file is read from the same worktree, and one beside a stored file has no place", () => {
  const source = { type: "file", path: FILE, worktreeId: "w1", version: "v1" } as const

  expect(imageBeside("./shot.png?raw=1", source)).toEqual({ type: "file", path: "docs/guide/shot.png", worktreeId: "w1", node: undefined, instance: undefined })
  expect(imageBeside("/abs.png", { type: "file", path: "/home/me/notes/a.md" })).toMatchObject({ path: "/abs.png" })
  expect(imageBeside("img/x.png", { type: "file", path: "/home/me/notes/a.md" })).toMatchObject({ path: "/home/me/notes/img/x.png" })
  expect(imageBeside("x.png", { type: "media", sha256: "a".repeat(64) } as never)).toBeNull()
})
