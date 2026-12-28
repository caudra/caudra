import { afterEach, expect, mock, test } from "bun:test"
import { act } from "react"

import { ShellContext, type Shell } from "#web/components/shell"
import { MessagingPage, VIEW_LABELS } from "#web/messaging/page"
import { ownedBy } from "#web/messaging/participants"
import { MESSAGING_PATH, SPACE_VIEWS } from "#web/messaging/search"
import { BROADCAST_SPACE, GROUP_SPACE } from "#web/messaging/space-field"
import { pageAddress, pageNamed } from "#web/spaces/space-pages"
import { choose, click, cutAfter, flush, htmlWith, menuOf, mount, offeredBy, saidOfNewHome, shows, testId, testIds, type, unmount } from "#web/test/spaces"
import type { SessionStatus } from "@/events/stream"
import { COMMISSIONS_PATH, type CommissionView } from "@/inbox/api"
import { GENERAL, type SpaceId, type SpaceItem, type SpacesView } from "@/spaces/api"
import { scopedName } from "@/spaces/names"
import { fromSpace, inAndSharedWith, SHARE_ITEM, sharedWith, SPACE_GONE, STOP_SHARING, stopSharingWith } from "@/spaces/text"
import type { AppStore } from "@/store"
import type { Activity, AgentView, Participant, Snapshot, Topic, WorkGroup } from "@/store/messaging"
import { CAUDRA, CLIENT, NEW_SPACE, ONLY_GENERAL, RELEASE, spacesHub, TEST_SPACES, testItem, testStatus, TWO_RELEASES, WITHOUT_CLIENT, type SentEdit } from "@/test/spaces"

const TOPIC = "ci.failures"
/** A topic that only the session of the other space takes. */
const BUILDS = "builds"
/** A topic of General that is shared with Client. */
const RELEASES = "releases"
const SHARED_TOPIC = testItem("topic", RELEASES, RELEASES, { shared: [{ space: CLIENT, access: "read" }] })
const JOBS = "jobs"
const MESSAGE = "The build fails."
const HUB = "node_hub"
const LAPTOP = "node_laptop"
const SNAPSHOT_PATH = "/api/messaging"
const AGENTS_PATH = "/api/agents"
const TOPICS_PATH = "/api/messaging/topics"
const GROUPS_PATH = "/api/messaging/groups"
const MEMBERSHIP_PATH = "/api/messaging/membership"
const PREVIEW_PATH = "/api/messaging/preview"
const SEND_PATH = "/api/messaging/send"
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
const commission = (id: string, requester: string, assignee: string): CommissionView => ({
  id, requester, assignee, state: "in_progress", approval: "none", deadline_ms: null, result: null, reason: null, progress: null, revision: 1, created_ms: 0, updated_ms: 0, text: "Fix the build",
  requester_alias: requester, assignee_alias: assignee, notes: [],
})
const status = (session: string, space?: SpaceId | null) => testStatus(session, "idle", space)

/** What the hub answers to a change. */
const SAVED: Record<string, unknown> = {
  [TOPICS_PATH]: {},
  [GROUPS_PATH]: group(JOBS),
  [MEMBERSHIP_PATH]: { revision: "2", changed: true, saved: "saved" },
  [PREVIEW_PATH]: { confirmation: "c1", topic: null, recipients: [], groups: [], skipped: 0, paused: false },
  [SEND_PATH]: { message_id: "m1", recipients: [], skipped: 0 },
}

/** `name` in each of `spaces`, as the hub lists them. */
const named = (name: string, spaces: SpaceId[]) => spaces.map((space) => scopedName(space, name))

interface Mail {
  participants?: Participant[]
  agents?: AgentView[]
  topics?: string[]
  groups?: string[]
  items?: SpaceItem[]
  statuses?: Record<string, SessionStatus>
  commissions?: CommissionView[]
}

afterEach(() => {
  unmount()
  localStorage.clear()
})

