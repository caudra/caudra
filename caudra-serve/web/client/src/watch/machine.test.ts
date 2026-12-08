import { expect, test } from "bun:test"

import { OBSERVE_FEATURE, PRIVATE_KIND, type Span } from "@/acp/observe"
import { itemsOf } from "@/chat/reducer"
import type { ChatEvent } from "@/chat/types"
import type { CommissionView } from "@/inbox/api"
import { SELF_NODE, shortNodeId } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import type { LinkedNode, NodeInstance } from "@/nodes/api"
import type { NodeListing } from "@/store/nodes"
import {
  CLOSED,
  INITIAL_WATCH,
  NOT_CLAIMED,
  NOT_RUNNING,
  notLinked,
  offline,
  placeOf,
  PRIVATE,
  spanText,
  tooOld,
  UNREAD,
  updateWatch,
  type Place,
  type WatchEffect,
  type WatchModel,
  type WatchMsg,
} from "@/watch/machine"
import { availabilityText } from "@/watch/presentation"

const COMMISSION = "com_01"
const OTHER_COMMISSION = "com_02"
const SESSION = "worker-session"
const HUB = "hub-box"
const MACHINE = "build-box"
const NODE_ID = testNodeId("node")
const REPLY = "Looking at the failing test now."
const PRIVATE_MESSAGE = "The session is private"
const INSTANCE: NodeInstance = {
  instance: "worker", process_kind: "headless", pid: 7, app_version: "0.2.0", linked_at: 0,
  policy: { revision: 1, paused: false, allow_new_sessions: true, roots: ["/"], max_permission_mode: "ask", services: [] },
}
const NODE: LinkedNode = {
  id: NODE_ID, label: MACHINE, kind: "remote", online: true, instances: [INSTANCE],
  sessions: { total: 1, offline: 0 }, scopes: [], created_at: null, last_seen: null, revoked_at: null,
}
const LISTED: NodeListing = { kind: "listed", nodes: [NODE] }
const ON_THE_HUB: Place = { machine: HUB, target: { node: SELF_NODE } }

test("the live transcript needs no status line, but an unavailable one explains why", () => {
  expect(availabilityText({ kind: "live" })).toBeNull()
  expect(availabilityText({ kind: "unavailable", reason: PRIVATE_MESSAGE })).toContain(PRIVATE_MESSAGE)
})

function commission(change: Partial<CommissionView> = {}): CommissionView {
  return {
    id: COMMISSION, requester: "req", assignee: "asg", state: "in_progress", approval: "none", deadline_ms: null,
    result: null, reason: null, progress: null, revision: 2, created_ms: 1, updated_ms: 2, text: "Fix the build",
    requester_alias: "lead", assignee_alias: "fixer", notes: [],
    live: { session: SESSION, node: "hub", attempt: 1, claimed_ms: 2 },
    watch: { node: SELF_NODE, machine: HUB },
    ...change,
  }
}

function span(change: Partial<Span> = {}): Span {
  return { sessionId: SESSION, commission: COMMISSION, attempt: 1, kind: "claim", atMs: 3, ...change }
}

function said(text: string): ChatEvent {
  return { type: "update", update: { sessionUpdate: "agent_message_chunk", messageId: "m1", content: { type: "text", text } } }
}

/** Steps the machine through `messages`, gathering every effect it asks for. */
class Story {
  model: WatchModel = INITIAL_WATCH
  effects: WatchEffect[] = []

  send(...messages: WatchMsg[]): this {
    for (const message of messages) {
      const next = updateWatch(this.model, message)
      this.model = next.model
      this.effects.push(...next.effects)
    }
    return this
  }

  take(): WatchEffect[] {
    const taken = this.effects
    this.effects = []
    return taken
  }

  get watch() {
    return this.model.watch!
  }

  texts(): string[] {
    return itemsOf(this.watch.transcript).flatMap((item) => (item.type === "notice" ? [item.text] : item.type === "message" ? [item.text] : []))
  }
}

