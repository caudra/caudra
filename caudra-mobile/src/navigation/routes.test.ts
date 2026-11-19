import { expect, test } from "bun:test"

import { nodeIdSchema } from "@/lib/node"
import { pushTarget } from "@/push/route"
import { chatHref, INBOX_ROUTE, pushHref, SETTINGS_ROUTE } from "~/navigation/routes"

const NODE = nodeIdSchema.parse("n".repeat(43))
const SESSION = "ses_1"

test.each([
  ["a review push", "/inbox", INBOX_ROUTE],
  ["a session push", `/n/${NODE}/s/${SESSION}`, chatHref(NODE, SESSION)],
  ["a push without a target", "/settings", SETTINGS_ROUTE],
])("a tap on %s opens where it leads", (_, path, href) => {
  expect(pushHref(pushTarget(path))).toEqual(href)
})
