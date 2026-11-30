import { expect, test } from "bun:test"

import { childFacts, childUsage } from "@/chat/children/facts"
import { thinkingText, tokensText, toolCountText } from "@/chat/children/words"
import { formatCost } from "@/chat/turn/facts"
import { NO_USAGE } from "@/chat/turns"
import type { Subagent } from "@/chat/types"

const CHILD: Subagent = { id: "child", label: "Read", state: "working", tokens: 200, activity: null, error: null }

test("the call count is the larger of the reported count and the calls shown", () => {
  expect(childFacts({ ...CHILD, thinking: "off" }, 1).filter(Boolean)).toEqual([toolCountText(1)])
  expect(childFacts({ ...CHILD, thinking: "high", toolCalls: 3 }, 1).filter(Boolean)).toEqual([thinkingText("high"), toolCountText(3)])
})

test("usage shows the larger token count but only a known price", () => {
  expect(childUsage(CHILD, { ...NO_USAGE, inputTokens: 100 }).filter(Boolean)).toEqual([tokensText(200)])
  expect(childUsage(CHILD, { ...NO_USAGE, inputTokens: 200, outputTokens: 30, priced: 1, costUsd: 0.001 })).toEqual([tokensText(230), formatCost(0.001)])
})
