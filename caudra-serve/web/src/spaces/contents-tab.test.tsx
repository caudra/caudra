import { act } from "react"
import { afterEach, expect, test } from "bun:test"

import { buttonNamed, changeElsewhere, choose, click, menuOf, offeredBy, openSpaces, openTab, pause, pickFromMenu, saveButton, shows, testId, testIds, toastsSaid, unmount } from "#web/test/spaces"
import { computersPath, type Computer } from "@/computers/api"
import { GENERAL, SPACE_ITEMS_PATH, SPACES_PATH, STALE, type SpaceItem } from "@/spaces/api"
import { itemKey } from "@/spaces/model"
import {
  addTitle,
  belongsTo,
  CANCEL,
  COMPUTERS_AWAY,
  CONTENTS_FAILED,
  HOLDS_NOTHING,
  ITS_SESSIONS_COME,
  MOVE_ITEM,
  movedItems,
  notReadOnly,
  SHARE_ITEM,
  sharedItems,
  sharedWith,
  SHARES_BROWSER,
  SPACE_CHANGED,
  SPACE_GONE,
  STOP_SHARING,
  stoppedSharing,
  stopSharingTitle,
  TRY_AGAIN,
} from "@/spaces/text"
import { NO_COMPUTERS } from "@/store/computers"
import { testNodeId } from "@/test/ids"
import { CAUDRA, CLIENT, refused, RELEASE, saves, spacesHub, TEST_SPACES, testItem, testMachine, unknownSpace, WITHOUT_CLIENT, withSpace, type SpacesHub } from "@/test/spaces"

const READ_HERE = `${belongsTo("Caudra")} · read only`

const CAUDRA_PROJECT = testItem("project", "prj_1", "caudra", { home: RELEASE, detail: "~/caudra", shared: [{ space: CLIENT, access: "use" }] })
const WEBSITE = testItem("project", "prj_2", "website", { home: CLIENT })
const NOTES = testItem("memory", "mem_1", "Team notes", { home: CAUDRA, shared: [{ space: RELEASE, access: "read" }] })
const BUILDER = testItem("computer", "cmp_1", "builder", { home: CLIENT })
const PROFILE = testItem("browser_profile", "work", "work", { home: RELEASE })
const DEPLOYS = testItem("topic", `${RELEASE}/deploys`, "deploys", { home: RELEASE })
const TOKEN = testItem("secret", `${RELEASE}/NPM_TOKEN`, "NPM_TOKEN", { home: RELEASE })
const IDEAS = testItem("topic", `${CLIENT}/ideas`, "ideas", { home: CLIENT })
const ITEMS = [CAUDRA_PROJECT, WEBSITE, NOTES, BUILDER, PROFILE, DEPLOYS, IDEAS, TOKEN]

afterEach(unmount)

const holding = (items: SpaceItem[], extra: Partial<SpacesHub> = {}) => spacesHub({ items: { revision: TEST_SPACES.revision, items }, write: saves(RELEASE), ...extra })
const openContents = (hub: SpacesHub, nodes?: Parameters<typeof openSpaces>[2]) => openSpaces(hub, { space: RELEASE, tab: "contents" }, nodes)
const row = (item: SpaceItem) => testIds("space-item").find(({ dataset }) => dataset.item === itemKey(item))!
const more = (item: SpaceItem) => testId("space-item-more", row(item))
const itemBox = (item: SpaceItem) => document.querySelector<HTMLElement>(`[data-testid="space-item-check"][data-item="${itemKey(item)}"]`)
const pick = (item: SpaceItem, action: string) => pickFromMenu(more(item), action)
const rows = () => testIds("space-item").map((shown) => [shown.dataset.item, testId("space-item-note", shown)?.textContent])

test("the contents hold what belongs to the space and what others share with it, by kind", async () => {
  await openContents(holding(ITEMS))
  expect(testIds("space-kind").map(({ dataset }) => dataset.kind)).toEqual(["project", "memory", "browser_profile", "topic", "secret"])
  expect(rows()).toEqual([
    [itemKey(CAUDRA_PROJECT), sharedWith(["Client"])],
    [itemKey(NOTES), READ_HERE],
    [itemKey(PROFILE), undefined],
    [itemKey(DEPLOYS), undefined],
    [itemKey(TOKEN), undefined],
  ])
})

test("topics and saved secrets offer no move, and what others share can only be left", async () => {
  await openContents(holding(ITEMS))
  const offered = []
  for (const item of [CAUDRA_PROJECT, PROFILE, DEPLOYS, TOKEN, NOTES]) offered.push(await menuOf(more(item)))
  expect(offered).toEqual([[MOVE_ITEM, SHARE_ITEM], [MOVE_ITEM, SHARE_ITEM], [SHARE_ITEM], [SHARE_ITEM], [STOP_SHARING]])
})

