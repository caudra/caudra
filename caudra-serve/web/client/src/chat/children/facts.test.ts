import { expect, test } from "bun:test"

import { childFacts, childUsage, stepKeys } from "@/chat/children/facts"
import { thinkingText, tokensText, toolCountText } from "@/chat/children/words"
import { emptySession, reduce } from "@/chat/reducer"
import { formatCost } from "@/chat/turn/facts"
import { NO_USAGE } from "@/chat/turns"
import type { Subagent } from "@/chat/types"

const CHILD: Subagent = { id: "child", label: "Read", state: "working", tokens: 200, activity: null, error: null }

test("the shown transcript counts only calls, even if the reported count lags", () => {
  const shown = reduce(emptySession(CHILD.id, null), [
    { type: "update", update: { sessionUpdate: "user_message_chunk", content: { type: "text", text: CHILD.label } } },
    { type: "update", update: { sessionUpdate: "tool_call", toolCallId: "read", title: "Read" } },
  ])
  const steps = stepKeys(shown)
  expect(steps).toHaveLength(1)
  expect(shown.entities[steps[0]].type).toBe("tool")
  expect(childFacts({ ...CHILD, thinking: "off" }, steps.length).filter(Boolean)).toEqual([toolCountText(1)])
  expect(childFacts({ ...CHILD, thinking: "high", toolCalls: 3 }, steps.length).filter(Boolean)).toEqual([thinkingText("high"), toolCountText(3)])
})

test("usage shows the larger token count but only a known price", () => {
  expect(childUsage(CHILD, { ...NO_USAGE, inputTokens: 100 }).filter(Boolean)).toEqual([tokensText(200)])
  expect(childUsage(CHILD, { ...NO_USAGE, inputTokens: 200, outputTokens: 30, priced: 1, costUsd: 0.001 })).toEqual([tokensText(230), formatCost(0.001)])
})
