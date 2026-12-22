import { expect, test } from "bun:test"

import { formatBytes } from "./bytes"

test.each([
  [16, false, "16 bytes"],
  [1536, false, "1.5 kB"],
  [3 * 1024 * 1024, false, "3 MB"],
  [1.25 * 1024 ** 3, false, "1.3 GB"],
  [1024, true, "+1 kB"],
  [-16, true, "-16 bytes"],
  [0, true, "0 bytes"],
])("%p bytes read as the largest unit they fill", (bytes, signed, expected) => {
  expect(formatBytes(bytes, signed)).toBe(expected)
})