/** Opens the page of `page`, or the one of every space for null, at `search` of a hub with this mail. */
async function openPage(page: SpaceId | null, search: Record<string, string>, { participants = [], agents = [], topics = [], groups = [], items = [], statuses = {}, commissions = [] }: Mail) {
  const sent: { path: string; body: unknown }[] = []
  const openWebhooks = mock()
  const activity = { items: topics.map((name, index) => post(index + 1, name)), next: null }
  const hub = spacesHub({
    answers: {
      [SNAPSHOT_PATH]: {
        participants, topics: topics.map(topic), groups: groups.map(group), activity,
        machines: [{ node: HUB, machine: "Hub", online: true, mail: true }, { node: LAPTOP, machine: "Laptop", online: true, mail: true }], unread: 0, paused: false, next: null,
      },
      [AGENTS_PATH]: agents,
      [ACTIVITY_PATH]: activity,
      [COMMISSIONS_PATH]: { items: commissions, next: null },
      "/api/messaging/status": { facts: { hub: {} } },
    },
    items: { revision: TEST_SPACES.revision, items },
    write: ({ path, body }: SentEdit) => {
      sent.push({ path, body })
      return Response.json(SAVED[path] ?? {})
    },
  })
  const shell = { openWebhooks } as unknown as Shell
  const { store, router } = await mount(hub, <ShellContext.Provider value={shell}><MessagingPage /></ShellContext.Provider>, { at: `${pageAddress(pageNamed("agents"), page)}?${new URLSearchParams(search)}` })
  await act(async () => {
    store.setState({ statuses })
    await store.getState().refreshMessaging()
  })
  await flush()
  return { hub, sent, store, router, read: hub.read, openWebhooks }
}

/** Opens the page of every space, of a hub with a topic and a group in General and in each of `spaces`, and with a session and an agent in General and in the first of them. */
function open(search: Record<string, string>, ...spaces: SpaceId[]) {
  const [space] = spaces
  return openPage(null, search, {
    participants: [live("s-writer", "Writer"), ...(space ? [live("s-builder", "Builder")] : [])],
    agents: [agent("agt_docs", "docs"), ...(space ? [agent("agt_qa", "qa", space)] : [])],
    topics: named(TOPIC, [GENERAL, ...spaces]),
    groups: named(JOBS, [GENERAL, ...spaces]),
    items: [testItem("agent", "agt_docs", "docs"), ...(space ? [testItem("agent", "agt_qa", "qa", { home: space })] : [])],
    statuses: space ? { "s-writer": status("s-writer"), "s-builder": status("s-builder", space) } : {},
  })
}

/** Opens the page of Caudra. It has an agent, a session, a topic and a group, as have General and Release, the space inside it. Client shares an agent and a topic with it. */
const openCaudra = (search: Record<string, string>) => openPage(CAUDRA, search, {
  participants: [live("s-writer", "Writer"), live("s-shipper", "Shipper"), live("s-builder", "Builder")],
  agents: [agent("agt_docs", "docs"), agent("agt_audit", "audit", CLIENT), agent("agt_ship", "ship", RELEASE), agent("agt_qa", "qa", CAUDRA)],
  topics: [TOPIC, scopedName(CLIENT, RELEASES), scopedName(RELEASE, TOPIC), scopedName(CAUDRA, TOPIC)],
  groups: named(JOBS, [GENERAL, RELEASE, CAUDRA]),
  items: [
    testItem("agent", "agt_docs", "docs"), testItem("agent", "agt_ship", "ship", { home: RELEASE }), testItem("agent", "agt_qa", "qa", { home: CAUDRA }),
    testItem("agent", "agt_audit", "audit", { home: CLIENT, shared: [{ space: CAUDRA, access: "use" }] }),
    testItem("topic", scopedName(CLIENT, RELEASES), RELEASES, { home: CLIENT, shared: [{ space: CAUDRA, access: "read" }] }),
  ],
  statuses: { "s-writer": status("s-writer"), "s-shipper": status("s-shipper", RELEASE), "s-builder": status("s-builder", CAUDRA) },
  commissions: [commission("com_asked", "agt_qa", "agt_docs"), commission("com_taken", "agt_docs", "agt_audit"), commission("com_apart", "agt_docs", "agt_ship")],
})

const text = () => document.body.textContent ?? ""
const button = (name: string) => [...document.querySelectorAll("button")].find(({ textContent }) => textContent!.trim() === name)!
const field = (label: string) => document.querySelector<HTMLInputElement>(`input[aria-label="${label}"]`)
/** What each row of a list calls its thing, and what it says of where that is from. */
const listed = (row: string) => testIds(row).map((shown) => [shown.querySelector(".font-medium")!.textContent, testId("item-place", shown)?.textContent ?? ""])
const topicsListed = () => listed("topic-row")
const dialogTitle = () => document.querySelector('[role="dialog"] h2')?.textContent ?? ""
const composeTopic = () => document.querySelector<HTMLInputElement>('input[list="compose-topics"]')
const submit = () => act(async () => document.querySelector<HTMLFormElement>('[role="dialog"] form')!.requestSubmit())