/** A watch on the hub's own commission, observed on channel 0. */
function live(): Story {
  const story = new Story().send(
    { type: "Watch", commission: COMMISSION },
    { type: "Read", view: commission(), place: ON_THE_HUB },
    { type: "Opened", channel: 0, features: [OBSERVE_FEATURE] },
    { type: "Observed", channel: 0, observed: { sessionId: SESSION, live: true, spans: [span()] } },
  )
  story.take()
  return story
}

test("watching a commission reads it, then observes only its part of the session on a socket of its own", () => {
  const story = new Story().send({ type: "Watch", commission: COMMISSION })
  expect(story.take()).toEqual([{ type: "Read", commission: COMMISSION }])
  expect(story.watch.availability).toEqual({ kind: "reading" })

  story.send({ type: "Read", view: commission(), place: ON_THE_HUB })
  expect(story.take()).toEqual([{ type: "Open", channel: 0, target: { node: SELF_NODE } }])
  expect(story.watch.machine).toBe(HUB)

  story.send({ type: "Opened", channel: 0, features: [OBSERVE_FEATURE] })
  expect(story.take()).toEqual([{ type: "Observe", channel: 0, sessionId: SESSION, commission: COMMISSION }])

  story.send({ type: "Observed", channel: 0, observed: { sessionId: SESSION, live: true, spans: [span()] } })
  expect(story.watch.availability).toEqual({ kind: "live" })
  expect(story.watch.spans).toEqual([span()])
})

test("what the session says while it runs is appended to the view, span markers as dividers", () => {
  const story = live().send(
    { type: "Heard", channel: 0, sessionId: SESSION, event: said(REPLY) },
    { type: "Spanned", channel: 0, span: span({ kind: "finish", atMs: 9 }) },
  )
  expect(story.texts()).toEqual([REPLY, spanText(span({ kind: "finish" }))])
  expect(story.watch.spans).toHaveLength(2)
})

test("updates from a socket the view replaced, another session, or another commission's markers are dropped", () => {
  const story = live().send({ type: "Scope", scope: "whole" }, { type: "Scope", scope: "commission" })
  story.take()
  story.send(
    { type: "Heard", channel: 0, sessionId: SESSION, event: said(REPLY) },
    { type: "Heard", channel: 2, sessionId: "another", event: said(REPLY) },
    { type: "Spanned", channel: 2, span: span({ commission: OTHER_COMMISSION }) },
    { type: "Closed", channel: 1 },
  )
  expect(story.texts()).toEqual([])
  expect(story.watch.availability).toEqual({ kind: "connecting" })
})

test("show whole conversation shuts the scoped socket and observes the session without a commission", () => {
  const story = live().send({ type: "Heard", channel: 0, sessionId: SESSION, event: said(REPLY) }, { type: "Scope", scope: "whole" })
  expect(story.take()).toEqual([{ type: "Shut", channel: 0 }, { type: "Open", channel: 1, target: { node: SELF_NODE } }])
  expect(story.texts()).toEqual([])

  story.send({ type: "Opened", channel: 1, features: [OBSERVE_FEATURE] })
  expect(story.take()).toEqual([{ type: "Observe", channel: 1, sessionId: SESSION }])

  story.send({ type: "Spanned", channel: 1, span: span({ commission: OTHER_COMMISSION }) })
  expect(story.texts()).toEqual([spanText(span({ commission: OTHER_COMMISSION }))])
})

test("closing the view only shuts its socket", () => {
  expect(live().send({ type: "Close" }).take()).toEqual([{ type: "Shut", channel: 0 }])
})

test("the effects a watch asks for never prompt, load, cancel or answer the session", () => {
  const story = live().send(
    { type: "Heard", channel: 0, sessionId: SESSION, event: said(REPLY) },
    { type: "Scope", scope: "whole" },
    { type: "Opened", channel: 1, features: [OBSERVE_FEATURE] },
    { type: "ObserveFailed", channel: 1, error: { message: PRIVATE_MESSAGE, kind: PRIVATE_KIND } },
    { type: "Watch", commission: OTHER_COMMISSION },
    { type: "Close" },
  )
  expect(new Set(story.take().map((effect) => effect.type))).toEqual(new Set(["Shut", "Open", "Observe", "Read"]))
})

