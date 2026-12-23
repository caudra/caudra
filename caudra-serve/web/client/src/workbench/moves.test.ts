import { expect, test } from "bun:test"

import { freeName, planMoves, type MovedEntry } from "./moves"

const file = (path: string): MovedEntry => ({ path, kind: "file" })
const folder = (path: string): MovedEntry => ({ path, kind: "directory" })

test.each<[string, MovedEntry[], string, boolean, [string, string][]]>([
  ["a file goes into a folder", [file("main.ts")], "src", false, [["main.ts", "src/main.ts"]]],
  ["a file goes to the root", [file("src/main.ts")], "", false, [["src/main.ts", "main.ts"]]],
  ["an entry inside a picked folder goes with it", [folder("src"), file("src/main.ts")], "lib", false, [["src", "lib/src"]]],
  ["a folder that only starts like another is no part of it", [folder("src"), file("src2/a.ts")], "lib", false, [["src", "lib/src"], ["src2/a.ts", "lib/a.ts"]]],
  ["notes go with their file", [file("a.png"), file("a.png.caudra.json")], "src", false, [["a.png", "src/a.png"]]],
  ["notes picked alone go alone", [file("a.png.caudra.json")], "src", false, [["a.png.caudra.json", "src/a.png.caudra.json"]]],
  ["an entry stays in the folder it is in", [file("src/a.ts"), file("b.ts")], "src", false, [["b.ts", "src/b.ts"]]],
  ["a copy into its own folder waits for a name", [file("src/a.ts")], "src", true, [["src/a.ts", "src/a.ts"]]],
  ["a folder never goes into itself", [folder("src"), file("b.ts")], "src", false, []],
  ["a folder never goes below itself", [folder("src")], "src/app", true, []],
])("%s", (_, entries, target, copy, expected) => {
  expect(planMoves(entries, target, copy).map(({ from, to }) => [from, to])).toEqual(expected)
})

test.each<[string, boolean, string[], string]>([
  ["main.ts", false, ["main.ts"], "main copy.ts"],
  ["main.ts", false, ["main.ts", "main copy.ts"], "main copy 2.ts"],
  ["main copy.ts", false, ["main copy.ts"], "main copy 2.ts"],
  [".env", false, [".env"], ".env copy"],
  ["v1.2", true, ["v1.2"], "v1.2 copy"],
])("a copy of %s, a folder: %p, beside %p is named %s", (name, directory, taken, expected) => {
  expect(freeName(name, directory, new Set(taken))).toBe(expected)
})