/** Picks the option `value` in the form of a message. */
async function pickOption(value: string) {
  const select = document.querySelector(`[role="dialog"] option[value="${value}"]`)!.closest("select")!
  await act(async () => {
    select.value = value
    select.dispatchEvent(new Event("change", { bubbles: true }))
  })
}

/** Opens the form of a message to a topic. */
async function composeToTopic() {
  await click(testId("messaging-compose"))
  await pickOption("topic")
}

async function previewMessage() {
  await type(document.querySelector('[role="dialog"] textarea'), MESSAGE)
  await click(button("Preview delivery"))
}

const lists = (store: AppStore, change: Partial<Snapshot>) =>
  act(async () => store.setState(({ messaging }) => ({ messaging: { ...messaging, data: { ...messaging.data!, ...change } } })))

test.each<[string, Record<string, string>, string, string | null]>([
  ["The overview", { view: "overview" }, "Recent traffic", null],
  ["The view of participants", { view: "participants" }, "1 agent, 1 session", null],
  ["The view of topics", { view: "topics" }, "All topics", null],
  ["The view of work", { view: "work" }, "Commissions do not use consumer groups.", null],
  ["The view of activity", { view: "activity" }, `Writer · ${TOPIC}`, null],
  ["The detail of an agent", { view: "participants", participant: "agt_docs" }, "Listens to", null],
  ["The detail of a topic", { view: "topics", topic: TOPIC }, "Consumer groups · 1", null],
  ["The detail of a group", { view: "work", group: JOBS }, "Members in scope", null],
  ["The form of an agent", { view: "participants" }, "Permission mode", "New agent"],
  ["The form of a topic", { view: "topics" }, "Its name cannot change later.", "New topic"],
  ["The form of a group", { view: "work" }, "A full backlog blocks matching posts.", "New group"],
  ["The form of a broadcast", { view: "topics" }, "You send as yourself.", "Compose a broadcast"],
])("%s has the same HTML while General is the only space as while there are none", async (_, search, shown, opens) => {
  const { store } = await open(search)
  if (opens) await click(button(opens))

  const without = await htmlWith(store, null)

  expect(text()).toContain(shown)
  expect(await htmlWith(store, ONLY_GENERAL)).toBe(without)
})

test.each<[string, string[]]>([
  ["participants", ["General · Laptop · Session", "Client · Laptop · Session"]],
  ["work", [`Client · ${JOBS}`]],
  ["activity", [`Writer · Client · ${TOPIC}`, "Builder · Client · Laptop"]],
])("the %s view of every space names the ones that sessions, groups and messages are of", async (view, expected) => {
  await open({ view }, CLIENT)

  for (const words of expected) expect(text()).toContain(words)
  expect(text()).not.toContain(CLIENT)
})

test.each<[string, string, string[][]]>([
  ["participants", "agent-row", [["@docs", "General"], ["@qa", "Client"], ["Writer", ""], ["Builder", ""]]],
  ["topics", "topic-row", [[TOPIC, "General"], [TOPIC, "Client"]]],
])("the %s view of every space says which one an agent or topic is of", async (view, row, expected) => {
  await open({ view }, CLIENT)

  expect(listed(row)).toEqual(expected)
})

test("the line of a session cuts a long space name apart from what comes after it", async () => {
  await open({ view: "participants" }, CLIENT)

  expect(cutAfter("Client")).toContain("Laptop · Session · s-builder")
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
  const { sent } = await openPage(null, { view: "topics", topic: RELEASES }, {
    participants: [{ ...live("s-builder", "Builder"), topics: [pattern] }], topics: [RELEASES], items: [SHARED_TOPIC], statuses: { "s-builder": status("s-builder", CLIENT) },
  })
  expect(topicsListed()).toEqual([[RELEASES, "General, shared with Client"]])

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
  expect([field("Select Builder on Laptop"), topicsListed()]).toEqual([null, [[TOPIC, "General"]]])

  await act(async () => store.setState({ statuses: { "s-builder": status("s-builder", CLIENT) } }))
  expect([field("Select Builder on Laptop"), topicsListed()]).toEqual([null, [[TOPIC, "General"], [TOPIC, "Client"], [BUILDS, "Client"]]])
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

  expect(topicsListed()).toEqual([[TOPIC, "General"], [TOPIC, "Client"]])
})

