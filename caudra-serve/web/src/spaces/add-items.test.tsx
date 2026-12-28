import { afterEach, expect, test } from "bun:test"
import { act } from "react"

import { buttonNamed, changeElsewhere, click, openPage, pause, pickFromMenu, saveButton, shows, testId, testIds, toastsSaid, type, unmount } from "#web/test/spaces"
import { computersPath, type Computer } from "@/computers/api"
import type { LinkedNode } from "@/nodes/api"
import { SPACE_ITEMS_PATH, SPACES_PATH, type ItemKind, type SpaceItem } from "@/spaces/api"
import { itemKey } from "@/spaces/model"
import { ADD_ITEMS, addTitle, CONTENTS_FAILED, movedItems, NO_ITEM, NOTHING_TO_ADD, notReadOnly, READING_CONTENTS, sharedItems, SHARES_BROWSER, THEIR_SESSIONS_COME, TRY_AGAIN } from "@/spaces/text"
import { NO_COMPUTERS } from "@/store/computers"
import { testNodeId } from "@/test/ids"
import { CAUDRA, CLIENT, RELEASE, saves, spacesHub, TEST_SPACES, testItem, testMachine, withSpace, type SpacesHub } from "@/test/spaces"

const OWN = testItem("project", "prj_1", "caudra", { home: RELEASE })
const WEBSITE = testItem("project", "prj_2", "website", { home: CLIENT })
const NOTES = testItem("memory", "mem_1", "Team notes", { home: CAUDRA, shared: [{ space: RELEASE, access: "read" }] })
const BUILDER = testItem("computer", "cmp_1", "builder", { home: CLIENT })
const PROFILE = testItem("browser_profile", "work", "work", { home: CLIENT })
const IDEAS = testItem("topic", `${CLIENT}/ideas`, "ideas", { home: CLIENT })
const TOKEN = testItem("secret", `${CLIENT}/NPM_TOKEN`, "NPM_TOKEN", { home: CLIENT })

afterEach(unmount)

const holding = (items: SpaceItem[], extra: Partial<SpacesHub> = {}) => spacesHub({ items: { revision: TEST_SPACES.revision, items }, write: saves(RELEASE), ...extra })
/** Opens the dialog that adds things to {@link RELEASE}. */
async function openAdd(hub: SpacesHub, nodes?: LinkedNode[]) {
  const opened = await openPage(hub, "/spaces", nodes)
  await pickFromMenu(testId("space-more", document.querySelector(`[data-testid="space-row"][data-space="${RELEASE}"]`)!), `${ADD_ITEMS}…`)
  return opened
}
const box = (item: SpaceItem) => document.querySelector<HTMLButtonElement>(`[data-testid="space-item-check"][data-item="${itemKey(item)}"]`)
const kindBox = (kind: ItemKind) => document.querySelector<HTMLButtonElement>(`[data-testid="space-kind-check"][data-kind="${kind}"]`)
const ticked = (...boxes: (HTMLElement | null)[]) => boxes.map((box) => box?.getAttribute("aria-checked"))
const offered = () => testIds("space-item-check").map(({ dataset }) => dataset.item)
const lines = () => testIds("space-item-check").map((check) => check.closest("label")?.textContent)

test("several items move or are shared in one change, and read only leaves out what cannot be", async () => {
  const said = toastsSaid()
  const hub = holding([OWN, WEBSITE, NOTES, BUILDER, IDEAS])
  await openAdd(hub)
  expect(offered()).toEqual([WEBSITE, NOTES, BUILDER].map(itemKey))
  expect(testId("space-add")?.textContent).toContain(THEIR_SESSIONS_COME)
  await click(testId("space-add-way-share"))
  expect(offered()).toEqual([WEBSITE, BUILDER, IDEAS].map(itemKey))
  expect(testId("space-add")?.textContent).toContain(SHARES_BROWSER)

  const readOnly = testId("space-item-access-read") as HTMLButtonElement
  await click(box(WEBSITE))
  await click(box(BUILDER))
  await pause()
  expect(readOnly.disabled).toBe(true)
  expect(hub.sent.at(-1)?.body).toEqual({ items: [{ kind: "computer", item: "cmp_1" }, { kind: "project", item: "prj_2" }], access: "use" })

  await click(box(BUILDER))
  await click(readOnly)
  expect(box(BUILDER)?.disabled).toBe(true)
  expect(testId("space-add")?.textContent).toContain(notReadOnly("computer"))
  await click(testId("space-add-way-move"))
  await click(box(BUILDER))
  await click(testId("space-add-way-share"))
  await pause()
  await click(saveButton())
  expect(hub.sent.at(-1)).toMatchObject({ method: "PUT", path: `${SPACES_PATH}/${RELEASE}/items`, preview: false, body: { items: [{ kind: "project", item: "prj_2" }], access: "read" } })
  expect(said()).toEqual([[sharedItems(["website"], "Release"), true]])
})

