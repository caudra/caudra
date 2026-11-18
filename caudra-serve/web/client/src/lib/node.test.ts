import { expect, test } from "bun:test"

import { nodeIdSchema, nodeOf, nodePrefix, SELF_NODE } from "@/lib/node"

const FINGERPRINT = "Zq3_-".repeat(8) + "abc"

test("a node's routes sit under its id, the server's own by default", () => {
  const linked = nodeIdSchema.parse(FINGERPRINT)

  expect(nodePrefix()).toBe("/api/n/self")
  expect(nodePrefix(SELF_NODE)).toBe("/api/n/self")
  expect(nodePrefix(linked)).toBe(`/api/n/${FINGERPRINT}`)
})

test.each(["", "Self", "a".repeat(42), "a".repeat(44), `${"a".repeat(42)}+`, `${"a".repeat(42)}/`, "self "])(
  "%p is no node id",
  (id) => {
    expect(nodeIdSchema.safeParse(id).success).toBe(false)
  }
)

test("what lists no node is on the server's own", () => {
  const linked = nodeIdSchema.parse(FINGERPRINT)

  expect(nodeOf(null)).toBe(SELF_NODE)
  expect(nodeOf({})).toBe(SELF_NODE)
  expect(nodeOf({ node: linked })).toBe(linked)
})
