import { stateTone, type PillTone } from "@/lib/state-tone"
import type { SpacesView } from "@/spaces/api"
import { divided } from "@/spaces/model"
import { readNames } from "@/spaces/place"
import { OWNER, type Activity, type Snapshot, type Topic, type Trace, type WorkGroup } from "@/store/messaging"
import { matches, namesOf, patternOf, placeOf, reaches, recipients, type Memberships, type Recipient, type Selection } from "./memberships"
import type { MessagingSearch } from "./model"
import {
  BROADCASTS_BY_SPACE, counted, DELIVERY_LABELS, ELIGIBLE, KIND_NAMES, LAYER_NAMES, MEMBER_STATES, more, NO_RECIPIENTS, NO_RECIPIENTS_DETAIL,
  outsideScope, RECORDED, skipped, UNREPORTED, WORK_LABELS, YOU,
} from "./map-words"

export type NodeKind = keyof typeof KIND_NAMES
export type Tone = PillTone | "default"
export type Layer = keyof typeof LAYER_NAMES
type MemberState = keyof typeof MEMBER_STATES

/** One thing on the map. `ref` is the stable id its actions use: a topic or group name, a participant id, a machine
 * node, a session, or the cap a hidden-count node raises. */
export type MapNode = {
  id: string
  kind: NodeKind
  label: string
  status: string
  tone: Tone
  parent?: string
  ref?: string
  recipient?: Recipient
  /** Set on a machine with sessions on the map: whether they hide inside it. */
  collapsed?: boolean
  details: string[]
}
export type MapEdge = { id: string; source: string; target: string; label: string; dashed: boolean; tone: Tone; details: string[]; change?: Selection }
export type MapGraph = { nodes: MapNode[]; edges: MapEdge[] }
export type Caps = Readonly<Record<string, number>>
export type RoutingView = {
  /** Only sessions on this machine node, while channels keep counting the rest. */
  scope?: string
  /** The node id the map narrows to: everything that routes into a session, out of a topic, or through a group. */
  focus?: string
  /** Machines whose expansion the reader flipped from the default: collapsed without a focus, expanded with one. */
  flipped: ReadonlySet<string>
  caps: Caps
  hidden: ReadonlySet<Layer>
}

export const BROADCAST = "broadcast"
export const DEFAULT_CAPS = { topics: 30, patterns: 20, groups: 20, machines: 30, members: 20, recipients: 60 } as const
const MAX_CAP = 400
const MAX_NAMED = 6
const TRACE_SENDER = "sender"
const TRACE_MISSING = "missing"
const TRACE_SKIPPED = "skipped"
const UNREPORTED_STATES = new Set(["pending", "unknown"])
const OUTCOME_TONES: Record<string, PillTone> = {
  delivered: "ok", consumed: "ok", leased: "busy", pausing: "warn", rate_limited: "warn", refused: "error", rejected: "error",
  unavailable: "error", dropped: "error", cancelled: "muted", unknown: "muted",
}

export const machineId = (node: string) => `machine:${node}`
export const memberId = (id: string) => `member:${id}`
export const topicId = (name: string) => `topic:${name}`
export const patternId = (pattern: string) => `pattern:${pattern}`
export const groupId = (name: string) => `group:${name}`
export const moreId = (cap: string) => `more:${cap}`
const membersCap = (node: string) => `members:${node}`
const wildcard = (expression: string) => expression.includes("*")
const outcomeTone = (status: string) => OUTCOME_TONES[status] ?? stateTone(status)
const named = (names: string[]) => names.length > MAX_NAMED ? `${names.slice(0, MAX_NAMED).join(", ")} ${more(names.length - MAX_NAMED, "more")}` : names.join(", ")
const time = (ms: number) => new Date(ms).toLocaleString()

/** The cap the reader raised once more, up to the most any list draws. */
export function raised(caps: Caps, cap: string): Caps {
  const base = caps[cap] ?? DEFAULT_CAPS[cap as keyof typeof DEFAULT_CAPS] ?? DEFAULT_CAPS.members
  return { ...caps, [cap]: Math.min(base * 2, MAX_CAP) }
}

function capOf(caps: Caps, cap: string): number {
  return caps[cap] ?? DEFAULT_CAPS[cap as keyof typeof DEFAULT_CAPS] ?? DEFAULT_CAPS.members
}

function memberState(target: Recipient, online: boolean): MemberState {
  if (target.live) return target.agent ? "agent" : "live"
  if (!online) return "unreachable"
  return target.agent?.agent.lifecycle === "paused" ? "paused" : "sleeping"
}

