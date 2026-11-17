import type { SessionUpdate } from "@agentclientprotocol/sdk"
import { expect, test } from "bun:test"

import { emptySession } from "@/chat/reducer"
import { SESSION_IN_USE } from "@/chat/machine/loads"
import type { ChatModel } from "@/chat/machine/model"
import {
  ASKED,
  chatStory,
  DIR,
  effects,
  given,
  heldBy,
  INSTANCE,
  instanceRow,
  LINKED,
  LINKED_KEY,
  linkedNode,
  listing,
  LOAD_SIDE_EFFECTS,
  loads,
  message,
  model,
  opens,
  permission,
  SECOND_INSTANCE,
  SECOND_SESSION,
  SELF,
  selfReady,
  SESSION,
  staysPut,
  transcript,
  world,
  type ChatStep,
} from "@/chat/machine/fixtures"

const LINKED_LISTING = { nodeListing: listing(linkedNode()) }
const OWNED = { statuses: { [SESSION]: heldBy(SESSION, LINKED, INSTANCE) } }
const HOLDER_PID = 4242
const IN_USE = "session is in use by another process"
const REFUSED = "still sending an earlier replay"
const HOST_REFUSED = -32004
const FIRST = "first"
const OTHER = "s9"

const prompted = message({ type: "SentPrompt", sessionId: SESSION, promptId: "p1", messageId: "m1", text: FIRST, content: [{ type: "text", text: FIRST }] })

function refused(key: string, code: number, text: string): ChatStep {
  return effects.resolve("Load", ({ restoration }) => ({ type: "LoadFailed", restoration, error: { code, message: text } }), { key, sessionId: SESSION })
}

/** Opens `SESSION` on the server's own node, up to its load there, unanswered. */
function selfLoading(): ChatStep[] {
  return [
    message({ type: "OpenedSession", listed: { id: SESSION, cwd: DIR, title: null }, placement: "retarget" }),
    effects.expect("ShowSession"),
    opens(SELF),
    effects.ignore("SetServerFeatures"),
    staysPut(SESSION),
    effects.ignore("RefreshProjects"),
  ]
}

/** The linked owner's socket opens and loads `SESSION`, unanswered. */
function linkedLoading(): ChatStep[] {
  return [opens(LINKED_KEY), staysPut(SESSION), effects.ignore("RefreshProjects")]
}

/** The linked owner's socket opens and loads `SESSION` to ready. */
function linkedLoads(): ChatStep[] {
  return [...linkedLoading(), loads(SESSION), effects.ignore(...LOAD_SIDE_EFFECTS)]
}

/** A failed linked session needs its socket no longer, and nothing else happens. */
const unwanted = [effects.expect("CloseSocket", { key: LINKED_KEY }), effects.expect("AbortDirectories", { key: LINKED_KEY }), effects.none()]

const onOwner = model((current) => expect(current.sessions[SESSION]).toMatchObject({ node: LINKED, instance: INSTANCE, blockedBy: null, readiness: "ready" }))

test.each([false, true])("a linked owner overrides a self listing, including an in-flight held refusal (%s)", (late) => {
  const openedOnSelf = message({ type: "OpenedSession", listed: { id: SESSION, cwd: DIR, title: null, node: SELF, instance: SECOND_INSTANCE }, placement: "retarget" })
  const routed: ChatStep[] = late
    ? [
        openedOnSelf,
        effects.expect("ShowSession"),
        opens(SELF),
        effects.ignore("SetServerFeatures"),
        staysPut(SESSION),
        effects.ignore("RefreshProjects"),
        world(OWNED),
        effects.expect("ShowSession"),
        refused(SELF, SESSION_IN_USE, IN_USE),
        effects.expectNo("FetchHolder"),
      ]
    : [world(OWNED), effects.none(), openedOnSelf, effects.expect("ShowSession")]
  chatStory(
    given({}, LINKED_LISTING),
    ...routed,
    ...linkedLoads(),
    onOwner,
    effects.none(),
    prompted,
    effects.expectExact([expect.objectContaining({ type: "Send", key: LINKED_KEY, sessionId: SESSION })])
  )
})

test("a linked owner arriving during the holder lookup supersedes the held notice", () => {
  chatStory(
    given({}, LINKED_LISTING),
    ...selfLoading(),
    refused(SELF, SESSION_IN_USE, IN_USE),
    world(OWNED),
    effects.expect("ShowSession"),
    effects.resolve("FetchHolder", ({ restoration }) => ({ type: "HolderFound", restoration, holder: { pid: HOLDER_PID, takeOver: true } })),
    model((current) => expect(current.sessions[SESSION]).toMatchObject({ readiness: "loading", blockedBy: null })),
    ...linkedLoads(),
    onOwner
  )
})

test("a linked owner's held refusal never offers Move to server", () => {
  chatStory(
    given({}, { ...LINKED_LISTING, ...OWNED }),
    message({ type: "OpenedSession", listed: { id: SESSION, cwd: DIR, title: null, node: SELF }, placement: "retarget" }),
    effects.expect("ShowSession"),
    ...linkedLoading(),
    refused(LINKED_KEY, SESSION_IN_USE, IN_USE),
    ...unwanted,
    model((current) => {
      expect(current.sessions[SESSION]).toMatchObject({ readiness: "failed", blockedBy: null })
      expect(current.sessions[SESSION]!.failure).toContain(IN_USE)
    })
  )
})