test.each<[string, SpaceId | null, string, string[]]>([
  ["every space", null, inAndSharedWith("General", ["Client"]), ["Edit description…", SHARE_ITEM, stopSharingWith("Client"), "Archive…"]],
  ["its own space", GENERAL, sharedWith(["Client"]), ["Edit description…", SHARE_ITEM, stopSharingWith("Client"), "Archive…"]],
  ["the space it is shared with", CLIENT, fromSpace("General", "read"), [STOP_SHARING]],
])("a shared topic that has no post and no subscriber is listed on the page of %s, where the share can end", async (_, page, place, offered) => {
  await openPage(page, { view: "topics" }, { items: [SHARED_TOPIC] })

  expect(topicsListed()).toEqual([[RELEASES, place]])
  expect(await menuOf(testId("topic-menu"))).toEqual(offered)
})

test.each<[string, Partial<Topic>, string[]]>([
  ["a subscription alone names", { revision: 0 }, []],
  ["has a post", { revision: 0, count: 1 }, [SHARE_ITEM]],
  ["has a description", {}, [SHARE_ITEM]],
])("a topic that %s can be shared once the hub knows it", async (_, change, offered) => {
  const { store } = await open({ view: "topics" }, CLIENT)
  await lists(store, { topics: [{ ...topic(TOPIC), ...change }] })

  expect(await menuOf(testId("topic-menu"))).toEqual(["Edit description…", ...offered, "Archive…"])
})

test("an agent names its topics after its space, and the hub gets them and its groups back bare", async () => {
  const { sent } = await open({ view: "participants", participant: "agt_qa" }, CLIENT)
  await click(document.querySelector<HTMLElement>('[aria-label="Unsubscribe from Client · ci.*"]'))
  await click(button("Apply to 1"))

  expect(sent).toEqual([{ path: `${AGENTS_PATH}/agt_qa`, body: { revision: 3, definition: expect.objectContaining({ topics: [], groups: [JOBS] }) } }])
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
  await composeToTopic()
  expect([...document.querySelectorAll<HTMLOptionElement>("#compose-topics option")].map(({ value }) => value)).toEqual([TOPIC, ...elsewhere])

  await type(composeTopic(), elsewhere[1]!)
  await previewMessage()

  expect(sent).toEqual([{ path: PREVIEW_PATH, body: { kind: "topic", target: `${NEW_SPACE}/${TOPIC}`, text: MESSAGE, key: expect.any(String) } }])
})

test.each<[string, string, string]>([
  ["a new topic is one of the space", BUILDS, scopedName(CAUDRA, BUILDS)],
  ["a topic of the space", TOPIC, scopedName(CAUDRA, TOPIC)],
  ["a topic shared with the space", RELEASES, scopedName(CLIENT, RELEASES)],
  ["a topic by the name it shows", `Client · ${RELEASES}`, scopedName(CLIENT, RELEASES)],
])("on the page of a space a message goes to the topic that the user types: %s", async (_, typed, target) => {
  const { sent } = await openCaudra({ view: "topics" })
  await composeToTopic()
  await type(composeTopic(), typed)
  expect([composeTopic()!.value, shows("new-thing-space")]).toEqual([typed, false])
  await previewMessage()

  expect(sent).toEqual([{ path: PREVIEW_PATH, body: expect.objectContaining({ kind: "topic", target }) }])
})