const STATE_TONES: Record<MemberState, Tone> = { live: "ok", agent: "ok", sleeping: "muted", paused: "warn", unreachable: "warn" }
const STATE_NOTES: Record<MemberState, string | null> = {
  live: null,
  agent: "A persistent agent, awake now. Its saved definition may differ from what it runs.",
  sleeping: "A persistent agent, asleep. These memberships are saved for its next wake, and matching mail wakes it.",
  paused: "A paused persistent agent. Mail queues for it, but nothing wakes it.",
  unreachable: "Its machine is offline, so mail waits until it reconnects.",
}

/** The participant `search` names, by any id the other views hand the map. */
export function findRecipient(data: Snapshot, id: string): Recipient | undefined {
  return recipients(data).find(target => target.id === id || target.live?.instance === id || target.agent?.agent.id === id)
}

/** The node the address focuses the map on, and whether the hub still has it. */
export function focusOf(data: Snapshot, search: MessagingSearch): { id: string; name: string; present: boolean } | null {
  if (search.participant) {
    const target = findRecipient(data, search.participant)
    return { id: memberId(target?.id ?? search.participant), name: target?.name ?? search.participant, present: !!target }
  }
  if (search.group) return { id: groupId(search.group), name: search.group, present: data.groups.some(group => group.name === search.group) }
  if (search.topic) return { id: topicId(search.topic), name: search.topic, present: data.topics.some(topic => topic.name === search.topic) }
  return null
}

function topicNode(topic: Topic): MapNode {
  const status = topic.archived ? "archived" : topic.revision === 0 ? "observed" : ""
  return {
    id: topicId(topic.name), kind: "topic", label: topic.name, status, tone: topic.archived ? "muted" : "busy", ref: topic.name,
    details: [
      topic.description,
      topic.revision === 0 ? "Observed in traffic or subscriptions, not in the hub's catalog." : "Managed in the hub's catalog.",
      topic.archived ? "Archived: the hub refuses new posts and replies until it is restored." : "",
      `${counted(topic.count, "message", "messages")} retained${topic.latest_ms ? `, latest ${time(topic.latest_ms)}` : ""}.`,
    ].filter(Boolean),
  }
}

function groupNode(group: WorkGroup | undefined, name: string): MapNode {
  if (!group) return { id: groupId(name), kind: "group", label: name, status: "not on the hub", tone: "muted", ref: name, details: ["Sessions name this group, but the hub has no such group, so it queues nothing."] }
  return {
    id: groupId(name), kind: "group", label: name, status: group.paused ? "paused" : `${group.counts.pending} waiting`, tone: group.paused ? "warn" : "default", ref: name,
    details: [
      `Queues one work item per matching post on ${group.patterns.join(", ")}. One member takes each.`,
      `${group.counts.pending} waiting, ${group.counts.active} active, ${group.counts.failed} failed.`,
      group.paused ? "Paused: posts still queue, but no member gets work." : "",
    ].filter(Boolean),
  }
}

type Source = { source: string; topic?: string; via?: string }

/** `graph` with its topics, groups and places after the names of their spaces, and its broadcasts within one space. */
export function readGraph({ nodes, edges }: MapGraph, spaces: SpacesView | null): MapGraph {
  const read = (text: string) => readNames(spaces, text)
  const bySpace = spaces !== null && divided(spaces)
  return {
    nodes: nodes.map(node => ({ ...node, label: read(node.label), details: bySpace && node.kind === "broadcast" ? [BROADCASTS_BY_SPACE] : node.details.map(read) })),
    edges: edges.map(edge => ({ ...edge, label: read(edge.label), details: edge.details.map(read) })),
  }
}

/** The current routing as subscription rules: topics into wildcards, both into sessions and groups, groups into their
 * members, broadcasts into those who take them. Every link is eligibility, never a delivery. */
