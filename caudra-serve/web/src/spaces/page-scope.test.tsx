import { afterEach, expect, mock, spyOn, test } from "bun:test"
import { act, type ComponentType } from "react"

import { AppsPage } from "#web/apps/manage/apps-page"
import { ShellContext, type Shell } from "#web/components/shell"
import { ComputersPage } from "#web/computers/computers-page"
import { HubMemoryPage } from "#web/memory/collections-page"
import { MessagingPage } from "#web/messaging/page"
import type { MessagingSearch } from "#web/messaging/model"
import { SecretsPage } from "#web/spaces/secrets-page"
import { pageAddress, pageNamed, type SpacePageId } from "#web/spaces/space-pages"
import { buttonNamed, click, flush, menuOf, mount, pause, pickFromMenu, saveButton, shows, testId, testIds, type, unmount } from "#web/test/spaces"
import { APPS_PATH } from "@/apps/api"
import { summary } from "@/apps/fixture"
import type { BrowserProfile } from "@/browser/schema"
import { computersPath, type Computer, type RuntimeStatus } from "@/computers/api"
import { UPDATES_ROUTE } from "@/computers/updates"
import { ENV_READ_OPERATION, ENV_WRITE_OPERATION, envPath, type EnvReply } from "@/env/api"
import { HUB_PROJECTS_PATH } from "@/hub-projects/api"
import { nodePrefix, SELF_NODE } from "@/lib/node"
import { collectionsPath, HUB_MEMORY, type MemoryCollection } from "@/memory/api"
import { LOCAL_SECTION } from "@/memory/text"
import { capabilitiesPath } from "@/settings/api"
import { GENERAL, SPACE_ITEMS_PATH, type ItemKind, type SpaceId, type SpaceItem } from "@/spaces/api"
import { isMovable, staysHere } from "@/spaces/model"
import { scopedName } from "@/spaces/names"
import { alsoInside, CANCEL, CONTENTS_FAILED, countIn, fromSpace, inAndSharedWith, KIND_NAMES, moreElsewhere, MOVE_ITEM, READING_CONTENTS, SHARE_ITEM, sharedWith, STOP_SHARING, TRY_AGAIN } from "@/spaces/text"
import type { AgentView } from "@/store/messaging"
import { CANARY, CAUDRA, CLIENT, RELEASE, spacesHub, TEST_SPACES, testItem, written, type SentEdit, type SpacesHub } from "@/test/spaces"

const NODE = "node_hub"
const NEXT_REVISION = TEST_SPACES.revision + 1
const PROFILES_PATH = `${nodePrefix(SELF_NODE)}/browser/profiles`

interface Thing {
  name: string
  home: SpaceId
  shared?: SpaceItem["shared"]
}

/** What Client shares with Caudra. */
const BRAVO: Thing = { name: "bravo", home: CLIENT, shared: [{ space: CAUDRA, access: "use" }] }
/** Things of every space, one of which Canary shares with Release, the space around it. */
const THINGS: Thing[] = [
  { name: "alpha", home: GENERAL },
  BRAVO,
  { name: "delta", home: RELEASE },
  { name: "echo", home: CAUDRA },
  { name: "foxtrot", home: CANARY, shared: [{ space: RELEASE, access: "use" }] },
  { name: "golf", home: CLIENT },
]

/** What the pages list of the {@link THINGS}, each with what its row says of where it is from, and what they say of the rest. */
const PAGES: [SpaceId | null, string[][], string | undefined][] = [
  [null, [["alpha", "General"], ["bravo", inAndSharedWith("Client", ["Caudra"])], ["delta", "Release"], ["echo", "Caudra"], ["foxtrot", inAndSharedWith("Canary", ["Release"])], ["golf", "Client"]], undefined],
  [GENERAL, [["alpha", ""]], moreElsewhere(5)],
  [CAUDRA, [["echo", ""], ["bravo", fromSpace("Client", "use")]], `${alsoInside("Caudra")} ${countIn(2, "Release")}, ${countIn(1, "Canary")}${moreElsewhere(2)}`],
  [RELEASE, [["delta", ""], ["foxtrot", fromSpace("Canary", "use")]], moreElsewhere(4)],
  [CANARY, [["foxtrot", sharedWith(["Release"])]], moreElsewhere(5)],
  [CLIENT, [["bravo", sharedWith(["Caudra"])], ["golf", ""]], moreElsewhere(4)],
]

interface Listed {
  kind: ItemKind
  page: SpacePageId
  Page: ComponentType
  /** Opens the list where the page has several. */
  search?: MessagingSearch & { tab?: "local" }
  /** The test ID of its rows. */
  row: string
  idOf: (thing: Thing) => string
  /** What the hub answers while it has these things. */
  answers: (things: Thing[]) => Record<string, unknown>
}