test("only a message to a topic that does not exist asks for its space, and another space makes it another message", async () => {
  const { hub, store } = await open({ view: "topics" }, CLIENT)
  await composeToTopic()
  const asks = async (typed: string) => {
    await type(composeTopic(), typed)
    return shows("new-thing-space")
  }
  expect([await asks(""), await asks(TOPIC), await asks(`Client · ${TOPIC}`), await asks(BUILDS)]).toEqual([false, false, false, true])

  hub.write = () => Promise.reject(new Error("The hub is away."))
  const failed = () => document.querySelector('[role="dialog"] [role="alert"]') !== null
  await previewMessage()
  expect(failed()).toBe(true)
  await choose(testId("new-thing-space"), "Client")
  expect(failed()).toBe(false)
  await click(button("Preview delivery"))
  const [first, second] = hub.sent.map(({ body }) => body as { target: string; key: string })
  expect([first!.target, second!.target, first!.key === second!.key]).toEqual([BUILDS, scopedName(CLIENT, BUILDS), false])

  await htmlWith(store, WITHOUT_CLIENT)
  expect(saidOfNewHome(button("Preview delivery"))).toEqual([SPACE_GONE, true])
  await pickOption("direct")
  await pickOption("agt_docs")
  expect([shows("new-thing-space"), button("Preview delivery").disabled]).toEqual([false, false])
})

/** Opens the preview of a message to the topic `key`, which reaches an agent of General, and an agent and a work group of Caudra. */
async function previewTo(key: string) {
  const page = await openCaudra({ view: "topics" })
  const to = (target: string, name: string) => ({ name, node: LAPTOP, target, patterns: ["ci.*"], may_wake: true })
  page.hub.write = () => Response.json({ ...SAVED[PREVIEW_PATH] as object, topic: key, recipients: [to("agt_docs", "docs"), to("agt_qa", scopedName(CAUDRA, "qa"))], groups: [scopedName(CAUDRA, JOBS)] })
  await composeToTopic()
  await type(composeTopic(), TOPIC)
  await previewMessage()
  return page
}

test("the preview of a message to a topic says whose the topic, its recipients and its work groups are, also those of General, while there are other spaces", async () => {
  const { store } = await previewTo(TOPIC)

  for (const said of [`Topic: General · ${TOPIC}`, "General · docs · Laptop", "Caudra · qa · Laptop", `Caudra · ${JOBS} · One work item`]) expect(text()).toContain(said)
  const undivided = await htmlWith(store, ONLY_GENERAL)
  for (const said of ["Topic:", "General ·"]) expect(undivided).not.toContain(said)
})

test("the preview keeps names of different spaces apart by their IDs while the spaces are not read", async () => {
  const { store } = await previewTo(scopedName(CAUDRA, TOPIC))
  await act(async () => store.setState({ spaces: null }))

  for (const said of [`Topic: ${CAUDRA}/${TOPIC}`, `${CAUDRA}/qa · Laptop`, `${CAUDRA}/${JOBS} · One work item`]) expect(text()).toContain(said)
})

test("a message to a space that was deleted after its preview says so in its form", async () => {
  const { hub } = await previewTo(scopedName(CAUDRA, TOPIC))
  hub.write = () => Response.json({ reason: "messaging_refused", detail: "unknown_space" }, { status: 409 })
  await click(button("Confirm and send"))

  expect([document.querySelector('[role="dialog"] [role="alert"]')?.textContent, composeTopic()?.value]).toEqual([SPACE_GONE, TOPIC])
})

test("a message goes where its preview said, also when a topic of the name it was written to appears meanwhile", async () => {
  const { sent, store } = await open({ view: "topics" }, CLIENT)
  await composeToTopic()
  await type(composeTopic(), BUILDS)
  await choose(testId("new-thing-space"), "Client")
  await previewMessage()
  await lists(store, { topics: [topic(BUILDS)] })
  await click(button("Confirm and send"))

  const post = { kind: "topic", target: scopedName(CLIENT, BUILDS), text: MESSAGE, key: (sent[0]!.body as { key: string }).key }
  expect(sent).toEqual([{ path: PREVIEW_PATH, body: post }, { path: SEND_PATH, body: { ...post, confirmation: "c1" } }])
})

test("recent traffic sends a broadcast to everyone only while there are no other spaces", async () => {
  const { store } = await open({ view: "overview" }, CLIENT)
  await lists(store, { activity: { items: [{ ...post(1, TOPIC), kind: "broadcast", topic: null }], next: null } })

  expect(testId("overview-message")!.textContent).toContain("Writer → broadcast")
  await htmlWith(store, ONLY_GENERAL)
  expect(testId("overview-message")!.textContent).toContain("Writer → everyone")
})

