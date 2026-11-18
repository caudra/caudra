import { expect, test } from "bun:test"

import { addUsage, editTurns, lastKey, lastPrompt, lastTurn, NO_TURNS, NO_USAGE, transcriptKeys, turnKeys, turnsBefore, turnUsage, type Turns, type TurnsEdit, type UsageTotals } from "@/chat/turns"

const STARTED = 100
const ENDED = 900
const USED: UsageTotals = { ...NO_USAGE, inputTokens: 10, outputTokens: 4, costUsd: 0.25, priced: 1, reports: 1 }
const MODEL = "claude-test"

function edited(turns: Turns, edit: (turns: TurnsEdit) => void): Turns {
  const draft = editTurns(turns)
  edit(draft)
  return draft.done()
}

const turnsOf = (turns: Turns) => turns.order.map((id) => turns.byId[id])

/** Two turns: a finished one with a reply and a call, and one running with a reply. */
function conversation(): Turns {
  return edited(NO_TURNS, (turns) => {
    turns.begin("user:1", "running", STARTED)
    turns.append("agent:1")
    turns.append("tool:1")
    turns.end("finished", ENDED)
    turns.begin("user:2", "running", STARTED)
    turns.append("agent:2")
  })
}

test("a prompt starts a turn, and what follows joins it in the order it arrived", () => {
  const [first, second] = turnsOf(conversation())

  expect(first).toMatchObject({ prompt: "user:1", items: ["agent:1", "tool:1"], state: "finished", startedAt: STARTED, endedAt: ENDED })
  expect(second).toMatchObject({ prompt: "user:2", items: ["agent:2"], state: "running", startedAt: STARTED, endedAt: null })
  expect(turnKeys(first)).toEqual(["user:1", "agent:1", "tool:1"])
  expect(transcriptKeys(conversation())).toEqual(["user:1", "agent:1", "tool:1", "user:2", "agent:2"])
})

test("a prompt that arrives while a turn runs ends that turn as finished", () => {
  const turns = edited(NO_TURNS, (edit) => {
    edit.begin("user:1", "running", STARTED)
    edit.begin("user:2", "running", ENDED)
  })

  expect(turnsOf(turns).map(({ state, endedAt }) => [state, endedAt])).toEqual([["finished", ENDED], ["running", null]])
})

test("a replayed prompt starts a turn that reads as finished and has no times", () => {
  const [turn] = turnsOf(edited(NO_TURNS, (edit) => edit.begin("user:1", "finished", null)))

  expect(turn).toMatchObject({ state: "finished", startedAt: null, endedAt: null })
})

test("work no prompt started gets a turn of its own, and a run that starts with nothing shown waits for its prompt", () => {
  const unprompted = edited(NO_TURNS, (edit) => edit.append("agent:1"))
  const waiting = edited(NO_TURNS, (edit) => edit.run(STARTED))
  const prompted = edited(waiting, (edit) => edit.begin("user:1", "running", ENDED))

  expect(turnsOf(unprompted)).toMatchObject([{ prompt: null, items: ["agent:1"], state: "finished" }])
  expect(turnsOf(waiting)).toMatchObject([{ prompt: null, items: [], state: "running", startedAt: STARTED }])
  expect(turnsOf(prompted)).toMatchObject([{ prompt: "user:1", state: "running", startedAt: STARTED }])
  expect(prompted.order).toBe(waiting.order)
})

test("a run that starts after a turn's work starts a turn without a prompt, and one that starts on a fresh prompt runs that turn", () => {
  const ended = edited(conversation(), (edit) => edit.end("finished", ENDED))
  const again = edited(ended, (edit) => edit.run(STARTED))
  const fresh = edited(ended, (edit) => {
    edit.begin("user:3", "finished", null)
    edit.run(STARTED)
  })

  expect(again.order).toHaveLength(3)
  expect(lastTurn(again)).toMatchObject({ prompt: null, items: [], state: "running" })
  expect(fresh.order).toHaveLength(3)
  expect(lastTurn(fresh)).toMatchObject({ prompt: "user:3", state: "running", startedAt: STARTED })
})

test.each(["finished", "failed", "cancelled"] as const)("a running turn ends as %s once, and an ended one stays as it ended", (state) => {
  const ended = edited(conversation(), (edit) => edit.end(state, ENDED))
  const endedAgain = edited(ended, (edit) => edit.end("failed", ENDED + 1))

  expect(lastTurn(ended)).toMatchObject({ state, endedAt: ENDED })
  expect(endedAgain).toBe(ended)
})