export function routingGraph(data: Snapshot, view: RoutingView): MapGraph {
  const shows = (layer: Layer) => !view.hidden.has(layer)
  const machines = new Map(data.machines.map(machine => [machine.node, machine]))
  const members = recipients(data).filter(target => target.live || (target.agent?.agent.lifecycle !== "retired" && shows("sleeping")))
  const groups = new Map(data.groups.map(group => [group.name, group]))
  const nodes = new Map<string, MapNode>()
  const edges = new Map<string, MapEdge>()
  const outside = new Map<string, number>()
  const add = (node: MapNode) => { if (!nodes.has(node.id)) nodes.set(node.id, node) }
  const link = (source: string, target: string, label: string, tone: Tone, details: string[], change?: Selection) => {
    const id = `${source}>${target}`
    const existing = edges.get(id)
    if (existing) existing.details.push(...details.filter(line => !existing.details.includes(line)))
    else edges.set(id, { id, source, target, label, dashed: true, tone, details, change })
  }
  const meant = new Map(data.topics.flatMap(topic => namesOf(topic).map(name => [name, topic.name])))
  const subscriptions = (target: Recipient): Memberships => {
    const own: Memberships = target.live ?? target.agent?.revision?.definition ?? {}
    return { ...own, topics: own.topics?.map(name => meant.get(name) ?? name) }
  }
  /** The topics of other spaces that a subscription to the wildcard `expression` takes. They lead past its node, as a
   * group with the same wildcard gets nothing from them. */
  const sharedWith = (expression: string): Source[] => data.topics
    .filter(topic => wildcard(expression) && !matches(expression, topic.name) && reaches(expression, topic))
    .map(({ name }) => ({ source: topicId(name), topic: name, via: expression }))

  const expressions = [...members.flatMap(target => subscriptions(target).topics ?? []), ...(shows("groups") ? data.groups.flatMap(group => group.patterns.map(pattern => patternOf(group, pattern))) : [])]
  const topics = new Map(data.topics.map(topic => [topic.name, topic]))
  for (const name of expressions) if (!wildcard(name) && !topics.has(name)) topics.set(name, { name, description: "", archived: false, revision: 0, count: 0, latest_ms: null })
  for (const topic of topics.values()) add(topicNode(topic))
  const names = [...topics.keys()]
  if (shows("patterns")) {
    for (const pattern of new Set(expressions.filter(wildcard))) {
      const covered = names.filter(name => matches(pattern, name))
      add({
        id: patternId(pattern), kind: "pattern", label: pattern, status: counted(covered.length, "topic", "topics"), tone: "muted",
        details: [`Matches ${covered.length ? named(covered) : "no known topic"}, and any future topic it fits.`],
      })
      for (const name of covered) link(topicId(name), patternId(pattern), "matches", "muted", [`${pattern} matches ${name}.`])
    }
  }
  const sources = (expression: string): Source[] => {
    if (!wildcard(expression)) return [{ source: topicId(expression), topic: expression }]
    if (shows("patterns")) return [{ source: patternId(expression) }]
    return names.filter(name => matches(expression, name)).map(name => ({ source: topicId(name), topic: name, via: expression }))
  }

  if (shows("groups")) {
    for (const group of data.groups) {
      add(groupNode(group, group.name))
      for (const pattern of group.patterns.map(name => patternOf(group, name))) {
        for (const route of sources(pattern)) {
          const what = route.topic ?? pattern
          link(route.source, groupId(group.name), route.via ? `work via ${route.via}` : "work", group.paused ? "warn" : "default", [`Each post on ${what} queues one work item in ${group.name}${route.via ? `, through ${route.via}` : ""}.`, ELIGIBLE])
        }
      }
    }
  }

  for (const target of members) {
    const machine = machines.get(target.node)
    const state = memberState(target, machine?.online ?? true)
    const id = memberId(target.id)
    const own = subscriptions(target)
    const note = STATE_NOTES[state]
    const tail = [note, ELIGIBLE].filter((line): line is string => !!line)
    const tone = STATE_TONES[state] === "ok" ? "default" : STATE_TONES[state]
    const routes = [
      ...(own.topics ?? []).flatMap(expression => [...sources(expression), ...sharedWith(expression)].map(route => ({
        source: route.source,
        label: route.via ? `via ${route.via}` : route.topic ? "exact" : "wildcard",
        line: route.via ? `${target.name} gets ${route.topic} through the wildcard ${route.via}.` : route.topic ? `${target.name} subscribes to ${expression} exactly.` : `${target.name} subscribes to the wildcard ${expression}, which also covers future topics.`,
        change: { targets: [target], action: "unsubscribe" as const, value: expression, topic: route.topic },
      }))),
      ...(shows("groups") ? (own.groups ?? []).map(name => {
        add(groupNode(groups.get(name), name))
        return { source: groupId(name), label: "member", line: `${target.name} is a member of ${name}. One member takes each work item.`, change: { targets: [target], action: "leave" as const, value: name } }
      }) : []),
      ...(own.broadcasts && shows("broadcasts") ? [{ source: BROADCAST, label: "broadcasts", line: `${target.name} takes broadcasts.`, change: { targets: [target], action: "broadcasts" as const, value: "false" } }] : []),
    ]
    if (routes.some(route => route.source === BROADCAST)) add({ id: BROADCAST, kind: "broadcast", label: KIND_NAMES.broadcast, status: "", tone: "busy", details: ["Every session that opts in gets each broadcast."] })
    if (view.scope && target.node !== view.scope) {
      for (const { source } of routes) outside.set(source, (outside.get(source) ?? 0) + 1)
      continue
    }
    add({
      id, kind: "member", label: target.name, status: MEMBER_STATES[state], tone: STATE_TONES[state], parent: machineId(target.node), ref: target.id, recipient: target,
      details: [
        `On ${placeOf(target)}.`,
        target.live?.handle ? `Messaging name @${target.live.handle}.` : target.agent?.alias ? `Agent @${target.agent.alias.alias}.` : "",
        target.live ? `Inbound policy: ${target.live.inbound}.` : "",
        note ?? "",
        `${counted(own.topics?.length ?? 0, "topic pattern", "topic patterns")}, ${counted(own.groups?.length ?? 0, "group", "groups")}${own.broadcasts ? ", broadcasts" : ""}.`,
      ].filter(Boolean),
    })
    for (const route of routes) link(route.source, id, route.label, tone, [route.line, ...tail], route.change)
  }
  for (const [source, count] of outside) nodes.get(source)?.details.push(outsideScope(count))

  return shape(data, view, nodes, [...edges.values()])
}

