import { expect, test } from "bun:test"

import { nodeIdSchema } from "@/lib/node"
import { pushTarget } from "@/push/route"
import type { HandoffSource } from "@/dispatch/handoff"
import { chatHref, handoffHref, handoffOf, INBOX_ROUTE, pushHref, queueHref, queuePlaceOf, SETTINGS_ROUTE, watchHref } from "~/navigation/routes"

const NODE = nodeIdSchema.parse("n".repeat(43))
const SESSION = "ses_1"

test("Watch names the hub commission, not its current session or machine", () => {
  const id = "com_01"
  expect(watchHref(id)).toEqual({ pathname: "/watch/[id]", params: { id } })
})

test.each([
  ["a review push", "/inbox", INBOX_ROUTE],
  ["a session push", `/n/${NODE}/s/${SESSION}`, chatHref(NODE, SESSION)],
  ["a push without a target", "/settings", SETTINGS_ROUTE],
])("a tap on %s opens where it leads", (_, path, href) => {
  expect(pushHref(pushTarget(path))).toEqual(href)
})

test("a handoff link carries its source to the new session screen", () => {
  const source: HandoffSource = { kind: "issue", place: { node: NODE, instance: "i-2", worktree: "main" }, connection: "github", key: "#7", repo: "team/app" }

  expect(handoffOf(handoffHref(source).params)).toEqual(source)
})

test.each([["no source", undefined], ["text that is not JSON", "{"], ["a source without its card", JSON.stringify({ kind: "card", place: { node: NODE, worktree: "main" } })]])(
  "a new session screen opened with %s hands nothing over",
  (_, handoff) => {
    expect(handoffOf({ handoff })).toBeUndefined()
  },
)

test("a queue link names the checkout it was made for", () => {
  const place = { node: NODE, instance: "i-2", worktree: "main" }

  expect(queuePlaceOf(queueHref(place).params)).toEqual(place)
})

test.each([
  ["a malformed machine", { node: "not a node", worktree: "main" }],
  ["no worktree", { node: NODE }],
  ["a repeated instance", { node: NODE, worktree: "main", instance: ["i-1", "i-2"] }],
])("a queue link with %s names no checkout", (_, params) => {
  expect(queuePlaceOf(params)).toBeUndefined()
})
