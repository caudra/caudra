import { expect, mock, test } from "bun:test"

import { activeTab, chatTab, focusedSession, HOME, tabId, type CenterTab } from "@/center/model"
import type { SessionStatus } from "@/events/stream"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { projectGroup, type Project, type SessionGroup } from "@/projects/api"
import { heldPath, searchPath, type ListedSession, type SessionPage } from "@/sessions/api"
import { GENERAL, SPACES_PATH, type SpaceId, type SpacesView } from "@/spaces/api"
import { askedSpace, inPickedSpace, projectInPickedSpace, sessionSpace } from "@/spaces/scope"
import { GROUP_KEY, SPACE_KEY, type AppStore, type TokenStorage } from "@/store"
import { testNodeId } from "@/test/ids"
import { CANARY, CAUDRA, CLIENT, ONLY_GENERAL, RELEASE, spacesHub, storeOn, TEST_SPACES, testStatus } from "@/test/spaces"

const ID = "s1"
const ROW = { root: "/work/app", sessions: "/api/n/self/projects/app/sessions" }
const LISTED: ListedSession = { id: ID, cwd: ROW.root, title: null, name: "fix the build", space: RELEASE }
const PROJECT: Project = { id: "app", root: ROW.root, name: "app", worktrees: null, sessions: [] }
const WITHOUT_CAUDRA: SpacesView = { ...TEST_SPACES, spaces: TEST_SPACES.spaces.filter(({ id }) => id !== CAUDRA) }

const settled = () => new Promise((resolve) => setTimeout(resolve, 0))
const statusIn = (space?: SpaceId | null): Record<string, SessionStatus> =>
  ({ [ID]: testStatus(ID, "working", space) })

test.each<[string, SpaceId | null | undefined, Record<string, SessionStatus>, SpaceId | null]>([
  ["General while neither its row nor its status names a space", undefined, {}, GENERAL],
  ["the space of its row while it has no status", CLIENT, {}, CLIENT],
  ["the space of its status, which is newer than its row", CLIENT, statusIn(RELEASE), RELEASE],
  ["General once its status names no space", CLIENT, statusIn(), GENERAL],
  ["no space while nobody decided it", CLIENT, statusIn(null), null],
])("a session works in %s", (_, space, statuses, expected) => {
  expect(sessionSpace({ statuses }, { id: ID, space })).toBe(expected)
})

test("a picked space holds the sessions of every space in it, and none that nobody decided", () => {
  const held = (space: SpaceId | null) => [GENERAL, CAUDRA, RELEASE, CANARY, CLIENT, null].filter((of) => inPickedSpace({ space, spaces: TEST_SPACES, statuses: {} }, { id: ID, space: of }))
  expect(held(CAUDRA)).toEqual([CAUDRA, RELEASE, CANARY])
  expect(held(GENERAL)).toEqual([GENERAL])
  expect(held(null)).toEqual([GENERAL, CAUDRA, RELEASE, CANARY, CLIENT, null])
})

test.each<[string, SpaceId[] | undefined, SpaceId[]]>([
  ["its home and each it is shared with", [CLIENT, RELEASE], [CAUDRA, RELEASE, CLIENT]],
  ["General while it names no space", undefined, [GENERAL]],
])("a project shows in %s, and in the spaces around them", (_, spaces, expected) => {
  const project = { ...PROJECT, ...(spaces && { spaces }) }
  expect([GENERAL, CAUDRA, RELEASE, CLIENT].filter((space) => projectInPickedSpace({ space, spaces: TEST_SPACES }, project))).toEqual(expected)
})

const PORTAL: Project = { ...PROJECT, id: "portal", root: "/work/portal", name: "portal", spaces: [CLIENT, RELEASE] }

