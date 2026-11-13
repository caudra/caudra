import { expect, test } from "bun:test"
import { readFileSync } from "node:fs"

import { subagentReport, type SubagentReport } from "@/acp/meta"
import { askerName, childAsking } from "@/chat/children/standing"
import { itOrSubagentOf, subagentOf } from "@/chat/children/words"
import { chatStory, effects, given, message, SELF, selfReady, SESSION, type ChatStep } from "@/chat/machine/fixtures"
import type { Ask } from "@/chat/types"

const FIXTURES = new URL("../../acp/fixtures/", import.meta.url)
const DELEGATOR = "task_a"
const NESTED = "task_b"
const SIBLING = "task_c"

function frame<Params = Record<string, unknown>>(name: string): { id?: string; method: string; params: Params } {
  return JSON.parse(readFileSync(new URL(name, FIXTURES), "utf8"))
}

const DELEGATOR_SPAWNED = subagentReport(frame("subagent-spawned-first-level.json").params)!
const NESTED_SPAWNED = subagentReport(frame("subagent-spawned-nested.json").params)!
const DELEGATOR_FINISHED = subagentReport(frame("subagent-finished.json").params)!
const SIBLING_SPAWNED: SubagentReport = { ...NESTED_SPAWNED, subagentId: SIBLING, childSessionId: `${SESSION}/${SIBLING}`, label: "test the change" }
const UNDER_NESTED: SubagentReport = { ...SIBLING_SPAWNED, parentSessionId: NESTED_SPAWNED.childSessionId, parentToolCallId: "call_12" }
type Permission = Extract<Ask, { kind: "permission" }>
const asked = frame<{ sessionId: string } & Pick<Permission, "toolCall" | "options">>("request-permission-root-fallback.json")
const FALLBACK: Ask = { kind: "permission", requestId: asked.id!, toolCall: asked.params.toolCall, options: asked.params.options, replaced: false }

function reports(report: SubagentReport): ChatStep {
  return message({ type: "ReceivedSubagent", key: SELF, channel: 1, report })
}

test.each<[string, SubagentReport[], string, Record<string, boolean>]>([
  ["names the one child still working under a delegator that ended, and flags its card", [DELEGATOR_FINISHED], NESTED_SPAWNED.label!, { [DELEGATOR]: true, [NESTED]: true }],
  ["says only that a subagent of the delegator asked when two still work under it", [SIBLING_SPAWNED, DELEGATOR_FINISHED], subagentOf(DELEGATOR_SPAWNED.label!), { [NESTED]: false, [SIBLING]: false }],
  ["names the delegator while it works, as the ask can be its own", [], DELEGATOR_SPAWNED.label!, { [DELEGATOR]: true, [NESTED]: false }],
  ["says the delegator or a subagent of it when either can have asked", [UNDER_NESTED, { ...DELEGATOR_FINISHED, subagentId: NESTED }], itOrSubagentOf(DELEGATOR_SPAWNED.label!), { [SIBLING]: false }],
])("a fallback ask at the root's call %s", (_name, after, asker, flagged) => {
  const current = chatStory(
    given(),
    ...selfReady(),
    reports(DELEGATOR_SPAWNED),
    reports(NESTED_SPAWNED),
    ...after.map(reports),
    message({ type: "AskArrived", key: SELF, channel: 1, sessionId: asked.params.sessionId, ask: FALLBACK }),
    message({ type: "FlushDue" }),
    effects.ignore()
  )
  const session = current.sessions[SESSION]!

  expect(askerName(session.subagents, session.asks[0])).toBe(asker)
  expect(Object.fromEntries(Object.keys(flagged).map((id) => [id, childAsking(session, id)]))).toEqual(flagged)
})