const idIn = ({ name, home }: Thing) => scopedName(home, name)

const agentsAndTopics = (agents: AgentView[], topics: string[]) => ({
  "/api/messaging": {
    participants: [], topics: topics.map((name) => ({ name, count: 0, latest_ms: null, revision: 1, archived: false, description: "" })), groups: [], activity: { items: [], next: null },
    machines: [{ node: NODE, machine: "Hub", online: true, mail: true }], unread: 0, paused: false, next: null,
  },
  "/api/agents": agents,
  "/api/messaging/status": { facts: { hub: {} } },
})
const agent = (id: string, { name, home }: Thing): AgentView => ({
  agent: { id, node: NODE, lifecycle: "active", seen_ms: 0 }, alias: { alias: name, requires_agent_id: false }, conversation: null, space: home, revision: null,
})

const memory = (collections: Partial<MemoryCollection>[], projects: unknown[] = []) => ({
  [collectionsPath(HUB_MEMORY)]: { revision: "1", collections: collections.map((collection) => ({
    kind: "shared", description: "", belongs: "", excludes: "", sensitive: false, everywhere: true, targets: [], created_by: "operator", origin_node: null, generation: "1", created_ms: 0, updated_ms: 0, revision: 1, note_count: 0, tokens: 0, members: [], ...collection,
  })) },
  [HUB_PROJECTS_PATH]: { projects, unbound: [] },
})
const projectId = ({ name }: Thing) => `prj_${name}`
const stateDirectory = ({ name }: Thing) => `${name}-0123456789abcdef`

const RUNTIME: RuntimeStatus = { installed: true, install: { state: "idle" }, failed: [] }
const computer = (id: string, { name }: Thing): Computer => ({
  name, id, image: "ghcr.io/caudra/computer-dev-ubuntu:latest", image_id: "dev-ubuntu", image_digest: null, state: "stopped", cpus: 2, memory_mib: 4096, disk_gib: 16, next_start: null, revision: 0,
  network: "public", project: null, created_by: "user", created_ms: 1, used_ms: 0, capabilities: { desktop: false, a11y: false, user: "ubuntu" },
})

/** The things as secrets, which the server lists apart for General and the other spaces. */
const secrets = (things: Thing[]) => {
  const reply: EnvReply = {
    revision: "1", set: [], pass: [], host: [], session_secrets: [], lent: [],
    remembered: things.filter(({ home }) => home === GENERAL).map(({ name }) => ({ name })),
    space_secrets: things.filter(({ home }) => home !== GENERAL).map(({ name, home }) => ({ name, space: home, path: "" })),
  }
  return { [capabilitiesPath(SELF_NODE)]: { version: 1, operations: [ENV_READ_OPERATION, ENV_WRITE_OPERATION] }, [envPath(SELF_NODE)]: reply }
}
const profile = ({ name }: Thing): BrowserProfile => ({ name, createdMs: 0, running: false, projects: [], filterLists: [], extensions: [] })

const Messaging = () => <ShellContext.Provider value={{} as Shell}><MessagingPage /></ShellContext.Provider>

const AGENTS: Listed = {
  kind: "agent", page: "agents", Page: Messaging, search: { view: "participants" }, row: "agent-row", idOf: ({ name }) => `agt_${name}`,
  answers: (things) => agentsAndTopics(things.map((thing) => agent(AGENTS.idOf(thing), thing)), []),
}
const TOPICS: Listed = {
  kind: "topic", page: "agents", Page: Messaging, search: { view: "topics" }, row: "topic-row", idOf: idIn,
  answers: (things) => agentsAndTopics([], things.map(idIn)),
}
const COLLECTIONS: Listed = {
  kind: "memory", page: "memory", Page: HubMemoryPage, row: "memory-collection", idOf: ({ name }) => name,
  answers: (things) => memory(things.map(({ name }) => ({ id: name }))),
}
const PROJECT_NOTES: Listed = {
  kind: "project", page: "memory", Page: HubMemoryPage, search: { tab: "local" }, row: "memory-collection", idOf: projectId,
  answers: (things) => memory(things.map((thing) => ({ id: `local:${thing.name}`, kind: "local", project: stateDirectory(thing) })), things.map((thing) => ({
    id: projectId(thing), name: thing.name, description: "", kind: "git", issued_by: "self", revision: 1, created_ms: 0, aliases: [], evidence: { remotes: [], roots: 0, names: [], packages: [] },
    folders: [{ node: null, managed: false, local_id: stateDirectory(thing), path: `/work/${thing.name}`, state: "bound", candidates: [] }],
  }))),
}
const COMPUTERS: Listed = {
  kind: "computer", page: "computers", Page: ComputersPage, row: "computer-row", idOf: ({ name }) => `cmp_${name}`,
  answers: (things) => ({ [computersPath()]: things.map((thing) => computer(COMPUTERS.idOf(thing), thing)), [`${computersPath()}/runtime`]: RUNTIME, [`${computersPath()}/images`]: [] }),
}
const APPS: Listed = { kind: "app", page: "apps", Page: AppsPage, row: "app-row", idOf: ({ name }) => name, answers: (things) => ({ [APPS_PATH]: { apps: things.map(({ name }) => summary({ name })) } }) }
const SECRETS: Listed = { kind: "secret", page: "secrets", Page: SecretsPage, row: "env-secret", idOf: idIn, answers: secrets }
const PROFILES: Listed = { kind: "browser_profile", page: "secrets", Page: SecretsPage, row: "browser-profile", idOf: ({ name }) => name, answers: () => secrets([]) }

