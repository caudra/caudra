import { OBSERVE_FEATURE, PRIVATE_KIND, type Observed, type Span } from "@/acp/observe"
import { emptySession, reduce } from "@/chat/reducer"
import type { ChatEvent, ChatSession } from "@/chat/types"
import type { Failure } from "@/chat/machine/messages"
import type { CommissionView } from "@/inbox/api"
import { isNodeId } from "@/lib/node-id"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { chooseInstance, type InstanceTarget } from "@/nodes/routing"
import type { NodeListing } from "@/store/nodes"

/** What the live view says before a reason it cannot show the work. */
export const UNAVAILABLE = "Live view unavailable"
export const NOT_CLAIMED = "no machine has started on it yet"
export const PRIVATE = "the session is private on its machine"
export const NOT_RUNNING = "the session is not running now, so this is the conversation it saved"
export const CLOSED = "the connection to its machine closed"
export const UNREAD = "the hub did not say where it runs"
export const notLinked = (machine: string) => `${machine} is not linked to the hub`
export const offline = (machine: string) => `${machine} is offline`
export const tooOld = (machine: string) => `the Caudra on ${machine} cannot show a live view yet; update it there`
/** How many characters of an unnamed node's id stand for it. */
const SHORT_ID = 8
const OBSERVER_SESSION = "observed"

/** Only the commission's part of the session, or the whole conversation. */
export type WatchScope = "commission" | "whole"
export type Availability = { kind: "reading" } | { kind: "connecting" } | { kind: "live" } | { kind: "unavailable"; reason: string }

export interface Watch {
  commission: string
  /** The hub's word on it, which stays shown whatever the view can show. */
  view: CommissionView | null
  hubError: string | null
  machine: string | null
  scope: WatchScope
  /** The socket this scope opened, once it opened one. */
  channel: number | null
  target: InstanceTarget | null
  availability: Availability
  transcript: ChatSession
  spans: readonly Span[]
}

export interface WatchModel {
  watch: Watch | null
  /** The number the next socket gets; never reused. */
  channels: number
}

/** Where the view opens, as the hub and the linked nodes tell it, or why it cannot. */
export type Place = { machine: string; target: InstanceTarget } | { machine: string | null; reason: string }

export type WatchMsg =
  | { type: "Watch"; commission: string }
  | { type: "Read"; view: CommissionView; place: Place }
  | { type: "ReadFailed"; commission: string; error: string }
  | { type: "Opened"; channel: number; features: readonly string[] }
  | { type: "OpenFailed"; channel: number; error: Failure }
  | { type: "Observed"; channel: number; observed: Observed }
  | { type: "ObserveFailed"; channel: number; error: Failure }
  | { type: "Heard"; channel: number; sessionId: string; event: ChatEvent }
  | { type: "Spanned"; channel: number; span: Span }
  | { type: "Closed"; channel: number }
  | { type: "Scope"; scope: WatchScope }
  | { type: "Close" }

export type WatchEffect =
  | { type: "Read"; commission: string }
  | { type: "Open"; channel: number; target: InstanceTarget }
  | { type: "Observe"; channel: number; sessionId: string; commission?: string }
  | { type: "Shut"; channel: number }

export const INITIAL_WATCH: WatchModel = { watch: null, channels: 0 }

function freshTranscript(): ChatSession {
  return emptySession(OBSERVER_SESSION, null)
}

/** The name a node goes by: the hub's word, the linked node's label, or the start of its id. */
function machineName(view: CommissionView, listing: NodeListing | null): string | null {
  const place = view.watch
  if (place === undefined) return null
  if (place.machine !== undefined) return place.machine
  const listed = listing?.kind === "listed" ? listing.nodes.find((node) => node.id === place.node) : undefined
  return listed?.label ?? place.node.slice(0, SHORT_ID)
}

/** Where the live view of `view` opens on the nodes `listing` lists, or why it cannot. */
export function placeOf(view: CommissionView, listing: NodeListing | null): Place {
  const machine = machineName(view, listing)
  const place = view.watch
  if (place === undefined || machine === null) return { machine, reason: view.live === undefined ? NOT_CLAIMED : UNREAD }
  if (place.node === SELF_NODE) return { machine, target: { node: SELF_NODE } }
  const listed = listing?.kind === "listed" ? listing.nodes.find((node) => node.id === place.node) : undefined
  if (listed === undefined || listed.revoked_at !== null || !isNodeId(place.node)) return { machine, reason: notLinked(machine) }
  if (!listed.online || listed.instances.length === 0) return { machine, reason: offline(machine) }
  try {
    return { machine, target: { node: place.node as NodeId, instance: chooseInstance(listed, { savedSession: true }) } }
  } catch (error) {
    return { machine, reason: error instanceof Error ? error.message : String(error) }
  }
}

const SPAN_WORDS: Record<Span["kind"], string> = {
  claim: "started",
  resume: "resumed",
  release: "set aside",
  revoke: "taken back by the hub",
  finish: "finished",
}

/** The divider a span marker draws in the conversation, as in "com_… started, attempt 1". */
export function spanText(span: Span): string {
  return `Commission ${span.commission} ${SPAN_WORDS[span.kind]}, attempt ${span.attempt}`
}

/** The reason the view shows when it cannot show the work, as the line above it reads. */
export function unavailableText(reason: string): string {
  return `${UNAVAILABLE}: ${reason}`
}