function adjacency(edges: readonly MapEdge[], forward: boolean): Map<string, string[]> {
  const next = new Map<string, string[]>()
  for (const edge of edges) {
    const [from, to] = forward ? [edge.source, edge.target] : [edge.target, edge.source]
    next.set(from, [...next.get(from) ?? [], to])
  }
  return next
}

function reach(next: ReadonlyMap<string, string[]>, start: string, into: Set<string>) {
  const queue = [start]
  into.add(start)
  while (queue.length) {
    for (const id of next.get(queue.pop()!) ?? []) {
      if (into.has(id)) continue
      into.add(id)
      queue.push(id)
    }
  }
}

/** The map narrowed to the focus, machines collapsed or expanded, and every list cut to its cap behind a hidden-count
 * node the reader can raise. */
function shape(data: Snapshot, view: RoutingView, all: Map<string, MapNode>, edges: MapEdge[]): MapGraph {
  const focused = view.focus !== undefined && all.has(view.focus)
  let keep = new Set(all.keys())
  if (focused) {
    const focus = view.focus!
    keep = new Set()
    if (!focus.startsWith("member:")) reach(adjacency(edges, true), focus, keep)
    if (!focus.startsWith("topic:")) reach(adjacency(edges, false), focus, keep)
  }
  const machines = new Map(data.machines.filter(machine => !view.scope || machine.node === view.scope).map(machine => [machine.node, machine]))
  const members = [...keep].map(id => all.get(id)!).filter(node => node.kind === "member")
  for (const node of members) {
    const target = node.recipient!
    if (!machines.has(target.node)) machines.set(target.node, { node: target.node, machine: target.machine, online: true, mail: true })
  }
  const byMachine = new Map<string, MapNode[]>()
  for (const node of members) byMachine.set(node.recipient!.node, [...byMachine.get(node.recipient!.node) ?? [], node])
  const expanded = (node: string) => focused !== view.flipped.has(machineId(node))
  const shown = (node: string) => !focused || byMachine.has(node)
  const machineOrder = [...machines.values()].filter(machine => shown(machine.node)).sort((a, b) =>
    Number(b.online) - Number(a.online) || (byMachine.get(b.node)?.length ?? 0) - (byMachine.get(a.node)?.length ?? 0) || a.machine.localeCompare(b.machine))

  const result: MapNode[] = []
  const alias = new Map<string, string>()
  const hidden = (cap: string, count: number, what: string, parent?: string) => {
    if (count > 0) result.push({ id: moreId(cap), kind: "more", label: more(count, what), status: "", tone: "muted", parent, ref: cap, details: [`${counted(count, "item is", "items are")} hidden to keep the map readable.`] })
  }
  const machineCap = capOf(view.caps, "machines")
  for (const machine of machineOrder.slice(0, machineCap)) {
    const id = machineId(machine.node)
    const inside = byMachine.get(machine.node) ?? []
    const open = expanded(machine.node) && inside.length > 0
    const state = [!machine.online && "offline", !machine.mail && "mail unavailable", !open && counted(inside.length, "session", "sessions")].filter(Boolean).join(" · ")
    result.push({
      id, kind: "machine", label: machine.machine, status: state, tone: machine.online ? "default" : "warn", ref: machine.node, collapsed: inside.length ? !open : undefined,
      details: [
        machine.online ? "Online." : "Offline: the hub cannot reach its sessions.",
        machine.mail ? "Uses this hub for mail." : "Linked, but its sessions do not use this hub for mail.",
        `${counted(inside.length, "session or agent", "sessions and agents")} on the map.`,
      ],
    })
    if (!open) {
      for (const node of inside) alias.set(node.id, id)
      continue
    }
    const cap = membersCap(machine.node)
    const limit = capOf(view.caps, cap)
    result.push(...inside.slice(0, limit))
    for (const node of inside.slice(limit)) keep.delete(node.id)
    hidden(cap, inside.length - limit, "sessions", id)
  }
  for (const machine of machineOrder.slice(machineCap)) for (const node of byMachine.get(machine.node) ?? []) keep.delete(node.id)
  hidden("machines", machineOrder.length - machineCap, "machines")

  const degree = new Map<string, number>()
  for (const edge of edges) for (const id of [edge.source, edge.target]) degree.set(id, (degree.get(id) ?? 0) + 1)
  const latest = new Map(data.topics.map(topic => [topicId(topic.name), topic.latest_ms ?? 0]))
  const channels = (kind: NodeKind, cap: string, what: string) => {
    const list = [...keep].map(id => all.get(id)!).filter(node => node.kind === kind).sort((a, b) =>
      Number(b.id === view.focus) - Number(a.id === view.focus) || Number((degree.get(b.id) ?? 0) > 0) - Number((degree.get(a.id) ?? 0) > 0) ||
      (latest.get(b.id) ?? 0) - (latest.get(a.id) ?? 0) || a.label.localeCompare(b.label))
    const limit = capOf(view.caps, cap)
    result.push(...list.slice(0, limit))
    for (const node of list.slice(limit)) keep.delete(node.id)
    hidden(cap, list.length - limit, what)
  }
  channels("topic", "topics", "topics")
  channels("pattern", "patterns", "wildcards")
  if (keep.has(BROADCAST)) result.push(all.get(BROADCAST)!)
  channels("group", "groups", "groups")

  const drawn = new Set(result.map(node => node.id))
  const merged = new Map<string, MapEdge & { names: string[] }>()
  for (const edge of edges) {
    if (!keep.has(edge.source) || !keep.has(edge.target)) continue
    const source = alias.get(edge.source) ?? edge.source
    const target = alias.get(edge.target) ?? edge.target
    if (!drawn.has(source) || !drawn.has(target)) continue
    const id = `${source}>${target}`
    const name = all.get(edge.target)!.label
    const existing = merged.get(id)
    if (!existing) {
      merged.set(id, { ...edge, id, source, target, names: [name] })
      continue
    }
    existing.names.push(name)
    existing.label = counted(existing.names.length, "session", "sessions")
    existing.details = [`${named(existing.names)} on ${all.get(target)?.label ?? target}.`, ELIGIBLE]
    existing.change = mergeChanges(existing.change, edge.change)
  }
  return { nodes: result, edges: [...merged.values()].map(({ names: _, ...edge }) => edge) }
}