const WITH_MENU = [AGENTS, TOPICS, COLLECTIONS, COMPUTERS, APPS, SECRETS, PROFILES].map((listed) => [KIND_NAMES[listed.kind], listed] as const)
const EVERY_KIND = [...WITH_MENU, [LOCAL_SECTION, PROJECT_NOTES] as const]

afterEach(() => {
  unmount()
  mock.restore()
})

const itemsOf = ({ kind, idOf }: Listed, things: Thing[]) => things.map((thing) => testItem(kind, idOf(thing), thing.name, { home: thing.home, shared: thing.shared ?? [] }))

/** Every change is accepted. The computers page asks with a POST which updates run. */
const answerWrite = ({ path }: SentEdit) => (path.endsWith(UPDATES_ROUTE) ? Response.json({ jobs: [] }) : written())

/** Opens the page of `space`, or the one of every space for null, of a hub that has `things`. */
async function open(listed: Listed, space: SpaceId | null, { things = THINGS, search, ...start }: Partial<SpacesHub> & { things?: Thing[]; search?: MessagingSearch } = {}) {
  const profiles = listed === PROFILES ? things.map(profile) : []
  spyOn(globalThis, "fetch").mockImplementation((async (path: string) => (path === PROFILES_PATH ? Response.json(profiles) : new Promise<Response>(() => undefined))) as unknown as typeof globalThis.fetch)
  const hub = spacesHub({ answers: listed.answers(things), items: { revision: TEST_SPACES.revision, items: itemsOf(listed, things) }, write: answerWrite, ...start })
  const query = new URLSearchParams({ ...listed.search, ...search } as Record<string, string>)
  const { store, router } = await mount(hub, <listed.Page />, { at: `${pageAddress(pageNamed(listed.page), space)}?${query}` })
  await act(async () => {
    void store.getState().refreshMessaging()
    await store.getState().refreshSpaceItems()
  })
  await flush()
  return { hub, store, router }
}

const NAMES = THINGS.map(({ name }) => name)
const nameIn = (row: HTMLElement) => NAMES.find((name) => row.textContent!.includes(name))
/** The rows of the page, each by the name of its thing and what it says of where that is from. */
const rows = ({ row }: Listed) => testIds(row).map((shown) => [nameIn(shown), testId("item-place", shown)?.textContent ?? ""])
const names = (listed: Listed) => rows(listed).map(([name]) => name)
const menuIn = (row: HTMLElement | undefined) => row?.querySelector<HTMLElement>('[aria-haspopup="menu"]') ?? null
const foot = () => testId("page-foot")?.textContent
const linkIn = (space: string) => [...testId("page-foot-inside")!.querySelectorAll("a")].find(({ textContent }) => textContent!.endsWith(space))!

test.each(EVERY_KIND)("%s: the page of a space lists its own, then those shared with it, and tells what else there is", async (_, listed) => {
  const { router } = await open(listed, null)
  for (const page of PAGES) {
    await act(() => router.navigate({ to: pageAddress(pageNamed(listed.page), page[0]), search: listed.search ?? {} }))
    await flush()
    expect([page[0], rows(listed), foot()]).toEqual(page)
  }
})

test.each(EVERY_KIND)("%s: behind each number of the foot is a list of as many", async (_, listed) => {
  const { router } = await open(listed, CAUDRA)
  const behind: Record<string, number> = {}
  for (const space of ["Release", "Canary"]) {
    await click(linkIn(space))
    behind[space] = rows(listed).length
    await act(async () => {
      router.history.back()
      await router.load()
    })
  }
  expect(foot()).toStartWith(`${alsoInside("Caudra")} ${countIn(behind.Release!, "Release")}, ${countIn(behind.Canary!, "Canary")}`)

  await click(testId("page-foot-elsewhere"))
  expect(names(listed)).toEqual(NAMES)
})