test.each<[string, SpaceId | null, string, SpaceId | null]>([
  ["the home of its project", CLIENT, PORTAL.root, CLIENT],
  ["a space its project is shared with", RELEASE, PORTAL.root, RELEASE],
  ["no space where its project may not be used in the picked one", CAUDRA, PORTAL.root, null],
  ["the picked space where its folder has no project", CAUDRA, PROJECT.root, CAUDRA],
  ["the picked space where no checkout holds its folder", CAUDRA, "/elsewhere", CAUDRA],
  ["no space while none is picked", null, PORTAL.root, null],
])("a new chat asks for %s", (_, space, cwd, expected) => {
  expect(askedSpace({ space, projectTree: [PROJECT, PORTAL], nodeProjects: {} }, SELF_NODE, cwd)).toBe(expected)
})

test("a new chat asks for no space until the projects of its machine are listed", () => {
  const linked = testNodeId("linked")
  const asked = (nodeProjects: Record<NodeId, Project[]>) => askedSpace({ space: CLIENT, projectTree: [], nodeProjects }, linked, PORTAL.root)
  expect([asked({}), asked({ [linked]: [PORTAL] })]).toEqual([null, CLIENT])
})

/** What a browser keeps beyond a page, starting with `kept`. */
function browser(kept: Record<string, string> = {}) {
  const saved = new Map(Object.entries(kept))
  const storage: TokenStorage = { getItem: (key) => saved.get(key) ?? null, setItem: (key, value) => void saved.set(key, value), removeItem: (key) => void saved.delete(key) }
  return { storage, picked: () => [GROUP_KEY, SPACE_KEY].map((key) => JSON.parse(saved.get(key) ?? "null") as unknown) }
}

/** The store of a page that loads with `storage`, its hub holding `view` and listing {@link LISTED}. */
function load(storage: TokenStorage, view = TEST_SPACES) {
  const hub = spacesHub({ view, answers: { [heldPath()]: [] } })
  const store = storeOn(hub, { storage })
  const listSessions = mock(async (..._asked: unknown[]): Promise<SessionPage> => ({ sessions: [LISTED], nextCursor: null }))
  store.setState({ listSessions })
  return { hub, listSessions, store }
}

test("picking a space asks for its sessions and lets go of the picked row, as picking a row does of the space", async () => {
  const { picked, storage } = browser()
  const { listSessions, store } = load(storage)
  await store.getState().refreshSpaces()

  store.getState().pickProject(ROW)
  store.getState().pickSpace(CAUDRA)
  expect([store.getState().group, store.getState().space]).toEqual([null, CAUDRA])
  expect(listSessions.mock.calls).toEqual([[undefined, false, undefined, CAUDRA]])
  expect(picked()).toEqual([null, CAUDRA])

  store.getState().pickProject(ROW)
  expect([store.getState().group, store.getState().space]).toEqual([ROW, null])
  expect(picked()).toEqual([ROW, null])
})

const PORTAL_ROW = projectGroup(PORTAL)
const CHAT = chatTab(ID, SELF_NODE)
const README: CenterTab = { kind: "file", node: SELF_NODE, worktree: PORTAL.id, path: "README.md" }
const pickedIn = (store: AppStore) => [store.getState().group, store.getState().space]

test.each<[string, CenterTab[], string]>([
  ["the open chat", [CHAT], ID],
  ["a file in front of the open chat", [CHAT, README], ID],
  ["Home, beside the chats of every project,", [HOME], "s2"],
])("picking a space that does not have the picked project leaves %s in front, also once the page loads again", async (_, opened, chat) => {
  const { storage } = browser()
  const { store } = load(storage)
  const open = (tab: CenterTab) => store.getState().openCenterTab(tab, { focus: true })
  await store.getState().refreshSpaces()
  store.getState().hearProjects(SELF_NODE, [PORTAL])
  open(chatTab("s2", SELF_NODE))
  store.getState().pickProject(PORTAL_ROW)
  opened.forEach(open)

  store.getState().pickSpace(GENERAL)
  for (const page of [store, load(storage).store]) {
    const { center } = page.getState()
    expect([...pickedIn(page), focusedSession(center), activeTab(center)]).toEqual([null, GENERAL, chat, tabId(opened.at(-1)!)])
  }
})

