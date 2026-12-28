import { act } from "react"
import { afterEach, expect, test } from "bun:test"

import { useKeptSpaces } from "#web/components/app-sidebar"
import { SidebarProvider } from "#web/components/ui/sidebar"
import { ProjectTree } from "#web/projects/project-tree"
import { buttonNamed, changeElsewhere, choose, click, menuOf, mount, offeredBy, pause, pickFromMenu, saveButton, shows, testId, testIds, toastsSaid, unmount } from "#web/test/spaces"
import { baseName } from "@/lib/paths"
import type { LinkedNode } from "@/nodes/api"
import { placed, type Project } from "@/projects/api"
import { GENERAL, SPACE_ITEMS_PATH, SPACES_PATH, STALE, type SpaceId, type SpaceItem } from "@/spaces/api"
import {
  CANCEL,
  ITS_SESSIONS_COME,
  MOVE_ITEM,
  movedItems,
  SHARE_ITEM,
  sharedItems,
  SHARES_BROWSER,
  SPACE_CHANGED,
  SPACE_GONE,
  STOP_SHARING,
  stoppedSharing,
  stopSharingTitle,
  TRY_AGAIN,
} from "@/spaces/text"
import type { AppStore } from "@/store"
import { testNodeId } from "@/test/ids"
import { CANARY, CAUDRA, CLIENT, ONLY_GENERAL, refused, RELEASE, saves, spacesHub, TEST_SPACES, testItem, testMachine, unknownSpace, WITHOUT_CLIENT, withSpace, type SpacesHub } from "@/test/spaces"

const NEXT_REVISION = TEST_SPACES.revision + 1
const project = (item: string, home: SpaceId, shared: SpaceItem["shared"] = []) => testItem("project", item, item, { home, shared })
const APP = project("app", RELEASE, [{ space: CLIENT, access: "use" }])
const NIGHTLY = project("nightly", CANARY)
const TOOLS = project("tools", CAUDRA, [{ space: RELEASE, access: "read" }])
const SITE = project("site", CLIENT)
const ALL = [APP, NIGHTLY, TOOLS, SITE]
/** What the hub answers before it knows one of the projects. */
const NO_ITEMS = { revision: TEST_SPACES.revision, items: [] }

const rootOf = ({ item }: SpaceItem) => `/work/${item}`
/** The projects `items` as a machine lists them, which names each by its folder and not as the spaces do. */
const listed = (items: SpaceItem[]) => items.map((item): Project => ({ id: `folder-of-${item.item}`, project_id: item.item, root: rootOf(item), name: item.name, worktrees: null, sessions: [], spaces: [item.home, ...item.shared.map(({ space }) => space)] }))

afterEach(unmount)

function Sidebar() {
  useKeptSpaces(true)
  return <SidebarProvider><ProjectTree /></SidebarProvider>
}

/** The projects `items` in the sidebar while `space` is picked. */
async function open(items: SpaceItem[] = ALL, extra: Partial<SpacesHub> = {}, space: SpaceId | null = RELEASE) {
  const hub = spacesHub({ items: { revision: TEST_SPACES.revision, items }, write: saves(RELEASE), ...extra })
  const { store } = await mount(hub, <Sidebar />)
  await act(async () => store.setState({ connection: "online", projectTree: listed(items), space }))
  return { hub, store }
}

/** Lets the projects become `items` elsewhere, and the page hear of it. */
async function changeProjects(hub: SpacesHub, store: AppStore, items: SpaceItem[]) {
  hub.items = { revision: NEXT_REVISION, items }
  await changeElsewhere(hub, store, { ...hub.view, revision: NEXT_REVISION })
  await act(async () => store.setState({ projectTree: listed(items) }))
}

const row = (item: SpaceItem) => testIds("project-item").find((shown) => testId("project", shown)!.title === rootOf(item))!
const more = (item: SpaceItem) => testId("project-actions", row(item))
const ask = (item: SpaceItem, action: string) => pickFromMenu(more(item), action)
const rows = () => testIds("project").map((shown) => [baseName(shown.title), testId("project-space", shown)?.textContent])
/** What the menu of each row offers to do with spaces. */
async function inSpaces() {
  const offered = []
  for (const menu of testIds("project-actions")) offered.push((await menuOf(menu)).filter((label) => [MOVE_ITEM, SHARE_ITEM].includes(label!) || label!.startsWith(STOP_SHARING)))
  return offered
}

