import { expect, test } from "bun:test"
import type { SessionUpdate } from "@agentclientprotocol/sdk"

import { chatStory, effects, given, LOAD_SIDE_EFFECTS, loads, message, model, reconnects, says, selfReady, SESSION, staysPut, type ChatStep } from "@/chat/machine/fixtures"

const PLAN = "plan"
const BUILD = "build"
const IN_FORCE = { caudra: { inForce: BUILD } }

function switchedTo(mode: string, meta?: unknown): ChatStep[] {
  const update: SessionUpdate = { sessionUpdate: "current_mode_update", currentModeId: mode, ...(meta === undefined ? {} : { _meta: meta as Record<string, unknown> }) }
  return [says(SESSION, update), effects.ignore("ScheduleFlush"), message({ type: "FlushDue" })]
}

function inForce(expected: string | null): ChatStep {
  return model((current) => expect(current.sessions[SESSION]!.inForce).toBe(expected))
}

test("a mode update names the mode in force while the switch waits, and one without it says the switch took effect", () => {
  chatStory(given(), ...selfReady(), inForce(null), ...switchedTo(PLAN), inForce(null), ...switchedTo(PLAN, IN_FORCE), inForce(BUILD), ...switchedTo(PLAN), inForce(null))
})

test.each([
  ["names the mode in force keeps the waiting switch", IN_FORCE, BUILD],
  ["leaves it out clears what an earlier update said", undefined, null],
])("a load whose modes %s", (_, modesMeta, expected) => {
  chatStory(
    given(),
    ...selfReady(),
    ...switchedTo(PLAN, IN_FORCE),
    ...reconnects(),
    staysPut(SESSION),
    loads(SESSION, undefined, modesMeta),
    effects.ignore(...LOAD_SIDE_EFFECTS),
    inForce(expected)
  )
})