test("a picked project that moves out of the picked space gives way to all of that space, and the open chat stays", async () => {
  const { store } = load(browser().storage)
  await store.getState().refreshSpaces()
  store.getState().hearProjects(SELF_NODE, [PORTAL])
  store.getState().pickSpace(CLIENT)
  store.getState().pickProject(PORTAL_ROW)
  store.getState().openCenterTab(CHAT, { focus: true })
  expect(pickedIn(store)).toEqual([PORTAL_ROW, CLIENT])

  store.getState().hearProjects(SELF_NODE, [{ ...PORTAL, spaces: [GENERAL] }])
  expect([...pickedIn(store), focusedSession(store.getState().center)]).toEqual([null, CLIENT, ID])
})

const RELOADS: [string, SpaceId, SpacesView, Project[], (SessionGroup | SpaceId | null)[]][] = [
  ["come back together", CLIENT, TEST_SPACES, [PORTAL], [PORTAL_ROW, CLIENT]],
  ["come back together where a space in the picked one has the project", CAUDRA, TEST_SPACES, [PORTAL], [PORTAL_ROW, CAUDRA]],
  ["leave the space alone picked where the project is not in it any more", GENERAL, TEST_SPACES, [PORTAL], [null, GENERAL]],
  ["leave the space alone picked where nobody lists the project any more", CLIENT, TEST_SPACES, [], [null, CLIENT]],
  ["leave the project alone picked where the space is gone", CAUDRA, WITHOUT_CAUDRA, [PORTAL], [PORTAL_ROW, null]],
  ["leave the project alone picked where only General is left", GENERAL, ONLY_GENERAL, [{ ...PORTAL, spaces: undefined }], [PORTAL_ROW, null]],
]
test.each(RELOADS.flatMap((reload) => (["spaces", "projects"] as const).map((first) => [...reload, first] as const)))("a project and a space picked before the page loads %s", async (_, space, view, projects, expected, first) => {
  const { picked, storage } = browser({ [GROUP_KEY]: JSON.stringify(PORTAL_ROW), [SPACE_KEY]: JSON.stringify(space) })
  const { store } = load(storage, view)
  expect(pickedIn(store)).toEqual([PORTAL_ROW, space])
  const land = { spaces: () => store.getState().refreshSpaces(), projects: () => store.getState().hearProjects(SELF_NODE, projects) }

  await land[first]()
  await land[first === "spaces" ? "projects" : "spaces"]()
  expect([pickedIn(store), picked()]).toEqual([expected, expected])
})

test("the list of a project in a picked space waits for the spaces in it, whose sessions it has too", async () => {
  const { hub, store } = load(browser({ [GROUP_KEY]: JSON.stringify(ROW), [SPACE_KEY]: JSON.stringify(CAUDRA) }).storage)
  const spaces = Promise.withResolvers<SpacesView>()
  hub.answers = { ...hub.answers, [SPACES_PATH]: spaces.promise, [ROW.sessions]: { sessions: [LISTED, { ...LISTED, id: "s2", space: CLIENT }], nextCursor: null } }
  const listing = store.getState().refreshSessions()
  await settled()

  spaces.resolve(TEST_SPACES)
  await listing
  expect(store.getState().listed?.map(({ id }) => id)).toEqual([ID])
})

test("a page that loads again lists the space picked before it, and reads the spaces to tell whether it is still there", async () => {
  const { hub, listSessions, store } = load(browser({ [SPACE_KEY]: JSON.stringify(CAUDRA) }).storage)

  await store.getState().refreshSessions()
  await settled()

  expect(listSessions.mock.calls).toEqual([[undefined, false, undefined, CAUDRA]])
  expect(hub.read).toContain(SPACES_PATH)
  expect(store.getState().space).toBe(CAUDRA)
})

