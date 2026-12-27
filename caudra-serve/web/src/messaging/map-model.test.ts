import { expect, test } from "bun:test"

import type { SpacesView } from "@/spaces/api"
import { OWNER, type AgentView, type Participant, type Snapshot, type Topic, type Trace } from "@/store/messaging"
import { CLIENT, TEST_SPACES } from "@/test/spaces"
import {
  BROADCAST, DEFAULT_CAPS, focusOf, groupId, machineId, memberId, moreId, patternId, raised, readGraph, routingGraph, topicId, traceGraph, type Layer,
  type MapGraph, type RoutingView,
} from "./map-model"
import { BROADCASTS_BY_SPACE, DELIVERY_LABELS, ELIGIBLE, MEMBER_STATES, more, NO_RECIPIENTS, outsideScope, skipped, WORK_LABELS, YOU } from "./map-words"

const HUB = "node-hub"
const LAPTOP = "node-laptop"
const CI = "node-ci"
const FAILURES = "ci.failures"
const BUILDS = "ci.builds"
const OPS = "ops"
const EVERY_CI = "ci.**"
const DEPLOYS = "deploy.*"
const JOBS = "jobs"
const BUILD = "ins_build"
const SECOND = "ins_second"
const DEPLOY = "ins_deploy"
const TRIAGE = "agt_triage"
const PAUSED = "agt_paused"
const RETIRED = "agt_retired"
const EXTRA_TOPICS = 35
const SEQ = 7
const SENT = Date.UTC(2026, 10, 1)

function participant(instance: string, node: string, machine: string, change: Partial<Participant>): Participant {
  return { node, machine, instance, session: `s_${instance}`, name: instance.replace("ins_", ""), handle: `peer_${instance}`, agent: null, inbound: "auto", topics: [], groups: [], broadcasts: false, revision: "r1", control: true, ...change }
}

function agent(id: string, lifecycle: AgentView["agent"]["lifecycle"], topics: string[], groups: string[] = []): AgentView {
  return {
    agent: { id, node: LAPTOP, lifecycle, seen_ms: SENT },
    alias: { alias: id.replace("agt_", ""), requires_agent_id: false },
    revision: { revision: 1, definition: { cwd: "/", model: null, profile: null, mode: "auto", inbound_policy: "auto", permission_ceiling: "auto", enabled: true, wake: { max_concurrent: 1, per_hour: 1 }, budget: null, topics, groups } },
    conversation: null,
  }
}

const topic = (name: string, change: Partial<Topic> = {}): Topic => ({ name, description: "", archived: false, revision: 1, count: 1, latest_ms: SENT, ...change })

function snapshot(change: Partial<Snapshot> = {}): Snapshot {
  return {
    participants: [
      participant(BUILD, HUB, "Hub", { topics: [FAILURES], broadcasts: true }),
      participant(DEPLOY, CI, "CI box", { topics: [DEPLOYS], groups: [JOBS], control: false }),
    ],
    topics: [topic(FAILURES, { count: 3 }), topic(BUILDS, { revision: 0 }), topic(OPS, { archived: true }), topic("deploy.web")],
    agents: [agent(TRIAGE, "active", [EVERY_CI], [JOBS]), agent(PAUSED, "paused", [OPS]), agent(RETIRED, "retired", [FAILURES])],
    groups: [{ name: JOBS, patterns: [FAILURES], paused: false, created_ms: SENT, policy: { concurrency: 1, max_attempts: 3, max_backlog: 100 }, counts: { pending: 2, active: 1, paused: 0, completed: 0, failed: 0, cancelled: 0 } }],
    machines: [{ node: HUB, machine: "Hub", online: true, mail: true }, { node: LAPTOP, machine: "Laptop", online: true, mail: true }, { node: CI, machine: "CI box", online: true, mail: true }],
    activity: { items: [], next: null },
    unread: 0,
    paused: false,
    ...change,
  }
}

function view(change: Partial<RoutingView> = {}): RoutingView {
  return { flipped: new Set(), caps: {}, hidden: new Set(), ...change }
}

const ids = (graph: MapGraph) => graph.nodes.map(node => node.id)
const edge = (graph: MapGraph, source: string, target: string) => graph.edges.find(link => link.source === source && link.target === target)

