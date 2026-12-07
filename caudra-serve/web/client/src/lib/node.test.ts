import { expect, test } from "bun:test"

import { canonicalNodePath, framePath, nodeIdSchema, nodeOf, nodePrefix, SELF_NODE, shortNodeId } from "@/lib/node"
import { canonicalNodeKey, legacyNodeId, parseNodeId } from "@/lib/node-id"
import { testNodeId } from "@/test/ids"

const FINGERPRINT = "aLRxlCJBsQD_nG7nv3s6O5meCw9QWEyLt6OaKRAMFo0"
const NODE_ID = "node_38phrs88j1p40fz73ewyzqpehv"
const SHORT_NODE_ID = "node_38phrs88…"
const LINKED = testNodeId("linked")

test("a node's routes sit under its id, the server's own by default", () => {
  expect(nodePrefix()).toBe("/api/n/self")
  expect(nodePrefix(SELF_NODE)).toBe("/api/n/self")
  expect(nodePrefix(LINKED)).toBe(`/api/n/${LINKED}`)
})

test("a node's frame content sits under its id beside its routes", () => {
  expect(framePath(`${nodePrefix()}/media/hash/frame`)).toBe("/f/self/media/hash/frame")
  expect(framePath(`${nodePrefix(LINKED)}/worktrees/w/play`)).toBe(`/f/${LINKED}/worktrees/w/play`)
  expect(framePath("/api/nodes")).toBe("/api/nodes")
})

test.each([
  ["a key saved under a fingerprint", `${FINGERPRINT}/web%2Fapp`, `${NODE_ID}/web%2Fapp`],
  ["a key saved under a node id", `${NODE_ID}/web%2Fapp`, `${NODE_ID}/web%2Fapp`],
  ["a key of the server's own", "self/web%2Fapp", "self/web%2Fapp"],
  ["a key that names no node", FINGERPRINT, FINGERPRINT],
])("%s names its node by its node id", (_, key, kept) => {
  expect(canonicalNodeKey(key)).toBe(kept)
})

test.each([
  ["a node's path saved under a fingerprint", `/api/n/${FINGERPRINT}/projects/p/sessions`, `${nodePrefix(nodeIdSchema.parse(NODE_ID))}/projects/p/sessions`],
  ["the server's own path", `${nodePrefix()}/projects/p/sessions`, `${nodePrefix()}/projects/p/sessions`],
  ["a path under no node", `/api/nodes/${FINGERPRINT}/x`, `/api/nodes/${FINGERPRINT}/x`],
])("%s names its node by its node id", (_, path, kept) => {
  expect(canonicalNodePath(path)).toBe(kept)
})

test("a key fingerprint stands for the node id of its first 16 bytes", () => {
  expect(legacyNodeId(FINGERPRINT)).toBe(NODE_ID)
})

test.each([
  ["a node id", NODE_ID, NODE_ID],
  ["the key fingerprint ids once were", FINGERPRINT, NODE_ID],
  ["the server's own", "self", "self"],
  ["a test node id", LINKED, LINKED],
])("%s parses to the one form the page keeps", (_, id, kept) => {
  expect<string>(nodeIdSchema.parse(id)).toBe(kept)
  expect<string | null>(parseNodeId(id)).toBe(kept)
})

test.each([
  "",
  "Self",
  "self ",
  "a".repeat(42),
  "a".repeat(44),
  `${"a".repeat(42)}+`,
  `${"a".repeat(42)}/`,
  `${FINGERPRINT.slice(0, 42)}1`,
  NODE_ID.toUpperCase(),
  `ses_${NODE_ID.slice("node_".length)}`,
  `node_8${NODE_ID.slice("node_".length + 1)}`,
  `node_${NODE_ID.slice("node_".length, -1)}i`,
  `${NODE_ID}0`,
])("%p is no node id", (id) => {
  expect(nodeIdSchema.safeParse(id).success).toBe(false)
  expect(parseNodeId(id)).toBeNull()
})

test.each([
  [NODE_ID, SHORT_NODE_ID],
  [FINGERPRINT, SHORT_NODE_ID],
  ["self", "self"],
])("%p reads short as %p", (id, short) => {
  expect(shortNodeId(id)).toBe(short)
})

test("what lists no node is on the server's own", () => {
  expect(nodeOf(null)).toBe(SELF_NODE)
  expect(nodeOf({})).toBe(SELF_NODE)
  expect(nodeOf({ node: LINKED })).toBe(LINKED)
})
