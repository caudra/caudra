import { expect, test } from "bun:test"

import { SESSION_IN_USE } from "@/chat/machine/loads"
import type { Msg } from "@/chat/machine/messages"
import {
  chatStory,
  DIR,
  effects,
  given,
  LOAD_SIDE_EFFECTS,
  loads,
  message,
  model,
  opens,
  REPLIED,
  reconnects,
  replays,
  SAID,
  SELF,
  SESSION,
  staysPut,
  transcript,
  type ChatStep,
} from "@/chat/machine/fixtures"

const INTERRUPTED = { main: true, tasks: ["task-1", "task-2"], resumed: true }
/** What a load answers once a restart cut a session off, which the host says once. */
const TOLD = { caudra: { interrupted: INTERRUPTED, interruptionOpen: true } }
/** What a load answers while what a restart cut off is still open. */
const STILL_OPEN = { caudra: { interruptionOpen: true } }
const FIRST = "first"
const WORKTREE = "/work/app.worktrees/login"
const HOLDER_PID = 4242
const IN_USE = "session is in use by another process"

/** Opens `SESSION` on the server's own node, up to its load, unanswered. */
function loading(): ChatStep[] {
  return [
    message({ type: "OpenedSession", listed: { id: SESSION, cwd: DIR, title: null }, placement: "retarget" }),
    effects.expect("ShowSession", { sessionId: SESSION }),
    opens(SELF),
    effects.ignore("SetServerFeatures"),
    staysPut(SESSION),
    effects.ignore("RefreshProjects"),
  ]
}

/** `SESSION` loaded with `meta`. */
function loaded(meta: unknown): ChatStep[] {
  return [...loading(), loads(SESSION, meta), effects.ignore(...LOAD_SIDE_EFFECTS)]
}

function shows(expected: typeof INTERRUPTED | null): ChatStep {
  return model((current) => expect(current.sessions[SESSION]!.interrupted).toEqual(expected))
}

function reloadWith(meta: unknown, turns: [string, string][] = [[SAID, REPLIED]]): ChatStep[] {
  return [...reconnects(), staysPut(SESSION), ...replays(SESSION, turns), loads(SESSION, meta), effects.ignore(...LOAD_SIDE_EFFECTS)]
}

const turnStarted: Msg = { type: "TurnStarted", key: SELF, channel: 1, sessionId: SESSION, promptId: "prompt-elsewhere" }
const interruptionEnded: Msg = { type: "InterruptionEnded", key: SELF, channel: 1, sessionId: SESSION }

test("the tab the host tells what a restart cut off says it through a reload while it is open, until its next prompt", () => {
  chatStory(given(), ...loaded(STILL_OPEN), shows(null))
  chatStory(
    given(),
    ...loaded(TOLD),
    shows(INTERRUPTED),
    ...reloadWith(STILL_OPEN),
    shows(INTERRUPTED),
    message({ type: "SentPrompt", sessionId: SESSION, promptId: "p1", messageId: "m1", text: FIRST, content: [{ type: "text", text: FIRST }] }),
    effects.expect("Send", { sessionId: SESSION }),
    model((current) => expect(current.sessions[SESSION]!.turn).not.toBeNull()),
    shows(null)
  )
})

test.each([
  ["a compaction shortened what it replays", [] as [string, string][], undefined],
  ["it replays as much as before", [[SAID, REPLIED]] as [string, string][], undefined],
  ["its open marker is malformed", [[SAID, REPLIED]] as [string, string][], { caudra: { interruptionOpen: "true" } }],
])("a reconnect whose load says nothing is open drops the notice of what a restart cut off, though %s", (_, turns, meta) => {
  chatStory(
    given(),
    ...loaded(TOLD),
    ...reloadWith(meta, turns),
    model((current) => expect(transcript(current)).toHaveLength(2 * turns.length)),
    shows(null)
  )
})

test.each<[string, ChatStep[]]>([
  ["a turn another tab starts", [message(turnStarted)]],
  ["a run that starts unprompted", [message(interruptionEnded), effects.expectExact([{ type: "ScheduleFlush" }]), message({ type: "FlushDue" })]],
])("%s ends the notice of what a restart cut off", (_, ended) => {
  chatStory(given(), ...loaded(TOLD), ...ended, shows(null))
})

test("the told tab shows no notice of what a restart cut off once another process holds the session", () => {
  chatStory(
    given(),
    ...loaded(TOLD),
    ...reconnects(),
    staysPut(SESSION),
    effects.ignore("RefreshProjects"),
    effects.resolve("Load", ({ restoration }) => ({ type: "LoadFailed", restoration, error: { code: SESSION_IN_USE, message: IN_USE } })),
    effects.resolve("FetchHolder", ({ restoration }) => ({ type: "HolderFound", restoration, holder: { pid: HOLDER_PID, takeOver: true } })),
    model((current) => expect(current.sessions[SESSION]!.readiness).toBe("held")),
    shows(null)
  )
})

test("the told tab shows no notice of what a restart cut off once a worktree removal closed the session", () => {
  chatStory(
    given(),
    ...loaded(TOLD),
    message({ type: "SessionClosed", key: SELF, channel: 1, sessionId: SESSION, worktree: WORKTREE }),
    effects.expectExact([{ type: "ScheduleFlush" }]),
    message({ type: "FlushDue" }),
    model((current) => expect(current.sessions[SESSION]!.readiness).toBe("closed")),
    shows(null)
  )
})

test.each([
  ["a turn that starts", turnStarted],
  ["a run that starts unprompted", interruptionEnded],
])("%s while the told load waits ends its notice", (_, ended) => {
  chatStory(
    given(),
    ...loading(),
    ...replays(),
    message(ended),
    effects.expect("Held", { sessionId: SESSION, count: 3 }),
    loads(SESSION, TOLD),
    effects.ignore(...LOAD_SIDE_EFFECTS),
    model((current) => expect(current.sessions[SESSION]!.readiness).toBe("ready")),
    shows(null)
  )
})