function mergeChanges(first: Selection | undefined, second: Selection | undefined): Selection | undefined {
  if (!first || !second || first.action !== second.action || first.value !== second.value || first.topic !== second.topic) return undefined
  return { ...first, targets: [...first.targets, ...second.targets] }
}

export function senderName(message: Activity): string {
  if (message.sender_session === OWNER) return YOU
  return message.sender_handle ? `@${message.sender_handle}` : message.sender
}

/** One message as the hub recorded it: sender, audience, each receipt and each work item. Nothing here comes from
 * today's subscriptions, and a delivery says the conversation took the message in, not that anyone acted on it. */
export function traceGraph(trace: Trace, caps: Caps): MapGraph {
  const { message } = trace
  const nodes: MapNode[] = [{
    id: TRACE_SENDER, kind: "sender", label: senderName(message), status: message.node_label ?? "", tone: "default", ref: message.sender_session,
    details: [`Sent ${time(message.created_ms)}${message.node_label ? ` from ${message.node_label}` : ""}.`, message.kind === "direct" ? "A direct message skips topics." : ""].filter(Boolean),
  }]
  const edges: MapEdge[] = []
  const link = (source: string, target: string, label: string, tone: Tone, details: string[], dashed = false) =>
    edges.push({ id: `${source}>${target}`, source, target, label, tone, details, dashed })
  let from = TRACE_SENDER
  if (message.kind === "topic" && message.topic) {
    from = topicId(message.topic)
    nodes.push({ id: from, kind: "topic", label: message.topic, status: "", tone: "busy", ref: message.topic, details: [`Posted on ${message.topic}.`] })
    link(TRACE_SENDER, from, "posted", "default", [`${senderName(message)} posted on ${message.topic}.`, RECORDED])
  } else if (message.kind === "broadcast") {
    from = BROADCAST
    nodes.push({ id: from, kind: "broadcast", label: KIND_NAMES.broadcast, status: "", tone: "busy", details: ["Sent to every session that took broadcasts then."] })
    link(TRACE_SENDER, from, "broadcast", "default", [`${senderName(message)} sent a broadcast.`, RECORDED])
  }
  const limit = capOf(caps, "recipients")
  for (const delivery of trace.deliveries.slice(0, limit)) {
    const id = `recipient:${delivery.recipient_session}`
    const status = DELIVERY_LABELS[delivery.status] ?? delivery.status
    const label = delivery.recipient_session === OWNER ? YOU : delivery.recipient_handle ? `@${delivery.recipient_handle}` : delivery.recipient_name ?? delivery.recipient_session
    const unreported = UNREPORTED_STATES.has(delivery.status)
    const node = delivery.recipient_node
    const parent = node ? machineId(node) : undefined
    const machine = node === message.node && message.node_label ? message.node_label : node
    if (parent && !nodes.some(other => other.id === parent)) {
      nodes.push({ id: parent, kind: "machine", label: machine!, status: "", tone: "default", ref: node!, details: ["The machine its recipients ran on when the hub recorded the message."] })
    }
    const lines = [unreported ? UNREPORTED : RECORDED, delivery.reason ? `Reason: ${delivery.reason}.` : "", machine ? `On ${machine} when sent.` : "", `Updated ${time(delivery.updated_ms)}.`].filter(Boolean)
    nodes.push({ id, kind: "recipient", label, status, tone: outcomeTone(delivery.status), parent, ref: delivery.recipient_session, details: lines })
    link(from, id, status, outcomeTone(delivery.status), lines, unreported)
  }
  if (trace.deliveries.length > limit) {
    nodes.push({ id: moreId("recipients"), kind: "more", label: more(trace.deliveries.length - limit, "recipients"), status: "", tone: "muted", ref: "recipients", details: [] })
    link(from, moreId("recipients"), "", "muted", [], true)
  }
  for (const work of trace.work) {
    const group = groupId(work.group)
    if (!nodes.some(node => node.id === group)) {
      nodes.push({ id: group, kind: "group", label: work.group, status: "", tone: "default", ref: work.group, details: ["A consumer group: one member takes each work item."] })
      link(from, group, "queued work", "default", [`The post queued work in ${work.group}.`, RECORDED])
    }
    const id = `work:${work.name}`
    const state = WORK_LABELS[work.state] ?? work.state
    nodes.push({ id, kind: "work", label: work.name, status: state, tone: outcomeTone(work.state), ref: work.group, details: [`${state}, as the hub last recorded it.`] })
    link(group, id, state, outcomeTone(work.state), [`${work.name} is ${state.toLowerCase()}.`, RECORDED])
  }
  if (message.skipped > 0) {
    nodes.push({ id: TRACE_SKIPPED, kind: "missing", label: skipped(message.skipped), status: "", tone: "warn", details: ["The hub skipped these recipients when it fanned the message out, so none has a receipt."] })
    link(from, TRACE_SKIPPED, "skipped", "warn", [], true)
  }
  if (trace.deliveries.length === 0 && trace.work.length === 0 && message.skipped === 0) {
    nodes.push({ id: TRACE_MISSING, kind: "missing", label: NO_RECIPIENTS, status: "", tone: "muted", details: [NO_RECIPIENTS_DETAIL] })
    link(from, TRACE_MISSING, "", "muted", [NO_RECIPIENTS_DETAIL], true)
  }
  return { nodes, edges }
}