function unavailable(watch: Watch, reason: string): Watch {
  return { ...watch, availability: { kind: "unavailable", reason } }
}

function heard(watch: Watch | null, channel: number): watch is Watch {
  return watch !== null && watch.channel === channel
}

/** Opens a socket for the scope in force, when the hub said where. */
function open(model: WatchModel, watch: Watch): { model: WatchModel; effects: WatchEffect[] } {
  if (watch.target === null) return { model: { ...model, watch }, effects: [] }
  const channel = model.channels
  return {
    model: { channels: channel + 1, watch: { ...watch, channel, availability: { kind: "connecting" } } },
    effects: [{ type: "Open", channel, target: watch.target }],
  }
}

function startWatch(commission: string): Watch {
  return {
    commission, view: null, hubError: null, machine: null, scope: "commission", channel: null, target: null,
    availability: { kind: "reading" }, transcript: freshTranscript(), spans: [],
  }
}

/** The owner's live view of one commission's work: read the hub's word on
 * it, then watch its session read-only over a socket of its own. Nothing here
 * ever prompts, loads, cancels or answers the session. */
export function updateWatch(model: WatchModel, msg: WatchMsg): { model: WatchModel; effects: WatchEffect[] } {
  const { watch } = model
  const same = (next: Watch | null) => ({ model: { ...model, watch: next }, effects: [] })
  switch (msg.type) {
    case "Watch": {
      if (watch?.commission === msg.commission) return { model, effects: [{ type: "Read", commission: msg.commission }] }
      const shut: WatchEffect[] = watch?.channel == null ? [] : [{ type: "Shut", channel: watch.channel }]
      return { model: { ...model, watch: startWatch(msg.commission) }, effects: [...shut, { type: "Read", commission: msg.commission }] }
    }
    case "Read": {
      if (watch?.commission !== msg.view.id) return { model, effects: [] }
      const told: Watch = { ...watch, view: msg.view, hubError: null, machine: msg.place.machine }
      if (watch.channel !== null) return same(told)
      if ("reason" in msg.place) return same(unavailable({ ...told, target: null }, msg.place.reason))
      return open(model, { ...told, target: msg.place.target })
    }
    case "ReadFailed": {
      if (watch?.commission !== msg.commission) return { model, effects: [] }
      const told = { ...watch, hubError: msg.error }
      return same(watch.availability.kind === "reading" ? unavailable(told, msg.error) : told)
    }
    case "Opened": {
      if (!heard(watch, msg.channel) || watch.view?.live === undefined) return { model, effects: [] }
      if (!msg.features.includes(OBSERVE_FEATURE)) {
        return { model: { ...model, watch: unavailable(watch, tooOld(watch.machine ?? "")) }, effects: [{ type: "Shut", channel: msg.channel }] }
      }
      const scoped = watch.scope === "commission" ? { commission: watch.commission } : {}
      return { model, effects: [{ type: "Observe", channel: msg.channel, sessionId: watch.view.live.session, ...scoped }] }
    }
    case "OpenFailed":
      return heard(watch, msg.channel) ? same(unavailable(watch, msg.error.message)) : { model, effects: [] }
    case "Observed": {
      if (!heard(watch, msg.channel)) return { model, effects: [] }
      const transcript = reduce(watch.transcript, [{ type: "ready" }])
      const shown = { ...watch, transcript, spans: msg.observed.spans }
      return same(msg.observed.live ? { ...shown, availability: { kind: "live" } } : unavailable(shown, NOT_RUNNING))
    }
    case "ObserveFailed": {
      if (!heard(watch, msg.channel)) return { model, effects: [] }
      const reason = msg.error.kind === PRIVATE_KIND ? PRIVATE : (msg.error.details ?? msg.error.message)
      return { model: { ...model, watch: unavailable(watch, reason) }, effects: [{ type: "Shut", channel: msg.channel }] }
    }
    case "Heard":
      if (!heard(watch, msg.channel) || msg.sessionId !== watch.view?.live?.session) return { model, effects: [] }
      return same({ ...watch, transcript: reduce(watch.transcript, [msg.event]) })
    case "Spanned":
      if (!heard(watch, msg.channel) || msg.span.sessionId !== watch.view?.live?.session) return { model, effects: [] }
      if (watch.scope === "commission" && msg.span.commission !== watch.commission) return { model, effects: [] }
      return same({ ...watch, spans: [...watch.spans, msg.span], transcript: reduce(watch.transcript, [{ type: "notice", text: spanText(msg.span) }]) })
    case "Closed":
      if (!heard(watch, msg.channel) || watch.availability.kind === "unavailable") return { model, effects: [] }
      return same(unavailable(watch, CLOSED))
    case "Scope": {
      if (watch === null || watch.scope === msg.scope) return { model, effects: [] }
      const shut: WatchEffect[] = watch.channel === null ? [] : [{ type: "Shut", channel: watch.channel }]
      const rescoped: Watch = { ...watch, scope: msg.scope, channel: null, transcript: freshTranscript(), spans: [] }
      if (rescoped.target === null) return { model: { ...model, watch: rescoped }, effects: shut }
      const opened = open(model, rescoped)
      return { model: opened.model, effects: [...shut, ...opened.effects] }
    }
    case "Close":
      return { model: { ...model, watch: null }, effects: watch?.channel == null ? [] : [{ type: "Shut", channel: watch.channel }] }
  }
}