const LISTED_REVOKED: NodeListing = { kind: "listed", nodes: [{ ...NODE, revoked_at: 5 }] }
const LISTED_OFFLINE: NodeListing = { kind: "listed", nodes: [{ ...NODE, online: false }] }
const ON_THE_NODE = { watch: { node: NODE_ID } }
const NOTHING_LISTED: NodeListing = { kind: "listed", nodes: [] }

test.each([
  ["no attempt yet", commission({ live: undefined, watch: undefined }), LISTED, { machine: null, reason: NOT_CLAIMED }],
  ["an attempt the hub cannot place", commission({ watch: undefined }), LISTED, { machine: null, reason: UNREAD }],
  ["the hub itself", commission(), null, ON_THE_HUB],
  ["a linked node", commission(ON_THE_NODE), LISTED, { machine: MACHINE, target: { node: NODE_ID, instance: INSTANCE.instance } }],
  ["an unlisted node", commission(ON_THE_NODE), NOTHING_LISTED, { machine: shortNodeId(NODE_ID), reason: notLinked(shortNodeId(NODE_ID)) }],
  ["a revoked node", commission(ON_THE_NODE), LISTED_REVOKED, { machine: MACHINE, reason: notLinked(MACHINE) }],
  ["an offline node", commission(ON_THE_NODE), LISTED_OFFLINE, { machine: MACHINE, reason: offline(MACHINE) }],
] as const)("the view of a commission on %s opens where it runs, or says why not", (_, view, listing, place) => {
  expect(placeOf(view, listing)).toEqual(place)
})

test.each([
  ["a host too old to observe", [{ type: "Opened", channel: 0, features: [] }], tooOld(HUB)],
  ["a private session", [{ type: "Opened", channel: 0, features: [OBSERVE_FEATURE] }, { type: "ObserveFailed", channel: 0, error: { message: PRIVATE_MESSAGE, kind: PRIVATE_KIND } }], PRIVATE],
  ["a session that no longer runs", [{ type: "Opened", channel: 0, features: [OBSERVE_FEATURE] }, { type: "Observed", channel: 0, observed: { sessionId: SESSION, live: false, spans: [] } }], NOT_RUNNING],
  ["a socket that closed", [{ type: "Opened", channel: 0, features: [OBSERVE_FEATURE] }, { type: "Closed", channel: 0 }], CLOSED],
] as const)("the view of %s says why it cannot show the work live", (_, messages, reason) => {
  const story = new Story().send({ type: "Watch", commission: COMMISSION }, { type: "Read", view: commission(), place: ON_THE_HUB }, ...(messages as readonly WatchMsg[]))
  expect(story.watch.availability).toEqual({ kind: "unavailable", reason })
  expect(story.watch.view).toEqual(commission())
})

test("the hub's word stays shown while the view is unavailable, and a later read updates it", () => {
  const story = new Story().send(
    { type: "Watch", commission: COMMISSION },
    { type: "Read", view: commission({ live: undefined, watch: undefined }), place: { machine: null, reason: NOT_CLAIMED } },
  )
  expect(story.take()).toEqual([{ type: "Read", commission: COMMISSION }])
  expect(story.watch.availability).toEqual({ kind: "unavailable", reason: NOT_CLAIMED })

  story.send({ type: "Read", view: commission(), place: ON_THE_HUB })
  expect(story.take()).toEqual([{ type: "Open", channel: 0, target: { node: SELF_NODE } }])
  expect(story.watch.view?.state).toBe("in_progress")
})

test("a failed reread keeps what the view already shows", () => {
  const story = live().send({ type: "ReadFailed", commission: COMMISSION, error: PRIVATE_MESSAGE })
  expect(story.watch.availability).toEqual({ kind: "live" })
  expect(story.watch.hubError).toBe(PRIVATE_MESSAGE)
})
