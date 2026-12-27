import { afterEach, expect, test } from "bun:test"
import { act } from "react"

import { MessagingPage } from "#web/messaging/page"
import { AGENT_SPACE, BROADCAST_SPACE, GROUP_SPACE, TOPIC_SPACE } from "#web/messaging/space-field"
import { choose, click, cutAfter, flush, htmlWith, mount, offeredBy, testId, type, unmount } from "#web/test/spaces"
import type { SessionStatus } from "@/events/stream"
import type { SpaceId, SpaceItems, SpacesView } from "@/spaces/api"
import type { AppStore } from "@/store"
import type { Activity, AgentView, Participant, Snapshot, WorkGroup } from "@/store/messaging"
import { CLIENT, NEW_SPACE, ONLY_GENERAL, RELEASE, spacesHub, TEST_SPACES, testItem, testStatus, TWO_RELEASES, type SentEdit } from "@/test/spaces"

const TOPIC = "ci.failures"
/** A topic that only the session of the other space takes. */
const BUILDS = "builds"
/** A topic of General that is shared with Client. */
const RELEASES = "releases"
const SHARES: SpaceItems = { revision: TEST_SPACES.revision, items: [testItem("topic", RELEASES, RELEASES, { shared: [{ space: CLIENT, access: "read" }] })] }
const JOBS = "jobs"
const MESSAGE = "The build fails."
const LAPTOP = "node_laptop"
const SNAPSHOT_PATH = "/api/messaging"
const AGENTS_PATH = "/api/agents"
const GROUPS_PATH = "/api/messaging/groups"
const MEMBERSHIP_PATH = "/api/messaging/membership"
const PREVIEW_PATH = "/api/messaging/preview"
const ACTIVITY_PATH = "/api/messaging/activity"

const live = (session: string, name: string): Participant => ({
  node: LAPTOP, machine: "Laptop", instance: `i-${session}`, session, name, handle: null, topics: [TOPIC], groups: [], broadcasts: false, agent: null, inbound: "hold", revision: "1", control: true,
})
const agent = (id: string, alias: string, space?: SpaceId): AgentView => ({
  agent: { id, node: LAPTOP, lifecycle: "active", seen_ms: 0 }, alias: { alias, requires_agent_id: false }, conversation: null, ...(space && { space }),
  revision: { revision: 3, definition: {
    cwd: "/qa", model: null, profile: null, mode: "build", permission_ceiling: "ask", inbound_policy: "hold", enabled: true, wake: { max_concurrent: 1, per_hour: 10 }, budget: null, topics: ["ci.*"], groups: [JOBS],
  } },
})
const group = (name: string): WorkGroup => ({
  name, paused: false, created_ms: 0, patterns: ["ci.*"], policy: { max_attempts: 2, max_backlog: 4, concurrency: 1 }, counts: { pending: 0, active: 0, completed: 0, failed: 0, paused: 0, cancelled: 0 },
})
const topic = (name: string) => ({ name, count: 0, latest_ms: null, revision: 1, archived: false, description: "" })
const post = (seq: number, on: string): Activity => ({
  seq, created_ms: 0, kind: "post", topic: on, sender: "Writer", sender_session: "s-writer", sender_handle: null, statuses: [], unread: false, node: null, node_label: null, replies: 0, skipped: 0, root_seq: null, parent_seq: null,
})
const status = (session: string, space?: SpaceId | null) => testStatus(session, "idle", space)

/** What the hub answers to a change, but for one of an agent. */
const SAVED: Record<string, unknown> = {
  [GROUPS_PATH]: group(JOBS),
  [MEMBERSHIP_PATH]: { revision: "2", changed: true, saved: "saved" },
  [PREVIEW_PATH]: { confirmation: "c1", recipients: [], groups: [], skipped: 0, paused: false },
}

/** `name` in General and in each of `spaces`, as the hub lists them. */
const named = (name: string, spaces: SpaceId[]) => [name, ...spaces.map((space) => `${space}/${name}`)]

afterEach(() => {
  unmount()
  localStorage.clear()
})

