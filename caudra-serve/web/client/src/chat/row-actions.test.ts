import { expect, test } from "bun:test"

import { FORK_FEATURE, RETRY_FEATURE, REWIND_FEATURE } from "@/acp/composer"
import { REVERT_AT_FEATURE, REVERT_FEATURE, UNREVERT_FEATURE } from "@/acp/controls"
import { forkPoint, offersActions, revertText, rowActions, type RowAction } from "@/chat/row-actions"
import type { MessageItem } from "@/chat/types"

const MESSAGE = "msg_01h455vb4pex5vsknk084sn02q"
const PROMPT: MessageItem = { type: "message", key: `user:${MESSAGE}`, role: "user", text: "Fix the test" }
const REPLY: MessageItem = { ...PROMPT, key: `agent:${MESSAGE}`, role: "agent" }
const ALL = [REVERT_AT_FEATURE, REVERT_FEATURE, FORK_FEATURE, REWIND_FEATURE, RETRY_FEATURE, UNREVERT_FEATURE]
const READY = { features: ALL, ready: true, canFork: true, last: true, nested: false, pending: false }
const UNDO_WARNING = "You can undo it until another prompt starts."

test.each<[string, MessageItem, Partial<Parameters<typeof rowActions>[1]>, RowAction[]]>([
  ["the last prompt of an idle session", PROMPT, {}, ["cite", "edit", "retry", "forkBefore", "revert"]],
  ["an earlier prompt", PROMPT, { last: false }, ["cite", "edit", "forkBefore", "revert"]],
  ["a prompt while the session works", PROMPT, { ready: false }, ["cite", "forkBefore"]],
  ["a reply", REPLY, {}, ["cite", "fork", "revert"]],
  ["a reply with a revert to undo", REPLY, { pending: true }, ["cite", "undo", "fork", "revert"]],
  ["a prompt without the session's features", PROMPT, { features: [] }, ["cite"]],
  ["a row of a child's conversation", PROMPT, { nested: true }, []],
  ["a row of a side thread", PROMPT, { side: true, nested: true, pending: true }, ["cite"]],
])("%s offers its actions", (_, item, options, actions) => {
  expect(rowActions(item, { ...READY, ...options })).toEqual(actions)
})

test.each<[string, string[], boolean]>([
  ["revert alone, which needs a revert at any row", [REVERT_FEATURE], false],
  ["revert at any row", [REVERT_FEATURE, REVERT_AT_FEATURE], true],
  ["retry", [RETRY_FEATURE], true],
  ["only the undo of a revert", [UNREVERT_FEATURE], false],
])("a prompt in a session that lists %s offers actions: %s", (_, features, offered) => {
  expect(offersActions(PROMPT, features)).toBe(offered)
})

test("a fork starts at the message where the session cannot fork at any row", () => {
  const anchor = { messageId: MESSAGE, role: "user" as const }
  expect(forkPoint(anchor, ALL)).toEqual(anchor)
  expect(forkPoint(anchor, [FORK_FEATURE])).toBe(MESSAGE)
  expect(forkPoint({ toolCallId: "call-1" }, [FORK_FEATURE])).toBeNull()
})

test("a revert says it can be undone only where the session can", () => {
  expect(revertText(true, true)).toContain(UNDO_WARNING)
  expect(revertText(true, false)).not.toContain(UNDO_WARNING)
})
