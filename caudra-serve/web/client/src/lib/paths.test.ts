import { expect, test } from "bun:test"

import { childPath, folderCrumbs, isAbsolute, parentPath, resolvePath, throughDotFolder, within } from "@/lib/paths"

test.each([
  { path: "/", crumbs: ["/"] },
  { path: "/home/me", crumbs: ["/", "/home", "/home/me"] },
  { path: "C:\\", crumbs: ["C:\\"] },
  { path: "C:\\Users\\me", crumbs: ["C:\\", "C:\\Users", "C:\\Users\\me"] },
])("a folder's crumbs run from the top down to it: $path", ({ path, crumbs }) => {
  expect(folderCrumbs(path).map((crumb) => crumb.path)).toEqual([...crumbs])
  expect(parentPath(path)).toBe(crumbs.at(-2) ?? null)
})

test.each([
  { parent: "/", name: "srv", child: "/srv" },
  { parent: "/srv", name: "app", child: "/srv/app" },
  { parent: "C:\\", name: "Users", child: "C:\\Users" },
  { parent: "C:\\Users", name: "me", child: "C:\\Users\\me" },
])("a child folder joins with its parent's separator: $child", ({ parent, name, child }) => {
  expect(childPath(parent, name)).toBe(child)
})

test.each([
  { path: "/srv", absolute: true },
  { path: "C:\\Users", absolute: true },
  { path: "srv/app", absolute: false },
  { path: "", absolute: false },
])("only a path from the top is absolute: $path", ({ path, absolute }) => {
  expect(isAbsolute(path)).toBe(absolute)
})

test.each([
  { root: "/srv/app", path: "/srv/app", inside: true },
  { root: "/srv/app", path: "/srv/app/src/main.rs", inside: true },
  { root: "/srv/app/", path: "/srv/app/src", inside: true },
  { root: "/", path: "/srv", inside: true },
  { root: "/srv/app", path: "/srv/application", inside: false },
  { root: "/srv/app", path: "/srv", inside: false },
])("a path is within a root only at a folder boundary: $root, $path", ({ root, path, inside }) => {
  expect(within(root, path)).toBe(inside)
})

test.each([
  { path: "~/.local/state", through: true },
  { path: "/home/me/.config", through: true },
  { path: "C:\\Users\\me\\.ssh", through: true },
  { path: "/home/me/code", through: false },
  { path: "/home/me/../code/./app", through: false },
])("a path goes through a dot folder only where a name starts with a dot: $path", ({ path, through }) => {
  expect(throughDotFolder(path)).toBe(through)
})

test.each([
  { path: "books/budget.xlsx", cwd: "/srv/app", resolved: "/srv/app/books/budget.xlsx" },
  { path: "./books/../budget.xlsx", cwd: "/srv/app/", resolved: "/srv/app/budget.xlsx" },
  { path: "/srv//other/./budget.xlsx", cwd: null, resolved: "/srv/other/budget.xlsx" },
  { path: "budget.xlsx", cwd: null, resolved: null },
  { path: "../../../budget.xlsx", cwd: "/srv/app", resolved: null },
  { path: "/", cwd: "/srv/app", resolved: null },
])("a path resolves against the directory it is relative to: $path in $cwd", ({ path, cwd, resolved }) => {
  expect(resolvePath(path, cwd)).toBe(resolved)
})
