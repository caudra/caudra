import { expect, test } from "bun:test"

import { randomId } from "@/lib/random-id"
import { UUID_V4, insecureOrigin } from "@/test/insecure"

const DRAWS = 100

test("a random id is a version 4 UUID without randomUUID, which an insecure origin lacks", async () => {
  const ids = await insecureOrigin(() => Array.from({ length: DRAWS }, randomId))

  expect(ids.every((id) => UUID_V4.test(id))).toBe(true)
  expect(new Set(ids).size).toBe(DRAWS)
})