/** Opens `view` of a hub with a topic and a group in General and in each of `spaces`, and with a session and an agent in General and in the first of them. */
async function open(search: Record<string, string>, ...spaces: SpaceId[]) {
  const sent: { path: string; body: unknown }[] = []
  const [space] = spaces
  const topics = named(TOPIC, spaces)
  const activity = { items: topics.map((name, index) => post(index + 1, name)), next: null }
  const answers: Record<string, unknown> = {
    [SNAPSHOT_PATH]: {
      participants: [live("s-writer", "Writer"), ...(space ? [live("s-builder", "Builder")] : [])],
      topics: topics.map(topic), groups: named(JOBS, spaces).map(group), activity,
      machines: [{ node: "node_hub", machine: "Hub", online: true, mail: true }, { node: LAPTOP, machine: "Laptop", online: true, mail: true }], unread: 0, paused: false, next: null,
    },
    [AGENTS_PATH]: [agent("agt_docs", "docs"), ...(space ? [agent("agt_qa", "qa", space)] : [])],
    [ACTIVITY_PATH]: activity,
    "/api/messaging/status": { facts: { hub: {} } },
  }
  const write = ({ path, body }: SentEdit) => {
    sent.push({ path, body })
    return Response.json(SAVED[path] ?? agent("agt_qa", "qa", space))
  }
  const { store } = await mount(spacesHub({ answers, items: SHARES, write }), <MessagingPage />, { at: `/hub/messaging?${new URLSearchParams(search)}` })
  await act(async () => {
    if (space) store.setState({ statuses: { "s-writer": status("s-writer"), "s-builder": status("s-builder", space) } })
    await store.getState().refreshMessaging()
  })
  await flush()
  return { sent, store }
}

const text = () => document.body.textContent ?? ""
const button = (name: string) => [...document.querySelectorAll("button")].find(({ textContent }) => textContent!.trim() === name)!
const field = (label: string) => document.querySelector<HTMLInputElement>(`input[aria-label="${label}"]`)
const topicNames = () => [...document.querySelectorAll("button[aria-current] .font-medium")].map(({ textContent }) => textContent)
const submit = () => act(async () => document.querySelector<HTMLFormElement>('[role="dialog"] form')!.requestSubmit())

const lists = (store: AppStore, change: Partial<Snapshot>) =>
  act(async () => store.setState(({ messaging }) => ({ messaging: { ...messaging, data: { ...messaging.data!, ...change } } })))

test.each<[string, Record<string, string>, string, string | null]>([
  ["The overview", { view: "overview" }, "Recent traffic", null],
  ["The view of participants", { view: "participants" }, "2 participants", null],
  ["The view of topics", { view: "topics" }, "All topics", null],
  ["The view of work", { view: "work" }, "Commissions do not use consumer groups.", null],
  ["The view of activity", { view: "activity" }, `Writer · ${TOPIC}`, null],
  ["The detail of an agent", { view: "participants", participant: "agt_docs" }, "Persistent agent", null],
  ["The detail of a topic", { view: "topics", topic: TOPIC }, "Consumer groups · 1", null],
  ["The detail of a group", { view: "work", group: JOBS }, "Members in scope", null],
  ["The form of an agent", { view: "participants" }, "Add memberships after creating it.", "New agent"],
  ["The form of a topic", { view: "topics" }, "Topic names are permanent.", "New topic"],
  ["The form of a group", { view: "work" }, "A full backlog blocks matching posts.", "New group"],
  ["The form of a broadcast", { view: "topics" }, "You send as yourself.", "Compose a broadcast"],
])("%s has the same HTML while General is the only space as while there are none", async (_, search, shows, opens) => {
  const { store } = await open(search)
  if (opens) await click(button(opens))

  const without = await htmlWith(store, null)

  expect(text()).toContain(shows)
  expect(await htmlWith(store, ONLY_GENERAL)).toBe(without)
})

test.each<[string, string[]]>([
  ["participants", ["Client · Laptop · Agent", "Client · Laptop · Session"]],
  ["topics", [`Client · ${TOPIC}`]],
  ["work", [`Client · ${JOBS}`]],
  ["activity", [`Writer · Client · ${TOPIC}`, "Builder · Client · Laptop"]],
])("the %s view tells what is of another space, and leaves General unnamed", async (view, expected) => {
  await open({ view }, CLIENT)

  for (const words of expected) expect(text()).toContain(words)
  expect(text()).not.toContain("General ·")
  expect(text()).not.toContain(CLIENT)
})

test.each<[string, string[]]>([
  ["participants", ["Laptop · Session · s-builder", "Laptop · Agent"]],
  ["topics", [TOPIC]],
])("the %s view cuts a long space name apart from what comes after it", async (view, rest) => {
  await open({ view }, CLIENT)

  expect(cutAfter("Client")).toEqual(rest)
})

