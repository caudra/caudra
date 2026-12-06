import { expect, test } from "bun:test"
import { readFileSync } from "node:fs"

import * as kit from "./kit"

const DECLARED = /^\s*export (?:declare )?(?:function|class|const) (\w+)/gm

test("the app authoring skill names every kit export and lists every class line of the frame", () => {
  const skill = readFileSync(new URL("../../../../caudra-apps/skill/SKILL.md", import.meta.url), "utf8")
  const classes = readFileSync(new URL("./classes.txt", import.meta.url), "utf8")
  expect(Object.keys(kit).filter((name) => !skill.includes(`\`${name}\``))).toEqual([])
  const [, ...groups] = classes.split("\n\n")
  const lines = groups.flatMap((group) => group.split("\n")).filter((line) => line.trim() !== "")
  expect(lines.filter((line) => !skill.includes(line))).toEqual([])
})

test("the author declarations name every value the kit exports", () => {
  const declarations = readFileSync(new URL("../../../../caudra-apps/skill/app-ui.d.ts", import.meta.url), "utf8")
  const declared = [...declarations.matchAll(DECLARED)].map(([, name]) => name).sort()
  expect(declared).toEqual(Object.keys(kit).sort())
})
