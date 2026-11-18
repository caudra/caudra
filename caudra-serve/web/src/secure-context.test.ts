import { expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import { join } from "node:path"

const SOURCES = new Bun.Glob("**/*.{ts,tsx}")
const ROOTS = { "src": import.meta.dir, "client/src": join(import.meta.dir, "../client/src") }
const SECURE_ONLY = [
  { pattern: /crypto\.randomUUID\(/, fix: "use randomId() from @/lib/random-id" },
  {
    pattern: /navigator\.clipboard(?!\?)/,
    fix: "use copyText() from @/lib/clipboard, or guard with navigator.clipboard?."
  }
]

/** A page opened over plain HTTP at an address other than loopback is not a secure context, so it
 * has neither `crypto.randomUUID` nor `navigator.clipboard`, and calling either throws. */
test("sources call no API that exists only on a secure origin", () => {
  const found = Object.entries(ROOTS).flatMap(([name, root]) => [...SOURCES.scanSync(root)]
    .filter((path) => !/\.test\.tsx?$/.test(path) && !path.startsWith("test/"))
    .flatMap((path) =>
      readFileSync(join(root, path), "utf8")
        .split("\n")
        .flatMap((line, index) =>
          SECURE_ONLY.filter(({ pattern }) => pattern.test(line)).map(
            ({ fix }) => `${name}/${path}:${index + 1}: ${fix}`
          )
        )
    ))
  expect(found).toEqual([])
})