test("a topic counts the subscribers and groups of its own space alone, and removes a pattern by its bare name", async () => {
  const { sent } = await open({ view: "topics", topic: `${CLIENT}/${TOPIC}` }, CLIENT)
  expect(text()).toContain(`Consumer groups · 1`)
  expect(["Builder", "@qa", "Writer", "@docs"].filter((name) => field(`Select ${name} on Laptop`))).toEqual(["Builder", "@qa"])

  await click(field("Select Builder on Laptop"))
  await click(button("Detach (1)"))
  await click(button("Apply to 1"))
  expect(sent).toEqual([{ path: MEMBERSHIP_PATH, body: { instance: "i-s-builder", revision: "1", action: "unsubscribe", value: TOPIC } }])
})

test.each([RELEASES, "**"])("a topic counts who subscribes to %p in a space it is shared with, which has no topic of that name", async (pattern) => {
  const { sent, store } = await open({ view: "topics", topic: RELEASES }, CLIENT)
  await lists(store, { topics: [topic(RELEASES)], agents: [], participants: [{ ...live("s-builder", "Builder"), topics: [pattern] }] })
  expect(topicNames()).toEqual([RELEASES])

  await click(field("Select Builder on Laptop"))
  await click(button("Detach (1)"))
  expect(text()).toContain(`Loses coverage: ${RELEASES}`)
  await click(button("Apply to 1"))
  expect(sent).toEqual([{ path: MEMBERSHIP_PATH, body: { instance: "i-s-builder", revision: "1", action: "unsubscribe", value: pattern } }])
})

test("a session moves to its space as soon as its status tells it", async () => {
  const { store } = await open({ view: "topics", topic: `${CLIENT}/${TOPIC}` }, CLIENT)
  await act(async () => store.setState({ statuses: {} }))
  expect(field("Select Builder on Laptop")).toBeNull()

  await act(async () => store.setState({ statuses: { "s-builder": status("s-builder", CLIENT) } }))
  expect(field("Select Builder on Laptop")).not.toBeNull()
})

test.each<[string, Record<string, SessionStatus>]>([
  ["it has no status", {}],
  ["its status has none", { "s-builder": status("s-builder", null) }],
])("a session whose space is not known, as %s, is neither in a topic of General nor brings one of its own", async (_, statuses) => {
  const { store } = await open({ view: "topics", topic: TOPIC }, CLIENT)
  await lists(store, { topics: [topic(TOPIC)], participants: [{ ...live("s-builder", "Builder"), topics: [TOPIC, BUILDS] }] })
  await act(async () => store.setState({ statuses }))
  expect([field("Select Builder on Laptop"), topicNames()]).toEqual([null, [TOPIC]])

  await act(async () => store.setState({ statuses: { "s-builder": status("s-builder", CLIENT) } }))
  expect([field("Select Builder on Laptop"), topicNames()]).toEqual([null, [TOPIC, `Client · ${TOPIC}`, `Client · ${BUILDS}`]])
})

test("the session of an agent is in the space of the agent, also while it has no status", async () => {
  const { store } = await open({ view: "topics", topic: TOPIC }, CLIENT)
  await lists(store, { participants: [{ ...live("s-docs", "Docs"), agent: "agt_docs" }, { ...live("s-qa", "Tester"), agent: "agt_qa" }] })
  await act(async () => store.setState({ statuses: {} }))

  expect(["Docs", "Tester"].map((name) => field(`Select ${name} on Laptop`) !== null)).toEqual([true, false])
})

test("a topic that only a subscription names is listed in the space of its subscriber, and a pattern is not", async () => {
  const { store } = await open({ view: "topics" }, CLIENT)
  await lists(store, { topics: [] })

  expect(topicNames()).toEqual([TOPIC, `Client · ${TOPIC}`])
})

test("an agent of another space keeps its bare topics and groups in what the hub takes back", async () => {
  const { sent } = await open({ view: "participants", participant: "agt_qa" }, CLIENT)
  expect([field("Unsubscribe from ci.*"), document.querySelector('[aria-label="Unsubscribe from Client · ci.*"]')?.tagName]).toEqual([null, "BUTTON"])

  await click(button("Edit agent"))
  expect(testId("agent-space")).toBeNull()
  await submit()
  await flush()

  expect(sent).toEqual([{ path: `${AGENTS_PATH}/agt_qa`, body: { revision: 3, definition: expect.objectContaining({ topics: ["ci.*"], groups: [JOBS] }) } }])
})