test("things that move come home to the space, and the toast offers to undo it", async () => {
  const said = toastsSaid()
  const hub = holding([WEBSITE, BUILDER])
  await openAdd(hub)
  await click(box(BUILDER))
  await click(box(WEBSITE))
  await pause()
  await click(saveButton())
  expect(hub.sent.at(-1)?.body).toEqual({ items: [{ kind: "computer", item: "cmp_1" }, { kind: "project", item: "prj_2" }], access: "home" })
  expect([said(), shows("space-add")]).toEqual([[[movedItems(["builder", "website"], "Release"), true]], false])
})

test.each([IDEAS, TOKEN])("no undo is offered once $kind $name is shared, also with others", async (item) => {
  const said = toastsSaid()
  await openAdd(holding([WEBSITE, item]))
  await click(testId("space-add-way-share"))
  await click(box(item))
  await click(box(WEBSITE))
  await pause()
  await click(saveButton())
  expect(said()).toEqual([[sharedItems([item, WEBSITE].map(({ name }) => name).toSorted((one, other) => one.localeCompare(other)), "Release"), false]])
})

test("an item that is moved elsewhere has to be ticked again", async () => {
  const hub = holding([WEBSITE, BUILDER])
  const { store } = await openAdd(hub)
  await click(box(WEBSITE))
  await click(box(BUILDER))
  hub.items = { revision: 13, items: [{ ...WEBSITE, home: CAUDRA }, BUILDER] }
  await changeElsewhere(hub, store, { ...TEST_SPACES, revision: 13 })
  await pause()
  expect([WEBSITE, BUILDER].map((item) => box(item)?.getAttribute("aria-checked"))).toEqual(["false", "true"])
  expect(hub.sent.at(-1)?.body).toEqual({ items: [{ kind: "computer", item: "cmp_1" }], access: "home" })
})

test("the dialog says that the space changed when it got another name elsewhere", async () => {
  const hub = holding([WEBSITE])
  const { store } = await openAdd(hub)
  await changeElsewhere(hub, store, withSpace(TEST_SPACES, RELEASE, { name: "Launch", path: "Caudra/Launch" }))
  expect([testId("space-add")?.querySelector("h2")?.textContent, shows("space-changed")]).toEqual([addTitle("Launch"), true])
})

test("what can be added stands by name, and two projects of one name in one space with their folders", async () => {
  const project = (item: string, name: string, home = CLIENT) => testItem("project", item, name, { home, detail: `~/${item}` })
  await openAdd(holding([project("prj_1", "website"), project("prj_2", "website", CAUDRA), project("prj_3", "docs"), project("prj_4", "website")]))
  expect(lines()).toEqual(["docsClient", "website~/prj_1Client", "websiteCaudra", "website~/prj_4Client"])
  await type(testId("space-add-search"), "prj_4")
  expect(lines()).toEqual(["website~/prj_4Client"])
})

test("the box of a kind ticks and clears what the search shows of it, and the search itself changes no tick", async () => {
  const docs = testItem("project", "prj_3", "docs", { home: CLIENT })
  const hub = holding([WEBSITE, docs, BUILDER])
  await openAdd(hub)
  await click(box(BUILDER))
  await click(kindBox("project"))
  expect(ticked(kindBox("project"), kindBox("computer"), box(docs), box(WEBSITE))).toEqual(["true", "true", "true", "true"])

  await type(testId("space-add-search"), "docs")
  expect([offered(), ticked(kindBox("project"))]).toEqual([[itemKey(docs)], ["true"]])
  await click(kindBox("project"))
  await type(testId("space-add-search"), "")
  expect(ticked(kindBox("project"), kindBox("computer"), box(docs), box(WEBSITE))).toEqual(["mixed", "true", "false", "true"])
  await pause()
  expect(hub.sent.at(-1)?.body).toEqual({ items: [{ kind: "computer", item: "cmp_1" }, { kind: "project", item: "prj_2" }], access: "home" })
})

test("a kind that cannot be shared read only has no box to tick, and gets its ticks back", async () => {
  await openAdd(holding([WEBSITE, BUILDER]))
  await click(testId("space-add-way-share"))
  await click(testId("space-item-access-read"))
  await click(testId("space-add-way-move"))
  await click(kindBox("computer"))
  await click(testId("space-add-way-share"))
  expect([kindBox("computer")?.disabled, ...ticked(kindBox("computer"), box(BUILDER))]).toEqual([true, "false", "false"])
  await click(testId("space-item-access-use"))
  expect([kindBox("computer")?.disabled, ...ticked(kindBox("computer"), box(BUILDER))]).toEqual([false, "true", "true"])
})

