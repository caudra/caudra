import { expect, test } from "bun:test"

import { binaryBytes } from "./bytes"

test("xterm's binary strings become one byte per character", () => {
  expect(binaryBytes("\x1b[M\xff")).toEqual(Uint8Array.from([0x1b, 0x5b, 0x4d, 0xff]))
})
