import { expect, test } from "bun:test"

import { shellQuoted } from "./drop"

test.each<[string, string]>([
  ["/repo/src/a-b_c.txt", "/repo/src/a-b_c.txt"],
  ["/repo/my notes.md", "'/repo/my notes.md'"],
  ["/repo/it's.txt", "'/repo/it'\\''s.txt'"],
  ["/repo/$HOME;rm", "'/repo/$HOME;rm'"],
])("%s is typed as %s", (path, typed) => {
  expect(shellQuoted(path)).toBe(typed)
})