test("a focused topic shows exact and wildcard subscribers and its group's members, each machine expanded", () => {
  const graph = routingGraph(snapshot(), view({ focus: topicId(FAILURES) }))

  expect(ids(graph)).toEqual(expect.arrayContaining([topicId(FAILURES), patternId(EVERY_CI), groupId(JOBS), memberId(BUILD), memberId(TRIAGE), memberId(DEPLOY)]))
  expect(ids(graph)).not.toContain(topicId(OPS))
  expect(ids(graph)).not.toContain(memberId(PAUSED))
  expect(ids(graph)).not.toContain(patternId(DEPLOYS))
  expect(graph.nodes.find(node => node.id === memberId(TRIAGE))?.parent).toBe(machineId(LAPTOP))
  expect(edge(graph, topicId(FAILURES), memberId(BUILD))?.label).toBe("exact")
  expect(edge(graph, topicId(FAILURES), patternId(EVERY_CI))?.label).toBe("matches")
  expect(edge(graph, patternId(EVERY_CI), memberId(TRIAGE))?.label).toBe("wildcard")
  expect(edge(graph, topicId(FAILURES), groupId(JOBS))?.label).toBe("work")
  expect(edge(graph, groupId(JOBS), memberId(DEPLOY))?.label).toBe("member")
  expect(graph.edges.every(link => link.dashed)).toBe(true)
  expect(edge(graph, topicId(FAILURES), memberId(BUILD))?.details).toContain(ELIGIBLE)
})

test("a focused participant shows everything that routes into it, matched by instance or agent id", () => {
  const data = snapshot()
  const focus = focusOf(data, { participant: TRIAGE })
  const graph = routingGraph(data, view({ focus: focus?.id }))

  expect(focus).toEqual({ id: memberId(TRIAGE), name: "@triage", present: true })
  expect(focusOf(data, { participant: BUILD })?.id).toBe(memberId(BUILD))
  expect(ids(graph)).toEqual(expect.arrayContaining([memberId(TRIAGE), patternId(EVERY_CI), topicId(FAILURES), topicId(BUILDS), groupId(JOBS)]))
  expect(ids(graph)).not.toContain(memberId(BUILD))
  expect(ids(graph)).not.toContain(BROADCAST)
})

test("a focus the hub no longer has leaves the whole map", () => {
  const data = snapshot()
  const focus = focusOf(data, { participant: "ins_gone" })

  expect(focus?.present).toBe(false)
  expect(focusOf(data, { group: "missing" })?.present).toBe(false)
  expect(routingGraph(data, view({ focus: focus?.id })).nodes.some(node => node.kind === "machine")).toBe(true)
})

test("without a focus machines start collapsed and their sessions' links merge into one with every target", () => {
  const data = snapshot()
  data.participants.push(participant(SECOND, HUB, "Hub", { topics: [FAILURES] }))
  const graph = routingGraph(data, view())
  const merged = edge(graph, topicId(FAILURES), machineId(HUB))

  expect(graph.nodes.some(node => node.kind === "member")).toBe(false)
  expect(graph.nodes.find(node => node.id === machineId(HUB))).toMatchObject({ status: "2 sessions", collapsed: true })
  expect(merged?.label).toBe("2 sessions")
  expect(merged?.change?.targets.map(target => target.id)).toEqual([BUILD, SECOND])
  expect(edge(graph, groupId(JOBS), machineId(CI))?.label).toBe("member")
})

test("flipping a machine expands it alone", () => {
  const graph = routingGraph(snapshot(), view({ flipped: new Set([machineId(HUB)]) }))

  expect(graph.nodes.find(node => node.id === memberId(BUILD))?.parent).toBe(machineId(HUB))
  expect(graph.nodes.find(node => node.id === machineId(HUB))?.collapsed).toBe(false)
  expect(ids(graph)).not.toContain(memberId(DEPLOY))
})

test("hiding wildcards routes each matching topic straight to its subscriber", () => {
  const graph = routingGraph(snapshot(), view({ focus: memberId(TRIAGE), hidden: new Set<Layer>(["patterns"]) }))
  const link = edge(graph, topicId(FAILURES), memberId(TRIAGE))

  expect(ids(graph)).not.toContain(patternId(EVERY_CI))
  expect(link?.label).toBe(`via ${EVERY_CI}`)
  expect(link?.change).toMatchObject({ action: "unsubscribe", value: EVERY_CI, topic: FAILURES })
})