test.each<[string, Listed, string, MessagingSearch]>([
  [KIND_NAMES.agent, AGENTS, "Search agents and sessions", { status: "sleeping" }],
  [KIND_NAMES.topic, TOPICS, "Search topics", { status: "managed" }],
])("%s: a search and a filter change no number of the foot, and do not come along to the page behind it", async (_, listed, label, search) => {
  await open(listed, CAUDRA, { search })
  const whole = foot()
  await type(document.querySelector<HTMLElement>(`input[aria-label="${label}"]`), "echo")
  expect([names(listed), foot()]).toEqual([["echo"], whole])

  await click(linkIn("Release"))
  expect(names(listed)).toEqual(["delta", "foxtrot"])
})

test("the foot leads to the list it counts, also when the address names a view that no space has", async () => {
  await open(AGENTS, CAUDRA, { search: { view: "inbox" } })
  await click(testId("page-foot-elsewhere"))

  expect(names(AGENTS)).toEqual(NAMES)
})

const isAboutSpaces = (label: string | null) => label === MOVE_ITEM || label === SHARE_ITEM || label!.startsWith(STOP_SHARING)

test.each(WITH_MENU)("%s: the menu moves and shares what the space has, and only leaves what another shares with it", async (_, listed) => {
  await open(listed, CAUDRA)
  const [own, sharedIn] = testIds(listed.row)
  const change = isMovable(listed.kind) ? [MOVE_ITEM, SHARE_ITEM] : [SHARE_ITEM]

  expect((await menuOf(menuIn(own))).filter(isAboutSpaces)).toEqual(change)
  expect(await menuOf(menuIn(sharedIn))).toEqual([STOP_SHARING])
})

test.each(WITH_MENU)("%s: on a machine that a hub manages the menu changes the space only of what stays on that machine", async (_, listed) => {
  await open(listed, null, { view: { ...TEST_SPACES, managed_by: "Home hub" }, things: [BRAVO] })
  const menu = menuIn(testIds(listed.row)[0])
  const offered = menu === null ? [] : await menuOf(menu)

  expect(offered.some(isAboutSpaces)).toBe(staysHere(listed.kind))
})

test("project notes go where their project goes, so their rows offer nothing", async () => {
  await open(PROJECT_NOTES, CAUDRA)

  expect(testIds(PROJECT_NOTES.row).map(menuIn)).toEqual([null, null])
})

test.each(WITH_MENU)("%s: the focus goes back to the row after a dialog, and to the list when the row left it", async (_, listed) => {
  const { hub, store } = await open(listed, CAUDRA, { things: [BRAVO] })
  const menu = () => menuIn(testIds(listed.row)[0])
  const list = menu()!.closest('[role="tabpanel"], [tabindex="-1"]')
  menu()!.focus()
  await pickFromMenu(menu(), STOP_SHARING)
  await click(buttonNamed(CANCEL))
  await pause()
  expect(document.activeElement === menu()).toBe(true)

  await pickFromMenu(menu(), STOP_SHARING)
  await pause()
  await click(saveButton())
  hub.items = { revision: NEXT_REVISION, items: itemsOf(listed, [{ ...BRAVO, shared: [] }]) }
  await act(async () => store.getState().refreshSpaceItems())
  await flush()
  expect([names(listed), document.activeElement === list]).toEqual([[], true])
})

test("what the spaces hold is told to load and to fail, and is read again when asked", async () => {
  const { hub, store } = await open(COLLECTIONS, CAUDRA, { down: [SPACE_ITEMS_PATH] })
  expect([testId("space-contents-failed")?.textContent, names(COLLECTIONS)]).toEqual([CONTENTS_FAILED, []])
  expect(document.querySelector("h1, h2")?.textContent).toBe(pageNamed("memory").label)

  await act(async () => store.setState({ spaceItemsError: null }))
  expect(document.querySelector('[role="status"]')?.textContent).toBe(READING_CONTENTS)

  await act(async () => store.getState().refreshSpaceItems())
  hub.down = []
  await click(buttonNamed(TRY_AGAIN))
  expect([shows("space-contents-failed"), names(COLLECTIONS)]).toEqual([false, ["echo", "bravo"]])
})

test("the page of every space waits for nothing, and names the spaces once they are read", async () => {
  const { hub } = await open(COLLECTIONS, null, { down: [SPACE_ITEMS_PATH] })
  expect(rows(COLLECTIONS)).toEqual(NAMES.map((name) => [name, ""]))

  hub.down = []
  await click(buttonNamed(TRY_AGAIN))
  expect(rows(COLLECTIONS)[1]).toEqual(["bravo", inAndSharedWith("Client", ["Caudra"])])
})

test("a thing that the hub does not place yet counts as one of General, and is asked for once more", async () => {
  const { hub } = await open(COLLECTIONS, GENERAL, { things: [BRAVO], items: { revision: TEST_SPACES.revision, items: [] } })

  expect(rows(COLLECTIONS)).toEqual([["bravo", ""]])
  expect(hub.read.filter((path) => path === SPACE_ITEMS_PATH)).toHaveLength(2)
})