test.each<[string, SpaceId | null, string | null, SpaceId]>([
  ["General from the page of every space", null, null, GENERAL],
  ["the space picked on the page of every space", null, "Client", CLIENT],
  ["General from its own page", GENERAL, null, GENERAL],
  ["the space whose page is open", CLIENT, null, CLIENT],
])("a new group and a new topic go to %s", async (_, page, picked, space) => {
  const { sent } = await openPage(page, { view: "work" }, { topics: named(TOPIC, [GENERAL, CLIENT]) })
  await click(button("New group"))
  expect([shows("new-thing-space"), text().includes(GROUP_SPACE), dialogTitle().includes("Client")]).toEqual([page === null, page === null, page === CLIENT])
  if (picked) await choose(testId("new-thing-space"), picked)
  await type(document.querySelector<HTMLInputElement>('input[name="name"]'), JOBS)
  await type(document.querySelector<HTMLInputElement>('input[placeholder="ci.*, builds.**"]'), "ci.*")
  expect(text()).toContain(`1 known topics match: ${TOPIC}`)
  await submit()

  await click(testId("messaging-new-topic"))
  expect([shows("new-thing-space"), dialogTitle().includes("Client")]).toEqual([page === null, page === CLIENT])
  if (picked) await choose(testId("new-thing-space"), picked)
  await type(testId("topic-name"), BUILDS)
  await submit()

  expect(sent).toEqual([
    { path: GROUPS_PATH, body: { name: JOBS, patterns: ["ci.*"], policy: expect.any(Object), ...(space !== GENERAL && { space }) } },
    { path: TOPICS_PATH, body: { name: scopedName(space, BUILDS), description: "", archived: false, revision: 0 } },
  ])
})

test("a new group goes to General once every other space is deleted, also the picked one", async () => {
  const { sent, store } = await openPage(null, { view: "work" }, {})
  await click(button("New group"))
  await choose(testId("new-thing-space"), "Client")
  await type(document.querySelector<HTMLInputElement>('input[name="name"]'), JOBS)
  await type(document.querySelector<HTMLInputElement>('input[placeholder="ci.*, builds.**"]'), "ci.*")
  await htmlWith(store, ONLY_GENERAL)
  await submit()

  expect(sent).toEqual([{ path: GROUPS_PATH, body: { name: JOBS, patterns: ["ci.*"], policy: expect.any(Object) } }])
})

test("the form of a group offers every space but All spaces", async () => {
  await open({ view: "work" }, CLIENT)
  await click(button("New group"))

  expect(await offeredBy(testId("new-thing-space"))).toEqual(["General", "Caudra", "Caudra/Release", "Caudra/Release/Canary", "Client"])
})

test("only the form of a new topic asks for its space, and only while there are other spaces", async () => {
  const { store } = await open({ view: "topics", topic: `${CLIENT}/${TOPIC}` }, CLIENT)
  const opened = () => [dialogTitle(), shows("new-thing-space")]
  await click(button("Edit description"))
  expect(opened()).toEqual(["Edit topic", false])
  await click(button("Cancel"))

  await click(testId("messaging-new-topic"))
  expect(opened()).toEqual(["New topic", true])
  await htmlWith(store, ONLY_GENERAL)
  expect(opened()).toEqual(["New topic", false])
})

test.each<[string, string]>([
  ["", "participants"],
  ["overview", "participants"],
  ["inbox", "participants"],
  ["map", "participants"],
  ["topics", "topics"],
])("the page of a space has the views of that space alone, and for the view %p in the address it shows %s", async (view, shown) => {
  const { openWebhooks } = await openCaudra({ view })

  expect(testId("messaging")!.dataset.view).toBe(shown)
  expect([...document.querySelectorAll("nav a")].map(({ textContent }) => textContent)).toEqual(SPACE_VIEWS.map((known) => VIEW_LABELS[known]))
  await click(testId("messaging-webhooks"))
  expect(openWebhooks).toHaveBeenCalledTimes(1)
})

test("what only the page of every space can show opens there", async () => {
  const { router } = await openCaudra({ view: "participants", participant: "agt_qa" })
  await click(button("Map"))

  expect([router.state.location.pathname, router.state.location.search as unknown]).toEqual([MESSAGING_PATH, { view: "map", participant: "agt_qa" }])
})

test("a space lists its own agents, then those shared with it, then the sessions in it and in the spaces inside it", async () => {
  await openCaudra({ view: "participants" })

  expect(listed("agent-row")).toEqual([["@qa", ""], ["@audit", fromSpace("Client", "use")], ["Shipper", ""], ["Builder", ""]])
  expect(text()).toContain("2 agents, 2 sessions")
  expect(cutAfter("Release")).toEqual(["Laptop · Session · s-shipper"])
})