test("a project moves with its sessions into another space", async () => {
  const said = toastsSaid()
  const hub = holding(ITEMS)
  await openContents(hub)
  await pick(CAUDRA_PROJECT, MOVE_ITEM)
  expect(testId("space-item-move")?.textContent).toContain(ITS_SESSIONS_COME)
  expect(await offeredBy(testId("space-item-into"))).toEqual(["General", "Caudra", "Caudra/Release/Canary", "Client"])
  await choose(testId("space-item-into"), "Client")
  await pause()
  await click(saveButton())
  expect(hub.sent.at(-1)).toMatchObject({ method: "PUT", path: `${SPACES_PATH}/${CLIENT}/items`, preview: false, body: { items: [{ kind: "project", item: "prj_1" }], access: "home" } })
  expect(said()).toEqual([[movedItems(["caudra"], "Client"), true]])
})

test("sharing a project says that its browser is shared too, and can let the space only read it", async () => {
  const said = toastsSaid()
  const hub = holding(ITEMS)
  await openContents(hub)
  await pick(CAUDRA_PROJECT, SHARE_ITEM)
  expect(testId("space-shares-browser")?.textContent).toBe(SHARES_BROWSER)
  expect(await offeredBy(testId("space-item-into"))).toEqual(["General", "Caudra", "Caudra/Release/Canary"])
  await choose(testId("space-item-into"), "Caudra")
  await click(testId("space-item-access-read"))
  await pause()
  await click(saveButton())
  expect(hub.sent.at(-1)).toMatchObject({ path: `${SPACES_PATH}/${CAUDRA}/items`, preview: false, body: { items: [{ kind: "project", item: "prj_1" }], access: "read" } })
  expect(said()).toEqual([[sharedItems(["caudra"], "Caudra"), true]])
})

test("what cannot be read alone is shared for use, without a choice or a warning", async () => {
  const hub = holding(ITEMS)
  await openContents(hub)
  await pick(TOKEN, SHARE_ITEM)
  expect([shows("space-item-access"), shows("space-shares-browser")]).toEqual([false, false])
  await choose(testId("space-item-into"), "Client")
  await pause()
  expect(hub.sent.at(-1)?.body).toEqual({ items: [{ kind: "secret", item: TOKEN.item }], access: "use" })
})

test("no undo is offered for a topic or a saved secret, also not in a change with others", async () => {
  const said = toastsSaid()
  await openContents(holding([WEBSITE, IDEAS, TOKEN]))
  await pick(TOKEN, SHARE_ITEM)
  await choose(testId("space-item-into"), "Client")
  await pause()
  await click(saveButton())
  await click(testId("space-add-start"))
  await click(testId("space-add-way-share"))
  await click(itemBox(IDEAS))
  await click(itemBox(WEBSITE))
  await pause()
  await click(saveButton())
  expect(said()).toEqual([[sharedItems(["NPM_TOKEN"], "Client"), false], [sharedItems(["ideas", "website"], "Release"), false]])
})

test("a space stops using what another shares with it", async () => {
  const said = toastsSaid()
  const hub = holding(ITEMS)
  await openContents(hub)
  await pick(NOTES, STOP_SHARING)
  await pause()
  await click(saveButton())
  expect(hub.sent.at(-1)).toMatchObject({ path: `${SPACES_PATH}/${RELEASE}/items`, preview: false, body: { items: [{ kind: "memory", item: "mem_1" }], access: null } })
  expect(said()).toEqual([[stoppedSharing("Team notes", "Release"), true]])
})

test("an item that is added elsewhere joins the contents", async () => {
  const hub = holding([PROFILE])
  const { store } = await openContents(hub)
  hub.items = { revision: 13, items: [PROFILE, DEPLOYS] }
  await changeElsewhere(hub, store, { ...TEST_SPACES, revision: 13 })
  expect(rows()).toEqual([[itemKey(PROFILE), undefined], [itemKey(DEPLOYS), undefined]])
})

test.each<[string, Partial<SpaceItem>]>([
  [MOVE_ITEM, { home: CAUDRA }],
  [SHARE_ITEM, { shared: [] }],
  [SHARE_ITEM, { home: CAUDRA }],
])("the dialog behind %j says when what it changes was changed elsewhere to %j", async (action, same) => {
  const hub = holding([CAUDRA_PROJECT])
  const { store } = await openContents(hub)
  await pick(CAUDRA_PROJECT, action)
  hub.items = { revision: 13, items: [{ ...CAUDRA_PROJECT, ...same }] }
  await changeElsewhere(hub, store, { ...TEST_SPACES, revision: 13 })
  expect(shows("space-changed")).toBe(true)
})