test.each([
  [OPS, "exact"],
  ["**", `via ${CLIENT}/**`],
])("a topic leads to who subscribes to %p in a space it is shared with, and to no group there", (pattern, label) => {
  const inClient = (name: string) => `${CLIENT}/${name}`
  const [jobs] = snapshot().groups
  const data = snapshot({
    participants: [participant(BUILD, HUB, "Hub", { space: CLIENT, topics: [inClient(pattern)] })],
    topics: [topic(OPS, { also: [inClient(OPS)] })], agents: [], groups: [{ ...jobs!, name: inClient(JOBS), patterns: ["**"] }],
  })
  const graph = routingGraph(data, view({ flipped: new Set([machineId(HUB)]) }))

  expect(edge(graph, topicId(OPS), memberId(BUILD))?.label).toBe(label)
  expect(edge(graph, topicId(OPS), patternId(inClient("**")))).toBeUndefined()
  expect(graph.nodes.filter(node => node.kind === "topic").map(node => node.ref)).toEqual([OPS])
})

test("a machine scope keeps its sessions and counts the subscribers outside it", () => {
  const graph = routingGraph(snapshot(), view({ scope: HUB }))

  expect(graph.nodes.filter(node => node.kind === "machine").map(node => node.id)).toEqual([machineId(HUB)])
  expect(graph.nodes.find(node => node.id === groupId(JOBS))?.details).toContain(outsideScope(2))
  expect(graph.nodes.find(node => node.id === patternId(EVERY_CI))?.details).toContain(outsideScope(1))
})

test.each([
  { name: "sleeping", id: TRIAGE, status: MEMBER_STATES.sleeping, online: true },
  { name: "paused", id: PAUSED, status: MEMBER_STATES.paused, online: true },
  { name: "unreachable", id: TRIAGE, status: MEMBER_STATES.unreachable, online: false },
])("a persistent agent without a live instance shows as $name", ({ id, status, online }) => {
  const data = snapshot()
  data.machines[1].online = online
  const graph = routingGraph(data, view({ flipped: new Set([machineId(LAPTOP)]) }))

  expect(graph.nodes.find(node => node.id === memberId(id))?.status).toBe(status)
  expect(ids(graph)).not.toContain(memberId(RETIRED))
})

test("hiding sleeping agents keeps live sessions only", () => {
  const graph = routingGraph(snapshot(), view({ focus: topicId(FAILURES), hidden: new Set<Layer>(["sleeping"]) }))

  expect(ids(graph)).not.toContain(memberId(TRIAGE))
  expect(ids(graph)).toContain(memberId(BUILD))
})

test("topics past the cap hide behind a count the reader can raise", () => {
  const extra = Array.from({ length: EXTRA_TOPICS }, (_, index) => topic(`extra.t${index}`, { latest_ms: index }))
  const data = snapshot({ topics: [...snapshot().topics, ...extra] })
  const total = data.topics.length
  const graph = routingGraph(data, view())

  expect(graph.nodes.filter(node => node.kind === "topic")).toHaveLength(DEFAULT_CAPS.topics)
  expect(graph.nodes.find(node => node.id === moreId("topics"))?.label).toBe(more(total - DEFAULT_CAPS.topics, "topics"))
  expect(ids(graph)).toContain(topicId(FAILURES))
  expect(raised({}, "topics").topics).toBe(DEFAULT_CAPS.topics * 2)
  expect(routingGraph(data, view({ caps: raised({}, "topics") })).nodes.filter(node => node.kind === "topic")).toHaveLength(total)
})

function trace(change: Partial<Trace> = {}, message: Partial<Trace["message"]> = {}): Trace {
  return {
    message: { seq: SEQ, created_ms: SENT, kind: "topic", topic: FAILURES, sender: "Builder", sender_session: "s_build", sender_handle: "peer_build", statuses: [], unread: false,
      node: HUB, node_label: "Hub", replies: 0, skipped: 0, root_seq: null, parent_seq: null, ...message },
    text: "",
    deliveries: [],
    thread: [],
    work: [],
    ...change,
  }
}

const DELIVERED = { recipient_session: "s_triage", recipient_name: "triage", recipient_handle: null, status: "delivered", reason: null, updated_ms: SENT }
const PENDING = { ...DELIVERED, recipient_session: "s_build", recipient_name: "build", status: "pending" }
const REFUSED = { ...DELIVERED, recipient_session: "s_deploy", recipient_name: "deploy", status: "refused", reason: "inbound policy" }

