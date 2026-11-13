import { expect, test } from "bun:test"

import { childPath, folderCrumbs, isAbsolute, parentPath } from "@/lib/paths"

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
