import { expect, test } from "bun:test"

import { ACTION_LOG_FLAG, ACTION_LOG_GLOBAL, ActionLog, actionLogEnabled, exposeActionLog, summarize } from "@/lib/action-log"

const SECRET = "the prompt nobody else should read"
const SESSION = "s1"

test("a summary keeps ids and kinds, and never what was written or returned", () => {
  const sent = summarize({
    type: "Send",
    key: "self",
    channel: 2,
    sessionId: SESSION,
    promptId: "p1",
    messageId: "m1",
    steer: false,
    content: [{ type: "text", text: SECRET }],
  } as { type: string })
  const chunk = summarize({
    type: "ReceivedUpdate",
    sessionId: SESSION,
    update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: SECRET } },
  } as { type: string })
  const failed = summarize({ type: "LoadFailed", restoration: 4, error: { message: SECRET, code: -32003, data: SECRET } } as { type: string })
  const timer = summarize({ type: "StartTimer", id: "backoff:4", ms: 250, then: { type: "BackoffElapsed", restoration: 4 } } as { type: string })

  expect(sent).toEqual({ type: "Send", key: "self", channel: 2, sessionId: SESSION, promptId: "p1", messageId: "m1", steer: false })
  expect(chunk).toEqual({ type: "ReceivedUpdate", sessionId: SESSION, sessionUpdate: "agent_message_chunk" })
  expect(failed).toEqual({ type: "LoadFailed", restoration: 4, code: -32003 })
  expect(timer).toEqual({ type: "StartTimer", id: "backoff:4", ms: 250, then: { type: "BackoffElapsed", restoration: 4 } })
  expect(JSON.stringify([sent, chunk, failed, timer])).not.toContain(SECRET)
})

test("the log keeps the newest entries, oldest first, once it wraps", () => {
  const log = new ActionLog(3)
  for (let index = 1; index <= 5; index++) log.record({ type: `M${index}` }, [{ type: `E${index}` }], index * 10)

  expect(log.entries().map((entry) => [entry.seq, entry.msg.type, entry.effects[0]!.type, entry.at])).toEqual([
    [3, "M3", "E3", 30],
    [4, "M4", "E4", 40],
    [5, "M5", "E5", 50],
  ])
  expect(log.since(4).map((entry) => entry.seq)).toEqual([5])
  log.clear()
  expect(log.entries()).toEqual([])
  log.record({ type: "M6" }, [], 60)
  expect(log.entries().map((entry) => entry.seq)).toEqual([6])
})

test.each([
  [false, null, false],
  [false, "1", true],
  [false, "0", false],
  [true, null, true],
])("the log is kept in dev %p with the flag %p: %p", (dev, flag, kept) => {
  expect(actionLogEnabled({ getItem: (key) => (key === ACTION_LOG_FLAG ? flag : null) }, dev)).toBe(kept)
})

test("storage that refuses keeps no log", () => {
  const refusing = {
    getItem: (): string | null => {
      throw new Error("storage is off")
    },
  }

  expect(actionLogEnabled(refusing, false)).toBe(false)
})

test("an exposed log reads the entries as they come", () => {
  const log = new ActionLog()
  const host: Record<string, unknown> = {}
  exposeActionLog(host, log)
  log.record({ type: "FlushDue" }, [], 1)

  const exposed = host[ACTION_LOG_GLOBAL] as { entries: () => unknown[] }
  expect(exposed.entries()).toEqual([{ seq: 1, at: 1, msg: { type: "FlushDue" }, effects: [] }])
})