test.each<[string, SpaceId | null, (string | undefined)[][]]>([
  ["the picked space and those in it, and what others share with it", RELEASE, [["app", undefined], ["nightly", "Canary"], ["tools", "Caudra"]]],
  ["every space while none is picked", null, [["app", "Release"], ["nightly", "Canary"], ["tools", "Caudra"], ["site", "Client"]]],
])("the projects are those of %s", async (_, space, shown) => {
  await open(ALL, {}, space)
  expect(rows()).toEqual(shown)
})

test("the projects of other spaces are counted below, and their row shows them all", async () => {
  const { store } = await open()
  expect(testId("projects-elsewhere")?.textContent).toBe("1 more in other spaces")
  await click(testId("projects-elsewhere"))
  expect([store.getState().space, testIds("project").length, shows("projects-elsewhere")]).toEqual([null, ALL.length, false])
})

test.each<[string, Partial<SpacesHub>]>([
  ["", {}],
  [", also before the hub lists them", { items: NO_ITEMS }],
])("a project of the picked space or one in it can be moved and shared, and one from elsewhere only be left%s", async (_, extra) => {
  await open(ALL, extra)
  expect(rows()).toEqual([["app", undefined], ["nightly", "Canary"], ["tools", "Caudra"]])
  expect(await inSpaces()).toEqual([[MOVE_ITEM, SHARE_ITEM, `${STOP_SHARING} with Client`], [MOVE_ITEM, SHARE_ITEM], [STOP_SHARING]])
})

test("on a machine that a hub manages, the projects name their spaces and offer no change", async () => {
  await open(ALL, { view: { ...TEST_SPACES, managed_by: "Home hub" } }, null)
  expect(rows().map(([, space]) => space)).toEqual(["Release", "Canary", "Caudra", "Client"])
  expect(await inSpaces()).toEqual(ALL.map(() => []))
})

test("of two machines with the same project, only the one that still has these spaces names its space and can move it, also while it is offline", async () => {
  const apart = testMachine([], { id: testNodeId("apart"), label: "apart", spaces: { confirmed: TEST_SPACES.revision, blocked: "apart has spaces of its own." } })
  const gpu = testMachine([], { online: false, spaces: { confirmed: TEST_SPACES.revision, blocked: null } })
  const scripts = ({ id }: LinkedNode, home: SpaceId) => ({ [id]: listed([project("scripts", home)]).map((project) => placed(project, id)) })
  const { store } = await open([], { items: NO_ITEMS }, null)
  await act(async () => store.setState({ nodeListing: { kind: "listed", nodes: [apart, gpu] }, nodeProjects: { ...scripts(apart, GENERAL), ...scripts(gpu, CAUDRA) } }))
  expect([rows(), await inSpaces()]).toEqual([[["scripts", undefined], ["scripts", "Caudra"]], [[], [MOVE_ITEM, SHARE_ITEM]]])
})

test("while there is only General, the menu of a project speaks of no space", async () => {
  await open([testItem("project", "app", "app")], { view: ONLY_GENERAL }, null)
  expect([rows(), await inSpaces()]).toEqual([[["app", undefined]], [[]]])
})

test.each<[string, Partial<SpacesHub>]>([
  ["", {}],
  [", also before the hub lists it", { items: NO_ITEMS }],
])("a project moves with its sessions into another space%s", async (_, extra) => {
  const said = toastsSaid()
  const { hub } = await open(ALL, extra)
  await ask(APP, MOVE_ITEM)
  expect(testId("space-item-move")?.textContent).toContain(ITS_SESSIONS_COME)
  expect(await offeredBy(testId("space-item-into"))).toEqual(["General", "Caudra", "Caudra/Release/Canary", "Client"])
  await choose(testId("space-item-into"), "Client")
  await pause()
  await click(saveButton())
  expect(hub.sent.at(-1)).toMatchObject({ method: "PUT", path: `${SPACES_PATH}/${CLIENT}/items`, preview: false, body: { items: [{ kind: "project", item: "app" }], access: "home" } })
  expect(said()).toEqual([[movedItems(["app"], "Client"), true]])
})

test("a project that the hub does not list goes by its own name, not by that of a folder inside it", async () => {
  const { store } = await open([APP], { items: NO_ITEMS })
  const [app] = listed([APP])
  await act(async () => store.setState({ projectTree: [app!, { ...app!, id: "folder-inside", root: `${app!.root}/docs`, name: "docs" }] }))
  await ask(APP, `${STOP_SHARING} with Client`)
  expect(document.querySelector("[role=dialog] h2")?.textContent).toBe(stopSharingTitle("app", "Client"))
})