test.each<[string, () => Promise<unknown>]>([
  [stopSharingTitle("Team notes", "Launch"), () => pick(NOTES, STOP_SHARING)],
  [addTitle("Launch"), () => click(testId("space-add-start"))],
])("the dialog that asks %j says that the space changed when it got that name elsewhere", async (title, open) => {
  const hub = holding(ITEMS)
  const { store } = await openContents(hub)
  await open()
  await changeElsewhere(hub, store, withSpace(TEST_SPACES, RELEASE, { name: "Launch", path: "Caudra/Launch" }))
  expect([document.querySelector("[role=dialog] h2")?.textContent, shows("space-changed")]).toEqual([title, true])
})

test.each([SPACES_PATH, SPACE_ITEMS_PATH])("an item moves only as the user saw it while %j fails, and both lists are read again when that is too old", async (path) => {
  const hub = holding([CAUDRA_PROJECT])
  const { store } = await openContents(hub)
  await pick(CAUDRA_PROJECT, MOVE_ITEM)
  await choose(testId("space-item-into"), "Client")
  hub.write = (sent) => (sent.revision === '"13"' ? saves(CLIENT)(sent) : refused(STALE, { error: SPACE_CHANGED, kind: "stale_revision" }))
  hub.down = [path]
  hub.items = { revision: 13, items: [{ ...CAUDRA_PROJECT, home: CAUDRA }] }
  await changeElsewhere(hub, store, { ...TEST_SPACES, revision: 13 })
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
  const hub = holding([PROFILE], { write: () => unknownSpace(CLIENT) })
  await openContents(hub)
  await pick(PROFILE, MOVE_ITEM)
  await choose(testId("space-item-into"), "Client")
  hub.view = WITHOUT_CLIENT
  await pause()
  expect([testId("space-edit-failed")?.textContent, said()]).toEqual([SPACE_GONE, []])

  hub.write = saves(CAUDRA)
  await choose(testId("space-item-into"), "Caudra")
  await pause()
  expect([shows("space-edit-failed"), saveButton().disabled]).toEqual([false, false])
})

test("the focus goes back to its row after a dialog, and to the tab when that row is gone", async () => {
  const hub = holding([NOTES])
  await openContents(hub)
  more(NOTES)!.focus()
  await pick(NOTES, STOP_SHARING)
  await click(buttonNamed(CANCEL))
  await pause()
  expect(document.activeElement === more(NOTES)).toBe(true)

  await pick(NOTES, STOP_SHARING)
  await pause()
  hub.view = { ...TEST_SPACES, revision: 13 }
  hub.items = { revision: 13, items: [{ ...NOTES, shared: [] }] }
  await click(saveButton())
  await pause()
  expect([rows(), document.activeElement === openTab()]).toEqual([[], true])
})

test("several items are added in one change, and one that is read only leaves out what cannot be", async () => {
  const said = toastsSaid()
  const hub = holding(ITEMS)
  await openContents(hub)
  await click(testId("space-add-start"))
  expect(testIds("space-item-check").map(({ dataset }) => dataset.item)).toEqual([WEBSITE, NOTES, BUILDER].map(itemKey))
  await click(testId("space-add-way-share"))
  expect(testIds("space-item-check").map(({ dataset }) => dataset.item)).toEqual([WEBSITE, BUILDER, IDEAS].map(itemKey))

  const readOnly = testId("space-item-access-read") as HTMLButtonElement
  await click(itemBox(WEBSITE))
  await click(itemBox(BUILDER))
  await pause()
  expect(readOnly.disabled).toBe(true)
  expect(hub.sent.at(-1)?.body).toEqual({ items: [{ kind: "computer", item: "cmp_1" }, { kind: "project", item: "prj_2" }], access: "use" })

  await click(itemBox(BUILDER))
  await click(readOnly)
  expect((itemBox(BUILDER) as HTMLButtonElement).disabled).toBe(true)
  expect(testId("space-add")?.textContent).toContain(notReadOnly("computer"))
  await click(testId("space-add-way-move"))
  await click(itemBox(BUILDER))
  await click(testId("space-add-way-share"))
  await pause()
  await click(saveButton())
  expect(hub.sent.at(-1)).toMatchObject({ path: `${SPACES_PATH}/${RELEASE}/items`, preview: false, body: { items: [{ kind: "project", item: "prj_2" }], access: "read" } })
  expect(said()).toEqual([[sharedItems(["website"], "Release"), true]])
})