test("a selected host's refusal does not open another instance", () => {
  chatStory(
    given({}, { nodeListing: listing(linkedNode([instanceRow(INSTANCE), instanceRow(SECOND_INSTANCE)])) }),
    message({ type: "OpenedSession", listed: { id: SESSION, cwd: DIR, title: null, node: LINKED, instance: INSTANCE }, placement: "retarget" }),
    effects.expect("ShowSession"),
    ...linkedLoading(),
    refused(LINKED_KEY, HOST_REFUSED, REFUSED),
    ...unwanted,
    model((current) => {
      expect(current.sessions[SESSION]!.readiness).toBe("failed")
      expect(current.sessions[SESSION]!.failure).toContain(REFUSED)
    })
  )
})

test("the first status snapshot routes a restored tab to its owner before nodes are listed", () => {
  chatStory(
    given({ sessions: { [SESSION]: emptySession(SESSION, DIR) }, activeSessionId: SESSION }),
    world(OWNED),
    effects.expect("ShowSession"),
    model((current) => expect(Object.keys(current.links)).toEqual([LINKED_KEY])),
    ...linkedLoads(),
    onOwner
  )
})

const CHILD = "tsk_find-the-callers"
const CHILD_SESSION = `${SESSION}/${CHILD}`
const FOUND = "Found one caller."

/** What the instance at `key` says on `SESSION`'s child session, over its current socket. */
function childSays(key: string, update: SessionUpdate = { sessionUpdate: "agent_message_chunk", content: { type: "text", text: FOUND }, messageId: "child-reply" }): ChatStep {
  return (run) => message({ type: "ReceivedUpdate", key, channel: run.model.links[key]!.channel!, sessionId: CHILD_SESSION, update })(run)
}

function childAsks(key: string): ChatStep {
  const ask = { ...permission(), toolCall: { toolCallId: "child-read", title: "Run native tool guarded_mock", _meta: { caudra: { subagentId: CHILD } } } }
  return (run) => message({ type: "AskArrived", key, channel: run.model.links[key]!.channel!, sessionId: CHILD_SESSION, ask })(run)
}

const flushed: ChatStep[] = [effects.ignore("ScheduleFlush"), message({ type: "FlushDue" })]

/** `SESSION` shown on the linked owner and `SECOND_SESSION` on the server's own node, both loaded. */
function twoOwners(): ChatStep[] {
  return [
    ...selfReady(SECOND_SESSION),
    message({ type: "OpenedSession", listed: { id: SESSION, cwd: DIR, title: null, node: LINKED, instance: INSTANCE }, placement: "retarget" }),
    effects.expect("ShowSession", { sessionId: SESSION }),
    ...linkedLoads(),
    onOwner,
  ]
}

function childText(current: ChatModel): string | undefined {
  const reply = current.sessions[SESSION]?.childConversations[CHILD]?.shown.entities["agent:child-reply"]
  return reply?.type === "message" ? reply.text : undefined
}

test("a child session's frames reach its parent's conversation for that child, from the parent's owner alone", () => {
  chatStory(
    given({}, LINKED_LISTING),
    ...twoOwners(),
    childSays(SELF),
    childSays(LINKED_KEY),
    ...flushed,
    effects.none(),
    model((current) => {
      expect(childText(current)).toBe(FOUND)
      expect(current.sessions[CHILD_SESSION]).toBeUndefined()
      expect(current.sessions[SECOND_SESSION]!.childConversations).toEqual({})
    })
  )
})

test("a child's ask waits in its parent's seat, named for the child, and not in the parent's timeline", () => {
  chatStory(
    given({}, LINKED_LISTING),
    ...twoOwners(),
    childAsks(LINKED_KEY),
    effects.ignore("ScheduleFlush"),
    model((current) => {
      const parent = current.sessions[SESSION]!
      expect(parent.asks).toEqual([expect.objectContaining({ requestId: `${LINKED_KEY}:${ASKED}`, childSessionId: CHILD_SESSION })])
      expect(transcript(current)).toEqual([])
      expect(current.pendingAsks[`${LINKED_KEY}:${ASKED}`]?.sessionId).toBe(SESSION)
    })
  )
})

test("a child first heard of while its parent loads is read from its saved pages once the load is in", () => {
  chatStory(
    given({}, LINKED_LISTING),
    message({ type: "OpenedSession", listed: { id: SESSION, cwd: DIR, title: null, node: LINKED, instance: INSTANCE }, placement: "retarget" }),
    effects.expect("ShowSession", { sessionId: SESSION }),
    ...linkedLoading(),
    (run) => message({ type: "ReceivedSubagent", key: LINKED_KEY, channel: run.model.links[LINKED_KEY]!.channel!, report: { sessionId: SESSION, subagentId: CHILD, childSessionId: CHILD_SESSION, parentToolCallId: "first-child" } })(run),
    effects.ignore("Held"),
    loads(SESSION),
    effects.ignore(...LOAD_SIDE_EFFECTS),
    effects.expect("ReadChildPage", { key: LINKED_KEY, sessionId: SESSION, subagentId: CHILD, read: { position: "end", have: [] } }),
    model((current) => expect(current.sessions[SESSION]!.delegations).toEqual({ "first-child": CHILD }))
  )
})

test("a session loaded beside the shown one follows its owner in the background", () => {
  chatStory(
    given({ sessions: { [SESSION]: emptySession(SESSION, DIR), [OTHER]: emptySession(OTHER, DIR) }, activeSessionId: OTHER }),
    world(OWNED),
    effects.expectNo("ShowSession"),
    effects.expect("OpenSocket", { key: SELF }),
    model((current) => {
      expect(current.activeSessionId).toBe(OTHER)
      expect(Object.keys(current.links)).toContain(LINKED_KEY)
    }),
    ...linkedLoads(),
    onOwner
  )
})