test("a picked space learns the open chats that it does not list, as their tabs show them on", async () => {
  const elsewhere: ListedSession = { ...LISTED, id: "s2", name: "deploy the portal", space: CLIENT }
  const { listSessions, store } = load(browser({ [SPACE_KEY]: JSON.stringify(CAUDRA) }).storage)
  listSessions.mockImplementation(async (_cursor, _archived, _on, space) => ({ sessions: space === undefined ? [LISTED, elsewhere] : [LISTED], nextCursor: null }))
  store.getState().openCenterTab(chatTab(elsewhere.id, SELF_NODE))

  await store.getState().refreshSessions()
  await settled()
  await store.getState().refreshSessions()

  expect(store.getState().known).toEqual({ [ID]: LISTED, [elsewhere.id]: elsewhere })
  expect(listSessions.mock.calls.filter(([, , , space]) => space === undefined)).toHaveLength(1)
})

test("an open search and the archive of every project name the space a session moved to once the spaces change", async () => {
  const { hub, listSessions, store } = load(browser().storage)
  const lists = (row: ListedSession) => {
    hub.answers = { ...hub.answers, [searchPath()]: { matches: [row], indexing: false } }
    listSessions.mockResolvedValue({ sessions: [row], nextCursor: null })
  }
  lists(LISTED)
  await store.getState().searchSessions("build")
  await store.getState().showArchived()

  const moved = { ...LISTED, space: CLIENT }
  lists(moved)
  store.getState().hearSpaces()
  await settled()
  expect([store.getState().search?.matches, store.getState().archived]).toEqual([[moved], [moved]])
})

test("an open search and the archive of a picked space lose what moved out of it once the spaces change", async () => {
  const { hub, listSessions, store } = load(browser({ [SPACE_KEY]: JSON.stringify(CAUDRA) }).storage)
  const finds = (matches: ListedSession[]) => { hub.answers = { ...hub.answers, [searchPath()]: { matches, indexing: false } } }
  const shown = () => [store.getState().search?.matches, store.getState().archived]
  finds([LISTED])
  await store.getState().searchSessions("build")
  await store.getState().showArchived()
  expect(shown()).toEqual([[LISTED], [LISTED]])

  finds([])
  listSessions.mockResolvedValue({ sessions: [], nextCursor: null })
  store.getState().hearSpaces()
  await settled()
  expect(shown()).toEqual([[], []])
})

test("the archive of a picked space that still loads when the spaces change shows what the space holds then", async () => {
  const { listSessions, store } = load(browser({ [SPACE_KEY]: JSON.stringify(CAUDRA) }).storage)
  const before = Promise.withResolvers<SessionPage>()
  listSessions.mockReturnValueOnce(before.promise).mockResolvedValue({ sessions: [], nextCursor: null })
  const loading = store.getState().showArchived()
  store.getState().hearSpaces()
  before.resolve({ sessions: [LISTED], nextCursor: null })
  await loading
  await settled()
  expect(store.getState().archived).toEqual([])
})

test("a page without a picked space reads no spaces to list the sessions", async () => {
  const { hub, listSessions, store } = load(browser().storage)

  await store.getState().refreshSessions()

  expect(listSessions.mock.calls).toEqual([[undefined]])
  expect(hub.read).not.toContain(SPACES_PATH)
})

test.each<[string, SpaceId, SpacesView]>([
  ["it is deleted", CAUDRA, WITHOUT_CAUDRA],
  ["General alone is left", CAUDRA, ONLY_GENERAL],
  ["it is General, and alone", GENERAL, ONLY_GENERAL],
])("a picked space gives way to every project once %s", async (_, space, view) => {
  const { picked, storage } = browser({ [SPACE_KEY]: JSON.stringify(space) })
  const { listSessions, store } = load(storage, view)

  await store.getState().refreshSpaces()
  await store.getState().refreshSpaces()

  expect(store.getState().space).toBeNull()
  expect(picked()).toEqual([null, null])
  expect(listSessions.mock.calls).toEqual([[undefined]])
})