test("an item that is moved elsewhere has to be ticked again", async () => {
  const hub = holding([WEBSITE, BUILDER])
  const { store } = await openContents(hub)
  await click(testId("space-add-start"))
  await click(itemBox(WEBSITE))
  await click(itemBox(BUILDER))
  hub.items = { revision: 13, items: [{ ...WEBSITE, home: CAUDRA }, BUILDER] }
  await changeElsewhere(hub, store, { ...TEST_SPACES, revision: 13 })
  await pause()
  expect([WEBSITE, BUILDER].map((item) => itemBox(item)?.getAttribute("aria-checked"))).toEqual(["false", "true"])
  expect(hub.sent.at(-1)?.body).toEqual({ items: [{ kind: "computer", item: "cmp_1" }], access: "home" })
})

test("what can be added stands by name, and two projects of one name in one space with their folders", async () => {
  const project = (item: string, name: string, home = CLIENT) => testItem("project", item, name, { home, detail: `~/${item}` })
  await openContents(holding([project("prj_1", "website"), project("prj_2", "website", CAUDRA), project("prj_3", "docs"), project("prj_4", "website")]))
  await click(testId("space-add-start"))
  expect(testIds("space-item-check").map((box) => box.closest("label")?.textContent)).toEqual(["docsClient", "website~/prj_1Client", "websiteCaudra", "website~/prj_4Client"])
})

test("notes are proposed to be only read", async () => {
  await openContents(holding([{ ...NOTES, shared: [] }]))
  await click(testId("space-add-start"))
  await click(testId("space-add-way-share"))
  expect(testId("space-item-access-use")?.getAttribute("aria-checked")).toBe("true")
  await click(itemBox(NOTES))
  expect(testId(`space-item-access-read`)?.getAttribute("aria-checked")).toBe("true")
})

test("a computer of a linked machine takes its name from there, and one that no machine lists is left out", async () => {
  const gpu = testMachine(["yolo"])
  const hub = holding([testItem("computer", "cmp_2", "", { home: RELEASE }), testItem("computer", "cmp_3", "", { home: RELEASE }), testItem("computer", "cmp_4", "", { home: CLIENT })])
  const { store } = await openContents(hub, [gpu])
  expect([rows(), shows("space-add-start")]).toEqual([[], false])
  expect(hub.read).toContain(computersPath(gpu.id))
  await act(async () => store.setState({ computers: { [gpu.id]: { ...NO_COMPUTERS, listing: [{ id: "cmp_2", name: "trainer" } as Computer] } } }))
  expect(testIds("space-item").map(({ textContent }) => textContent)).toEqual(["trainergpu"])
})

test("a computer of a linked machine that no space got yet is in General, unless that machine has spaces of its own", async () => {
  const listing = (id: string, name: string) => ({ ...NO_COMPUTERS, listing: [{ id, name } as Computer] })
  const gpu = testMachine([], { spaces: { confirmed: TEST_SPACES.revision, blocked: null } })
  const apart = testMachine([], { id: testNodeId("apart"), label: "apart", spaces: { confirmed: null, blocked: "apart has spaces of its own." } })
  const hub = holding([WEBSITE])
  const { store } = await openSpaces(hub, { space: GENERAL, tab: "contents" }, [gpu, apart])
  await act(async () => store.setState({ computers: { [gpu.id]: listing("cmp_2", "trainer"), [apart.id]: listing("cmp_3", "builder") } }))
  expect(testIds("space-item").map(({ textContent }) => textContent)).toEqual(["trainergpu"])
  await pick(testItem("computer", "cmp_2", "trainer"), MOVE_ITEM)
  await choose(testId("space-item-into"), "Client")
  await pause()
  expect(hub.sent.at(-1)?.body).toEqual({ items: [{ kind: "computer", item: "cmp_2" }], access: "home" })
})

test.each<[string, SpaceItem[], string]>([
  ["nothing", [WEBSITE], HOLDS_NOTHING],
  ["only a computer that no machine lists", [testItem("computer", "cmp_2", "", { home: RELEASE })], COMPUTERS_AWAY],
])("a space with %s in it says what there is", async (_, items, text) => {
  await openContents(holding(items))
  expect(testId("space-contents-none")?.textContent).toBe(text)
})

test("a machine that a hub manages still decides over what stays on it", async () => {
  await openContents(holding(ITEMS, { view: { ...TEST_SPACES, managed_by: "Home hub" } }))
  expect(testIds("space-item").filter((shown) => shows("space-item-more", shown)).map(({ dataset }) => dataset.item)).toEqual([PROFILE, TOKEN].map(itemKey))
  expect(shows("space-add-start")).toBe(false)
})

test("contents that do not load say so and are read again when asked", async () => {
  const hub = holding([DEPLOYS], { down: [SPACE_ITEMS_PATH] })
  await openContents(hub)
  expect(testId("space-contents-failed")?.textContent).toBe(CONTENTS_FAILED)
  hub.down = []
  await click(buttonNamed(TRY_AGAIN))
  expect([shows("space-contents-failed"), rows()]).toEqual([false, [[itemKey(DEPLOYS), undefined]]])
})
