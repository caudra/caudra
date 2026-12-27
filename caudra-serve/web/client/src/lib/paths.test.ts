import { expect, test } from "bun:test"

import { childPath, completePath, folderCrumbs, isAbsolute, parentPath, resolvePath, splitTyped, throughDotFolder, within } from "@/lib/paths"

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
  { path: "/home/me/co", split: { folder: "/home/me", partial: "co" } },
  { path: "/home/me/", split: { folder: "/home/me", partial: "" } },
  { path: "/ho", split: { folder: "/", partial: "ho" } },
  { path: "~/co", split: { folder: "~", partial: "co" } },
  { path: "C:\\Us", split: { folder: "C:\\", partial: "Us" } },
  { path: "C:\\Users\\m", split: { folder: "C:\\Users", partial: "m" } },
  { path: "code", split: null },
])("a typed path splits at its last separator: $path", ({ path, split }) => {
  expect(splitTyped(path)).toEqual(split)
})

const NAMES = ["app", "apple", "Applied", "site", "Docs"]

test.each([
  { typed: "/srv/si", folder: "/srv", completed: { path: "/srv/site/", opens: "/srv/site" } },
  { typed: "~/si", folder: "/home/me", completed: { path: "/home/me/site/", opens: "/home/me/site" } },
  { typed: "/srv/doc", folder: "/srv", completed: { path: "/srv/Docs/", opens: "/srv/Docs" } },
  { typed: "/srv/a", folder: "/srv", completed: { path: "/srv/app", opens: null } },
  { typed: "/srv/appl", folder: "/srv", completed: { path: "/srv/apple/", opens: "/srv/apple" } },
  { typed: "/srv/app", folder: "/srv", completed: null },
  { typed: "/srv/x", folder: "/srv", completed: null },
  { typed: "C:\\srv\\si", folder: "C:\\srv", completed: { path: "C:\\srv\\site\\", opens: "C:\\srv\\site" } },
])("Tab completes the one folder a typed name starts, else what they share: $typed", ({ typed, folder, completed }) => {
  expect(completePath(typed, folder, NAMES)).toEqual(completed)
})

test("a name matching only regardless of case completes as far as those names share", () => {
  expect(completePath("/srv/APP", "/srv", ["Apple", "applied"])).toEqual({ path: "/srv/Appl", opens: null })
})

test.each([
  { path: "/srv", absolute: true },
  { path: "C:\\Users", absolute: true },
  { path: "C:/repo", absolute: true },
  { path: "\\\\server\\share", absolute: true },
  { path: "C:repo", absolute: false },
  { path: "\\repo", absolute: false },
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