test.each<[string, string | null, Record<string, string>]>([["General unless another is picked", null, {}], ["the picked space", "Client", { space: CLIENT }]])("a new group goes to %s", async (_, picked, expected) => {
  const { sent } = await open({ view: "work" }, CLIENT)
  await click(button("New group"))
  expect(text()).toContain(GROUP_SPACE)
  expect(testId("group-space")!.textContent).toBe("General")

  if (picked) await choose(testId("group-space"), picked)
  await type(document.querySelector<HTMLInputElement>('input[name="name"]'), JOBS)
  await type(document.querySelector<HTMLInputElement>('input[placeholder="ci.*, builds.**"]'), "ci.*")
  expect(text()).toContain(`1 known topics match: ${TOPIC}`)
  await submit()

  expect(sent).toEqual([{ path: GROUPS_PATH, body: { name: JOBS, patterns: ["ci.*"], policy: expect.any(Object), ...expected } }])
})

test("the form of a group offers every space but All spaces, and the form of an agent says which space it gets", async () => {
  await open({ view: "work" }, CLIENT)
  await click(button("New group"))
  expect(await offeredBy(testId("group-space"))).toEqual(["General", "Caudra", "Caudra/Release", "Caudra/Release/Canary", "Client"])
  unmount()

  const { store } = await open({ view: "participants" }, CLIENT)
  await click(button("New agent"))
  expect(testId("agent-space")!.textContent).toBe(AGENT_SPACE)
  await htmlWith(store, ONLY_GENERAL)
  expect(testId("agent-space")).toBeNull()
})

test("only the form of a new topic says that it belongs to General, and only while there are other spaces", async () => {
  const { store } = await open({ view: "topics", topic: `${CLIENT}/${TOPIC}` }, CLIENT)
  const opened = () => [document.querySelector('[role="dialog"] h2')?.textContent, testId("topic-space")?.textContent]
  await click(button("Edit description"))
  expect(opened()).toEqual(["Edit topic", undefined])
  await click(button("Cancel"))

  await click(testId("messaging-new-topic"))
  expect(opened()).toEqual(["New topic", TOPIC_SPACE])
  await htmlWith(store, ONLY_GENERAL)
  expect(opened()).toEqual(["New topic", undefined])
})

test("the boxes that pick a session tell it from one of the same name in another space", async () => {
  const { store } = await open({ view: "participants" }, CLIENT)
  await lists(store, { participants: store.getState().messaging.data!.participants.map((participant) => ({ ...participant, name: "Writer" })) })

  expect([field("Select Writer on Laptop"), field("Select Writer on Client · Laptop")]).not.toContain(null)
})

test("the form of a broadcast says that it stays in General while there are other spaces", async () => {
  const { store } = await open({ view: "topics" }, CLIENT)
  await click(button("Compose a broadcast"))

  expect(await htmlWith(store, ONLY_GENERAL)).not.toContain(BROADCAST_SPACE)
  expect(await htmlWith(store, TEST_SPACES)).toContain(BROADCAST_SPACE)
})

test.each<[string, SpacesView | null, string[]]>([
  ["another space has the same name", TWO_RELEASES, [`Caudra/Release · ${TOPIC}`, `Client/Release · ${TOPIC}`]],
  ["the spaces are not read", null, [`${RELEASE}/${TOPIC}`, `${NEW_SPACE}/${TOPIC}`]],
])("a message goes to the topic whose name it shows, also while %s", async (_, spaces, elsewhere) => {
  const { sent, store } = await open({ view: "topics" }, RELEASE, NEW_SPACE)
  await act(async () => store.setState({ spaces }))
  await click(testId("messaging-compose"))
  const audience = document.querySelector<HTMLSelectElement>('[role="dialog"] select')!
  await act(async () => {
    audience.value = "topic"
    audience.dispatchEvent(new Event("change", { bubbles: true }))
  })
  expect([...document.querySelectorAll<HTMLOptionElement>("#compose-topics option")].map(({ value }) => value)).toEqual([TOPIC, ...elsewhere])

  await type(document.querySelector('input[list="compose-topics"]'), elsewhere[1]!)
  await type(document.querySelector('[role="dialog"] textarea'), MESSAGE)
  await click(button("Preview delivery"))

  expect(sent).toEqual([{ path: PREVIEW_PATH, body: { kind: "topic", target: `${NEW_SPACE}/${TOPIC}`, text: MESSAGE, key: expect.any(String) } }])
})

test("recent traffic sends a broadcast to everyone only while there are no other spaces", async () => {
  const { store } = await open({ view: "overview" }, CLIENT)
  await lists(store, { activity: { items: [{ ...post(1, TOPIC), kind: "broadcast", topic: null }], next: null } })

  expect(testId("overview-message")!.textContent).toContain("Writer → broadcast")
  await htmlWith(store, ONLY_GENERAL)
  expect(testId("overview-message")!.textContent).toContain("Writer → everyone")
})