test("the search finds a name, a detail, a kind and the space a thing is in, and Enter in it adds nothing", async () => {
  const folder = testItem("project", "prj_3", "docs", { home: CAUDRA, detail: "~/work/handbook" })
  const hub = holding([WEBSITE, folder, BUILDER, NOTES])
  await openAdd(hub)
  const found = async (words: string) => {
    await type(testId("space-add-search"), words)
    return offered()
  }
  expect([await found("SITE"), await found("handbook"), await found("computers"), await found("project client")]).toEqual([[itemKey(WEBSITE)], [itemKey(folder)], [itemKey(BUILDER)], [itemKey(WEBSITE)]])
  expect([await found("nothing like it"), testId("space-add")?.textContent?.includes(NO_ITEM)]).toEqual([[], true])

  await found("")
  await click(box(WEBSITE))
  await pause()
  const enter = new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true })
  testId("space-add-search")!.dispatchEvent(enter)
  expect([enter.defaultPrevented, saveButton().disabled]).toEqual([true, false])
})

test("notes are proposed to be only read", async () => {
  const notes = { ...NOTES, shared: [] }
  await openAdd(holding([notes]))
  await click(testId("space-add-way-share"))
  expect(testId("space-item-access-use")?.getAttribute("aria-checked")).toBe("true")
  await click(box(notes))
  expect(testId("space-item-access-read")?.getAttribute("aria-checked")).toBe("true")
})

test("a space that has everything says that there is nothing to add", async () => {
  await openAdd(holding([OWN]))
  expect(testId("space-add")?.textContent).toContain(NOTHING_TO_ADD.move)
  expect(shows("space-add-search")).toBe(false)
  await click(testId("space-add-way-share"))
  expect(testId("space-add")?.textContent).toContain(NOTHING_TO_ADD.share)
})

const listing = (id: string, name: string) => ({ ...NO_COMPUTERS, listing: [{ id, name } as Computer] })

const FOLLOWING = testMachine([], { spaces: { confirmed: TEST_SPACES.revision, blocked: null } })
const TRAINER = testItem("computer", "cmp_2", "trainer", { home: CLIENT })

test("nothing is offered while the contents of the spaces are read", async () => {
  const { store } = await openAdd(holding([], { answers: { [SPACE_ITEMS_PATH]: new Promise(() => undefined) } }), [FOLLOWING])
  await act(async () => store.setState({ computers: { [FOLLOWING.id]: listing(TRAINER.item, TRAINER.name) } }))
  expect([testId("space-add")?.querySelector('[role="status"]')?.textContent, offered()]).toEqual([READING_CONTENTS, []])
})

test("contents that do not load say so, offer nothing, and are read again when asked", async () => {
  const hub = holding([WEBSITE, { ...TRAINER, name: "" }], { down: [SPACE_ITEMS_PATH] })
  const { store } = await openAdd(hub, [FOLLOWING])
  await act(async () => store.setState({ computers: { [FOLLOWING.id]: listing(TRAINER.item, TRAINER.name) } }))
  expect([testId("space-add-failed")?.textContent, offered()]).toEqual([CONTENTS_FAILED, []])
  expect(testId("space-add")?.textContent).not.toContain(NOTHING_TO_ADD.move)

  hub.down = []
  await click(buttonNamed(TRY_AGAIN))
  expect([shows("space-add-failed"), lines()]).toEqual([false, ["websiteClient", "trainerClient"]])
})

test("a computer of a linked machine takes its name from there, and one that no machine lists is left out", async () => {
  const gpu = testMachine(["yolo"])
  const hub = holding(["cmp_2", "cmp_3"].map((id) => testItem("computer", id, "", { home: CLIENT })))
  const { store } = await openAdd(hub, [gpu])
  expect(offered()).toEqual([])
  expect(hub.read).toContain(computersPath(gpu.id))
  await act(async () => store.setState({ computers: { [gpu.id]: listing("cmp_2", "trainer") } }))
  expect(lines()).toEqual(["trainerClient"])
})

test("a computer of a linked machine that no space got yet is in General, unless that machine has spaces of its own", async () => {
  const gpu = testMachine([], { spaces: { confirmed: TEST_SPACES.revision, blocked: null } })
  const apart = testMachine([], { id: testNodeId("apart"), label: "apart", spaces: { confirmed: null, blocked: "apart has spaces of its own." } })
  const hub = holding([])
  const { store } = await openAdd(hub, [gpu, apart])
  await act(async () => store.setState({ computers: { [gpu.id]: listing("cmp_2", "trainer"), [apart.id]: listing("cmp_3", "builder") } }))
  expect(lines()).toEqual(["trainerGeneral"])
  await click(box(testItem("computer", "cmp_2", "trainer")))
  await pause()
  expect(hub.sent.at(-1)?.body).toEqual({ items: [{ kind: "computer", item: "cmp_2" }], access: "home" })
})

test("on a machine that a hub manages only what stays on it can be added", async () => {
  await openAdd(holding([WEBSITE, NOTES, BUILDER, PROFILE, TOKEN], { view: { ...TEST_SPACES, managed_by: "Home hub" } }))
  expect(offered()).toEqual([itemKey(PROFILE)])
  await click(testId("space-add-way-share"))
  expect(offered()).toEqual([PROFILE, TOKEN].map(itemKey))
})
