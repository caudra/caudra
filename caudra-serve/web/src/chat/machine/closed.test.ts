import { expect, test } from "bun:test"

import {
  chatStory,
  effects,
  given,
  LOAD_SIDE_EFFECTS,
  loads,
  message,
  model,
  reconnects,
  SELF,
  selfReady,
  SESSION,
  type ChatStep,
} from "@/chat/machine/fixtures"

const WORKTREE = "/work/app.worktrees/login"
const MOVED = "/work/app"
const NOT_SAVED = "there is no saved session s1"
const FIRST = "first"

const prompted = message({ type: "SentPrompt", sessionId: SESSION, promptId: "p1", messageId: "m1", text: FIRST, content: [{ type: "text", text: FIRST }] })
const reopened = message({ type: "ClickedReopen", sessionId: SESSION })

/** `SESSION`, started in `WORKTREE`, which the server closed for that worktree's removal. */
function closed(): ChatStep[] {
  return [
    ...selfReady(SESSION, WORKTREE),
    message({ type: "SessionClosed", key: SELF, channel: 1, sessionId: SESSION, worktree: WORKTREE }),
    effects.expectExact([{ type: "ScheduleFlush" }]),
    message({ type: "FlushDue" }),
  ]
}

/** Answers where the server moved `SESSION` with `cwd`, null for where the page has it. */
function placed(cwd: string | null): ChatStep {
  return effects.resolve("AskWhereReopened", () => ({ type: "ReopenPlaced", sessionId: SESSION, cwd }))
}

test("a session the server closed says why and takes no prompt until reopened", () => {
  chatStory(
    given(),
    ...closed(),
    model((current) => expect(current.sessions[SESSION]).toMatchObject({ readiness: "closed", closedFor: WORKTREE })),
    prompted,
    effects.none()
  )
})

test.each([
  ["Reopen", reopened, []],
  ["the stale listed row", message({ type: "OpenedSession", listed: { id: SESSION, cwd: WORKTREE, title: null }, placement: "retarget" }), [effects.expect("ShowSession"), effects.expect("ShowSession")]],
])("%s loads a closed session where the server moved it, never where the listing still says", (_, reopen, routed) => {
  chatStory(
    given(),
    ...closed(),
    reopen,
    reopen,
    ...routed,
    model((current) => expect(current.sessions[SESSION]!.readiness).toBe("closed")),
    effects.expectNo("Load"),
    effects.resolve("AskWhereReopened", () => ({ type: "ReopenPlaced", sessionId: SESSION, cwd: MOVED }), { target: { node: SELF }, sessionId: SESSION }),
    effects.expectNo("AskWhereReopened"),
    effects.ignore("RefreshSessions", "RefreshProjects"),
    loads(SESSION),
    effects.ignore(...LOAD_SIDE_EFFECTS),
    effects.none(),
    model((current) => expect(current.sessions[SESSION]).toMatchObject({ readiness: "ready", cwd: MOVED, closedFor: null })),
    prompted,
    effects.expect("Send", { sessionId: SESSION })
  )
})

test("a reconnect while the server is asked where a closed session moved loads it only from there", () => {
  chatStory(
    given(),
    ...closed(),
    reopened,
    ...reconnects(),
    effects.expectNo("AskDirectory"),
    effects.expectNo("Load"),
    placed(MOVED),
    effects.ignore("RefreshSessions", "RefreshProjects"),
    effects.expectExact([expect.objectContaining({ type: "Load", sessionId: SESSION, cwd: MOVED, channel: 2 })])
  )
})

test("a closed session the server cannot place says why, stays closed, and reopens on asking again", () => {
  chatStory(
    given(),
    ...closed(),
    reopened,
    effects.resolve("AskWhereReopened", () => ({ type: "ReopenFailed", sessionId: SESSION, error: { message: NOT_SAVED } })),
    effects.none(),
    model((current) => {
      expect(current.sessions[SESSION]).toMatchObject({ readiness: "closed", failure: NOT_SAVED })
      expect(current.activeSessionId).toBe(SESSION)
    }),
    reopened,
    placed(MOVED),
    effects.ignore("RefreshSessions", "RefreshProjects"),
    effects.expect("Load", { sessionId: SESSION, cwd: MOVED }),
    model((current) => expect(current.sessions[SESSION]!.failure).toBeNull())
  )
})

test("Reopen loads a closed session in a remote workspace where the page has it", () => {
  chatStory(
    given(),
    ...closed(),
    reopened,
    placed(null),
    effects.ignore("RefreshSessions", "RefreshProjects"),
    effects.expectExact([expect.objectContaining({ type: "Load", sessionId: SESSION, cwd: WORKTREE })]),
    model((current) => expect(current.sessions[SESSION]!.cwd).toBe(WORKTREE))
  )
})
