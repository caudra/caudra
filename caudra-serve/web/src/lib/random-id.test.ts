import { expect, test } from "bun:test"

import { randomId } from "@/lib/random-id"

const UUID_V4 = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/
const DRAWS = 100

test("a random id is a version 4 UUID without randomUUID, which an insecure origin lacks", () => {
  const randomUUID = crypto.randomUUID
  Object.defineProperty(crypto, "randomUUID", { value: undefined, configurable: true })
  try {
    const ids = Array.from({ length: DRAWS }, randomId)

    expect(ids.every((id) => UUID_V4.test(id))).toBe(true)
    expect(new Set(ids).size).toBe(DRAWS)
  } finally {
    Object.defineProperty(crypto, "randomUUID", { value: randomUUID, configurable: true })
  }
})