test("sharing a project says that its browser is shared too, and can let the space only read it", async () => {
  const said = toastsSaid()
  const { hub } = await open()
  await ask(APP, SHARE_ITEM)
  expect(testId("space-shares-browser")?.textContent).toBe(SHARES_BROWSER)
  expect(await offeredBy(testId("space-item-into"))).toEqual(["General", "Caudra", "Caudra/Release/Canary"])
  await choose(testId("space-item-into"), "Caudra")
  await click(testId("space-item-access-read"))
  await pause()
  await click(saveButton())
  expect(hub.sent.at(-1)).toMatchObject({ path: `${SPACES_PATH}/${CAUDRA}/items`, preview: false, body: { items: [{ kind: "project", item: "app" }], access: "read" } })
  expect(said()).toEqual([[sharedItems(["app"], "Caudra"), true]])
})

test("the picked space stops using a project that another shares with it", async () => {
  const said = toastsSaid()
  const { hub } = await open()
  await ask(TOOLS, STOP_SHARING)
  await pause()
  await click(saveButton())
  expect(hub.sent.at(-1)).toMatchObject({ path: `${SPACES_PATH}/${RELEASE}/items`, preview: false, body: { items: [{ kind: "project", item: "tools" }], access: null } })
  expect(said()).toEqual([[stoppedSharing("tools", "Release"), true]])
})

test.each<[string, Partial<SpaceItem>]>([
  [MOVE_ITEM, { home: CLIENT, shared: [] }],
  [SHARE_ITEM, { shared: [] }],
  [SHARE_ITEM, { home: CLIENT, shared: [] }],
])("the dialog behind %j stays and says so when its project was changed elsewhere to %j", async (action, change) => {
  const { hub, store } = await open()
  await ask(APP, action)
  await changeProjects(hub, store, [{ ...APP, ...change }, TOOLS])
  expect(shows("space-changed")).toBe(true)
})

test("the dialog that stops sharing says when the space got another name elsewhere", async () => {
  const { hub, store } = await open()
  await ask(TOOLS, STOP_SHARING)
  await changeElsewhere(hub, store, withSpace(TEST_SPACES, RELEASE, { name: "Launch", path: "Caudra/Launch" }))
  expect([document.querySelector("[role=dialog] h2")?.textContent, shows("space-changed")]).toEqual([stopSharingTitle("tools", "Launch"), true])
})

test.each([SPACES_PATH, SPACE_ITEMS_PATH])("a project moves only as the user saw it while %j fails, and both lists are read again when that is too old", async (path) => {
  const { hub, store } = await open([APP])
  await ask(APP, MOVE_ITEM)
  await choose(testId("space-item-into"), "Client")
  hub.write = (sent) => (sent.revision === `"${NEXT_REVISION}"` ? saves(CLIENT)(sent) : refused(STALE, { error: SPACE_CHANGED, kind: "stale_revision" }))
  hub.down = [path]
  await changeProjects(hub, store, [{ ...APP, home: CAUDRA }])
  await act(async () => store.getState().refreshSpaceItems())
  await pause()
  expect([testId("space-edit-failed")?.textContent, saveButton().disabled]).toEqual([SPACE_CHANGED, true])

  hub.down = []
  await click(buttonNamed(TRY_AGAIN))
  await pause()
  await pause()
  expect([shows("space-edit-failed"), shows("space-changed"), saveButton().disabled]).toEqual([false, true, false])
})

test("a chosen space that is gone is said in the dialog alone, until another is chosen", async () => {
  const said = toastsSaid()
  const { hub } = await open(ALL, { write: () => unknownSpace(CLIENT) })
  await ask(APP, MOVE_ITEM)
  await choose(testId("space-item-into"), "Client")
  hub.view = WITHOUT_CLIENT
  await pause()
  expect([testId("space-edit-failed")?.textContent, said()]).toEqual([SPACE_GONE, []])

  hub.write = saves(CAUDRA)
  await choose(testId("space-item-into"), "Caudra")
  await pause()
  expect([shows("space-edit-failed"), saveButton().disabled]).toEqual([false, false])
})

test("the focus goes back to the row of a project after a dialog, and to the list when the project left it", async () => {
  const { hub, store } = await open()
  more(TOOLS)!.focus()
  await ask(TOOLS, STOP_SHARING)
  await click(buttonNamed(CANCEL))
  await pause()
  expect(document.activeElement === more(TOOLS)).toBe(true)

  await ask(TOOLS, STOP_SHARING)
  await pause()
  await click(saveButton())
  await pause()
  await changeProjects(hub, store, [APP, { ...TOOLS, shared: [] }])
  expect(rows()).toEqual([["app", undefined]])
  expect(document.activeElement === row(APP).closest('[tabindex="-1"]')).toBe(true)
})