test("a topic trace runs sender, topic, each recorded receipt and the group's work", () => {
  const graph = traceGraph(trace({ deliveries: [DELIVERED, PENDING, REFUSED], work: [{ name: "work-1", group: JOBS, state: "leased" }] }), {})
  const recipient = (session: string) => `recipient:${session}`

  expect(edge(graph, "sender", topicId(FAILURES))?.dashed).toBe(false)
  expect(edge(graph, topicId(FAILURES), recipient(DELIVERED.recipient_session))).toMatchObject({ label: DELIVERY_LABELS.delivered, dashed: false, tone: "ok" })
  expect(edge(graph, topicId(FAILURES), recipient(PENDING.recipient_session))).toMatchObject({ label: DELIVERY_LABELS.pending, dashed: true })
  expect(edge(graph, topicId(FAILURES), recipient(REFUSED.recipient_session))?.tone).toBe("error")
  expect(edge(graph, groupId(JOBS), "work:work-1")?.label).toBe(WORK_LABELS.leased)
  expect(ids(graph)).not.toContain("missing")
})

test("receipts group by the machine each recipient was on when sent, never by today's sessions", () => {
  const graph = traceGraph(trace({ deliveries: [{ ...DELIVERED, recipient_node: HUB }, { ...PENDING, recipient_node: LAPTOP }, REFUSED] }), {})
  const parent = (session: string) => graph.nodes.find(node => node.id === `recipient:${session}`)?.parent

  expect(parent(DELIVERED.recipient_session)).toBe(machineId(HUB))
  expect(parent(PENDING.recipient_session)).toBe(machineId(LAPTOP))
  expect(parent(REFUSED.recipient_session)).toBeUndefined()
  expect(graph.nodes.filter(node => node.kind === "machine").map(node => node.label)).toEqual(["Hub", LAPTOP])
})

test("a direct trace skips topics and the owner sends as You", () => {
  const graph = traceGraph(trace({ deliveries: [DELIVERED] }, { kind: "direct", topic: null, sender_session: OWNER }), {})

  expect(graph.nodes[0].label).toBe(YOU)
  expect(graph.nodes.some(node => node.kind === "topic")).toBe(false)
  expect(edge(graph, "sender", `recipient:${DELIVERED.recipient_session}`)).toBeDefined()
})

test.each([
  { name: "no record", skip: 0, label: NO_RECIPIENTS },
  { name: "skipped fan-out", skip: 3, label: skipped(3) },
])("a trace says so when the history holds $name", ({ skip, label }) => {
  const graph = traceGraph(trace({}, { skipped: skip }), {})

  expect(graph.nodes.filter(node => node.kind === "missing").map(node => node.label)).toEqual([label])
})

test("receipts past the cap hide behind a count", () => {
  const deliveries = Array.from({ length: DEFAULT_CAPS.recipients + 2 }, (_, index) => ({ ...DELIVERED, recipient_session: `s_${index}` }))
  const graph = traceGraph(trace({ deliveries }), {})

  expect(graph.nodes.filter(node => node.kind === "recipient")).toHaveLength(DEFAULT_CAPS.recipients)
  expect(graph.nodes.find(node => node.id === moreId("recipients"))?.label).toBe(more(2, "recipients"))
})

test.each<[string, MapGraph]>([
  ["the routing", routingGraph(snapshot(), view())],
  ["a trace", traceGraph(trace({}, { kind: "broadcast", topic: null }), {})],
])("%s keeps a broadcast within one space once there are several", (_, graph) => {
  const onlyGeneral: SpacesView = { ...TEST_SPACES, spaces: TEST_SPACES.spaces.slice(0, 2) }

  expect(ids(graph)).toContain(BROADCAST)
  expect(readGraph(graph, TEST_SPACES).nodes).toEqual(graph.nodes.map(node => (node.id === BROADCAST ? { ...node, details: [BROADCASTS_BY_SPACE] } : node)))
  expect(readGraph(graph, onlyGeneral).nodes).toEqual(graph.nodes)
})

test("the map reads what is of another space after the name of that space, and links no topic of General to it", () => {
  const there = (name: string) => `${CLIENT}/${name}`
  const data = snapshot({
    participants: [participant(BUILD, HUB, "Hub", { space: CLIENT, topics: [there(EVERY_CI)], groups: [there(JOBS)] })],
    topics: [topic(FAILURES)], agents: [], groups: [{ ...snapshot().groups[0], name: there(JOBS) }],
  })
  const { nodes, edges } = readGraph(routingGraph(data, view({ focus: memberId(BUILD), hidden: new Set<Layer>(["patterns"]) })), TEST_SPACES)
  const shown = [...nodes, ...edges].flatMap(({ label, details }) => [label, ...details])

  expect(nodes.filter(({ kind }) => kind === "topic").map(({ label }) => label)).toEqual([`Client · ${FAILURES}`])
  expect(shown).toEqual(expect.arrayContaining([`Client · ${JOBS}`, `via Client · ${EVERY_CI}`, "On Client · Hub."]))
  expect(shown.join()).not.toContain(CLIENT)
})