test("a search and a machine in the address stay within the space", async () => {
  await openCaudra({ view: "participants", node: HUB })
  expect([listed("agent-row").length, shows("messaging-scope")]).toEqual([4, false])

  await type(field("Search agents and sessions"), "docs")
  expect(listed("agent-row")).toEqual([])
  await type(field("Search agents and sessions"), "audit")
  expect(listed("agent-row")).toEqual([["@audit", fromSpace("Client", "use")]])
})

test("an agent that another space shares is changed there, and not with the others of the list", async () => {
  const { sent } = await openCaudra({ view: "participants", participant: "agt_audit" })
  expect(["Edit agent", "Change memberships", "Turn on"].filter(button)).toEqual([])
  expect(text()).toContain(ownedBy("Client"))

  await click(field("Select all you can change"))
  await click(button("Change memberships (3)"))
  await type(field("Topic pattern"), "news")
  await click(button("Apply to 3"))
  expect(sent.map(({ path }) => path)).toEqual([`${AGENTS_PATH}/agt_qa`, MEMBERSHIP_PATH, MEMBERSHIP_PATH])
})

/** Subscribes each listed agent to releases in its own space. */
const subscribeAgents = (store: AppStore) => lists(store, {
  agents: store.getState().messaging.data!.agents.map((listed) => ({ ...listed, revision: { ...listed.revision!, definition: { ...listed.revision!.definition, topics: [scopedName(listed.space ?? GENERAL, RELEASES)] } } })),
})

test.each<[string, (store: AppStore) => Promise<void>, string, string[]]>([
  ["subscribed to", () => click(button("Attach participants")), "Attach (2)", [MEMBERSHIP_PATH, `${AGENTS_PATH}/agt_qa`]],
  ["unsubscribed from", subscribeAgents, "Detach (1)", [`${AGENTS_PATH}/agt_qa`]],
])("an agent that another space shares is not %s a topic here, neither alone nor with the others", async (_, prepare, action, changed) => {
  const { sent, store } = await openCaudra({ view: "topics", topic: scopedName(CLIENT, RELEASES) })
  await prepare(store)
  expect(["@audit", "@qa"].map((name) => field(`Select ${name} on Laptop`)!.disabled)).toEqual([true, false])
  expect(text()).toContain(ownedBy("Client"))

  await click([...document.querySelectorAll("label")].find(({ textContent }) => textContent!.trim() === "Select all editable")!.querySelector("input"))
  await click(button(action))
  await click(button(`Apply to ${changed.length}`))
  expect(sent.map(({ path }) => path)).toEqual(changed)
})

test("the note on a shared agent leads to it in its own space", async () => {
  const { router } = await openCaudra({ view: "participants", participant: "agt_audit" })
  await click(button("Open in Client"))

  expect([router.state.location.pathname, router.state.location.search as unknown]).toEqual([pageAddress(pageNamed("agents"), CLIENT), { view: "participants", participant: "agt_audit" }])
})

test("a space has its own groups, and the commissions its agents ask for or work on", async () => {
  await openCaudra({ view: "work" })

  expect([...document.querySelectorAll("button[aria-current].grid .font-medium")].map(({ textContent }) => textContent)).toEqual([JOBS])
  expect(["com_asked", "com_taken", "com_apart"].filter((id) => text().includes(id))).toEqual(["com_asked", "com_taken"])
})

test.each<[string, SpaceId | null, Record<string, string>, string]>([
  ["a space asks for the messages of that space", CAUDRA, {}, `space=${CAUDRA}`],
  ["every space asks for them all", null, {}, ""],
  ["a topic asks for all of its messages, on the page of a space too", CAUDRA, { topic: TOPIC }, `topic=${TOPIC}`],
  ["a session asks for all of its messages, on the page of a space too", CAUDRA, { session: "s-writer" }, "session=s-writer"],
])("the activity of %s", async (_, page, search, asked) => {
  const { read } = await openPage(page, { view: "activity", ...search }, { topics: [TOPIC] })

  expect([...new Set(read.filter((path) => path.startsWith(ACTIVITY_PATH)))]).toEqual([`${ACTIVITY_PATH}?${asked}`])
})