test("usage adds up on the turn that holds the item, and an item no turn holds changes nothing", () => {
  const changes: UsageTotals[] = []
  const reported = edited(conversation(), (edit) => {
    edit.addUsage("agent:1", USED)
    edit.addUsage("tool:1", USED)
    changes.push(edit.addUsage("unknown", USED))
  })
  const [first, second] = turnsOf(reported)

  expect(first.usage).toEqual({ ...NO_USAGE, inputTokens: 20, outputTokens: 8, costUsd: 0.5, priced: 1, reports: 1 })
  expect(second.usage).toEqual(NO_USAGE)
  expect(changes).toEqual([NO_USAGE])
})

test("a change to one turn leaves every other turn, and an untouched list, the very same", () => {
  const before = conversation()
  const [first, second] = before.order
  const appended = edited(before, (edit) => edit.append("tool:2"))
  const touched = edited(before, (edit) => edit.touch("agent:2"))

  expect(edited(before, () => undefined)).toBe(before)
  expect(appended.byId[first]).toBe(before.byId[first])
  expect(appended.byId[second]).not.toBe(before.byId[second])
  expect(appended.order).toBe(before.order)
  expect(appended.revs[first]).toBe(before.revs[first])
  expect(appended.revs[second]).toBeGreaterThan(before.revs[second])
  expect(before.byId[second].items).toEqual(["agent:2"])
  expect(touched.byId).toBe(before.byId)
  expect(touched.revs[second]).toBeGreaterThan(before.revs[second])
  expect(touched.revs[first]).toBe(before.revs[first])
})

test("a turn counts once however many requests it made, priced only while each was", () => {
  const unpriced = { ...USED, costUsd: 0, priced: 0 }
  const changes: UsageTotals[] = []
  const turns = edited(conversation(), (edit) => {
    changes.push(edit.addUsage("agent:2", USED))
    changes.push(edit.addUsage("agent:2", unpriced))
  })

  expect(changes).toEqual([USED, { ...USED, costUsd: 0, priced: -1, reports: 0 }])
  expect(turnUsage(turnsOf(turns)[1])).toEqual({ ...addUsage(USED, USED), costUsd: USED.costUsd, priced: 0, reports: 1 })
})

test("a load's totals join the turn their prompt started, and a later load replaces them rather than adding", () => {
  const replayed = { usage: USED, durationMs: null, model: MODEL }
  const changes: UsageTotals[] = []
  const turns = edited(conversation(), (edit) => {
    changes.push(edit.replay("user:2", replayed))
    changes.push(edit.addUsage("agent:2", USED))
    changes.push(edit.replay("user:2", { ...replayed, durationMs: ENDED }))
    changes.push(edit.replay("agent:1", replayed))
  })
  const [first, second] = turnsOf(turns)
  const joined = { ...addUsage(USED, USED), reports: 1, priced: 1 }

  expect(changes).toEqual([USED, addUsage(joined, USED, -1), NO_USAGE, NO_USAGE])
  expect(turnUsage(second)).toEqual(joined)
  expect(second.replayed).toEqual({ ...replayed, durationMs: ENDED })
  expect(turnUsage(first)).toEqual(NO_USAGE)
})

test("the transcript's last item and last prompt are found from its end", () => {
  const turns = conversation()
  const promptless = edited(edited(turns, (edit) => edit.end("finished", ENDED)), (edit) => edit.run(STARTED))

  expect(lastKey(turns)).toBe("agent:2")
  expect(lastKey(edited(NO_TURNS, (edit) => edit.begin("user:1", "running", STARTED)))).toBe("user:1")
  expect(lastKey(NO_TURNS)).toBeNull()
  expect(lastPrompt(promptless)).toBe("user:2")
  expect(lastPrompt(NO_TURNS)).toBeNull()
})

test("the turns before a prompt keep their identity and drop everything from that prompt on", () => {
  const turns = conversation()
  const before = turnsBefore(turns, "user:2")!

  expect(before.order).toEqual([turns.order[0]])
  expect(before.byId[turns.order[0]]).toBe(turns.byId[turns.order[0]])
  expect(Object.keys(before.owner)).toEqual(["user:1", "agent:1", "tool:1"])
  expect(turnsBefore(turns, "agent:2")).toBeNull()
  expect(turnsBefore(turns, "unknown")).toBeNull()
  expect(edited(before, (edit) => edit.begin("user:3", "running", STARTED)).order.at(-1)).not.toBe(turns.order[1])
})
