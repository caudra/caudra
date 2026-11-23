import { expect, test } from "bun:test"

import { nodeIdSchema } from "@/lib/node"
import { lastScreenHref, parseLastScreen, type LastScreen } from "~/navigation/last-screen"
import { chatHref, terminalHref } from "~/navigation/routes"

const NODE = nodeIdSchema.parse("n".repeat(43))
const SERVER = "server-1"
const SESSION = "ses_1"
const TERMINAL = 3
const CHAT: LastScreen = { server: SERVER, kind: "chat", node: NODE, session: SESSION }
const SHELL: LastScreen = { server: SERVER, kind: "terminal", node: NODE, id: TERMINAL }

test.each([
  ["a chat", CHAT, chatHref(NODE, SESSION)],
  ["a terminal", SHELL, terminalHref(NODE, TERMINAL)],
])("%s reads back as saved and reopens its own screen", (_, screen, href) => {
  expect(parseLastScreen(JSON.stringify(screen))).toEqual(screen)
  expect(lastScreenHref(screen)).toEqual(href)
})

test.each([
  ["nothing saved", null],
  ["text that is not JSON", "{"],
  ["an unknown kind", JSON.stringify({ ...CHAT, kind: "files" })],
  ["a malformed node", JSON.stringify({ ...CHAT, node: "short" })],
  ["a fractional terminal id", JSON.stringify({ ...SHELL, id: 1.5 })],
  ["a chat without its session", JSON.stringify({ server: SERVER, kind: "chat", node: NODE })],
])("%s reopens nothing", (_, text) => {
  expect(parseLastScreen(text)).toBeNull()
})
