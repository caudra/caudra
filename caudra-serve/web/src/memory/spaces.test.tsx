import { afterEach, expect, test } from "bun:test"
import { act, type ReactNode } from "react"

import { CollectionView } from "#web/memory/collection-page"
import { HubMemoryPage } from "#web/memory/collections-page"
import { ACTIVITY_VIEW } from "#web/memory/links"
import { pageAddress, pageNamed } from "#web/spaces/space-pages"
import { buttonNamed, choose, click, flush, menuOf, mount, pause, pickFromMenu, press, shows, testId, testIds, type, unmount } from "#web/test/spaces"
import { inSpace } from "@/env/text"
import { MEMORY_SEARCH_LIMIT, SEARCH_DEBOUNCE_MS } from "@/headless/use-memory-search"
import { HUB_PROJECTS_PATH } from "@/hub-projects/api"
import { collectionPath, collectionsPath, HUB_MEMORY, searchPath, type CollectionHit, type MemoryCollection, type NoteHit } from "@/memory/api"
import { actionsFor, DELETE, LOADING_MEMORY, LOCAL_SECTION, LOCAL_UNPLACED, MANAGE_NODES, NEW_COLLECTION, noBestMatches, noMatches, resultCount, SHARED_SECTION } from "@/memory/text"
import { GENERAL, type SpaceId, type SpacesView } from "@/spaces/api"
import { CANCEL, fromSpace, inAndSharedWith, MOVE_ITEM, SHARE_ITEM, stopSharingWith } from "@/spaces/text"
import { CAUDRA, CLIENT, ONLY_GENERAL, RELEASE, spacesHub, TEST_SPACES, testItem, unknownSpace, type SpacesHub } from "@/test/spaces"

const PAGE = pageNamed("memory")
const collectionAddress = (id: string) => `${PAGE.everything}/${id}`
const COLLECTIONS_PATH = collectionsPath(HUB_MEMORY)
const [SEARCH_PATH] = searchPath(HUB_MEMORY, { q: "" }).split("?") as [string]
const WEB = "prj_web"
const WEB_FOLDER = "web-0123456789abcdef"
const QUERY = "deploy"
const NOTE = `${QUERY}.md`
const NEW = "ops"

const collection = (id: string, extra: Partial<MemoryCollection> = {}): MemoryCollection => ({
  id, kind: "shared", description: "", belongs: "", excludes: "", sensitive: false, everywhere: true, targets: [], created_by: "operator",
  origin_node: null, generation: "1", created_ms: 0, updated_ms: 0, revision: 1, note_count: 1, tokens: 0, members: [], ...extra,
})
const STYLE = collection("style")
const WEB_NOTES = collection("local:web", { kind: "local", project: WEB_FOLDER })
/** Its folder belongs to no project. */
const LAB_NOTES = collection("local:lab", { kind: "local", project: "lab-0123456789abcdef" })
const COLLECTIONS = [collection("brand"), collection("default"), collection("release"), STYLE, LAB_NOTES, WEB_NOTES]
/** General has `default`, Caudra `style` and the project web, Release `release`. Client shares `brand` with Caudra. */
const ITEMS = [
  testItem("memory", "default", "default"),
  testItem("memory", "release", "release", { home: RELEASE }),
  testItem("memory", "style", "style", { home: CAUDRA }),
  testItem("memory", "brand", "brand", { home: CLIENT, shared: [{ space: CAUDRA, access: "read" }] }),
  testItem("project", WEB, "web", { home: CAUDRA }),
]
const FROM_CLIENT = fromSpace("Client", "read")

const collectionHit = ({ id, kind, project }: MemoryCollection): CollectionHit => ({ id, kind, project, description: "", note_count: 1, match: { field: "name", text: id, highlights: [] } })
const noteHit = ({ id }: MemoryCollection): NoteHit => ({ collection: id, name: NOTE, tokens: 1, updated_ms: 0, match: { field: "name", text: NOTE, highlights: [] } })
/** Every collection and a note of each matches. */
const EVERYTHING = { collections: COLLECTIONS.map(collectionHit), notes: COLLECTIONS.map(noteHit), truncated: false }
/** Only something of Release matches. */
const IN_RELEASE = { collections: [], notes: [noteHit(collection("release"))], truncated: false }

/** What the hub says of the {@link COLLECTIONS}, but not of its projects. */
const WITHOUT_PROJECTS = {
  [COLLECTIONS_PATH]: { revision: "1", collections: COLLECTIONS },
  [collectionPath(HUB_MEMORY, STYLE.id)]: { ...STYLE, notes: [] },
  [`${collectionPath(HUB_MEMORY, NEW)}/placement-review`]: { projects: [], project: null, up_to_date: false, review: null },
  [SEARCH_PATH]: EVERYTHING,
}
const ANSWERS = { ...WITHOUT_PROJECTS, [HUB_PROJECTS_PATH]: { projects: [{ id: WEB, name: "web", aliases: [], folders: [{ node: null, local_id: WEB_FOLDER }] }] } }

afterEach(unmount)

/** Shows `page` at the address `at` while `space` is picked. */
async function show(page: ReactNode, at: string, space: SpaceId | null, start: Partial<SpacesHub> = {}) {
  const hub = spacesHub({ items: { revision: TEST_SPACES.revision, items: ITEMS }, answers: ANSWERS, write: () => Response.json(collection(NEW)), ...start })
  const { store } = await mount(hub, page, { at })
  await act(async () => {
    store.setState({ space })
    await store.getState().refreshSpaceItems()
  })
  await flush()
  return hub
}
/** Opens the page of `space`, or the one of every space for null, which picks that space too. */
const open = (space: SpaceId | null, start?: Partial<SpacesHub>, search = "") => show(<HubMemoryPage />, `${pageAddress(PAGE, space)}${search}`, space, start)
const openStyle = (space: SpaceId | null, start?: Partial<SpacesHub>) => show(<CollectionView owner={HUB_MEMORY} id={STYLE.id} />, collectionAddress(STYLE.id), space, start)

const tabs = () => ["memory-tab-local", "memory-tab-shared"].map((id) => testId(id)?.textContent)
const listed = () => testIds("memory-collection").map(({ dataset }) => dataset.collection)
const menu = (id: string) => document.querySelector<HTMLElement>(`[aria-label="${actionsFor(id)}"]`)
async function search(query = QUERY) {
  await type(testId("memory-search-field"), query)
  await pause(SEARCH_DEBOUNCE_MS)
}
/** What each match is called, the collection of a note, and what it says of where that is from. */
const matches = () => testIds("memory-search-result").map((row) => [row.querySelector(".font-mono")!.textContent, testId("memory-search-note-collection", row)?.textContent, testId("item-place", row)?.textContent])

test("the search of every space says which one each match is from", async () => {
  const hub = await open(null)
  await search()

  const places = [["brand", inAndSharedWith("Client", ["Caudra"])], ["default", "General"], ["release", "Release"], ["style", "Caudra"], ["lab", undefined], ["web", "Caudra"]]
  expect(matches()).toEqual([...places.map(([name, place]) => [name, undefined, place]), ...places.map(([name, place]) => [NOTE, name, place])])
  expect(hub.read.at(-1)).toBe(searchPath(HUB_MEMORY, { q: QUERY }))
})

test("the search of a space finds only what that space has, among as many matches as the server gives", async () => {
  const hub = await open(CAUDRA)
  await search()

  const places = [["brand", FROM_CLIENT], ["style", undefined], ["web", undefined]]
  expect(matches()).toEqual([...places.map(([name, place]) => [name, undefined, place]), ...places.map(([name, place]) => [NOTE, name, place])])
  expect(testId("memory-search-status")?.textContent).toBe(resultCount(6))
  expect(hub.read.at(-1)).toBe(searchPath(HUB_MEMORY, { q: QUERY, limit: MEMORY_SEARCH_LIMIT }))
})

test.each<[string, SpaceId | null, unknown, string]>([
  ["nothing matches anywhere", null, { ...IN_RELEASE, notes: [] }, noMatches(QUERY)],
  ["nothing in the space matches", CAUDRA, IN_RELEASE, noMatches(QUERY, "Caudra")],
  ["the space may have matches that the server left out", CAUDRA, { ...IN_RELEASE, truncated: true }, noBestMatches("Caudra")],
])("the search says when %s", async (_, space, answer, said) => {
  await open(space, { answers: { ...ANSWERS, [SEARCH_PATH]: answer } })
  await search()

  expect([testId("memory-search-empty")?.textContent, testId("memory-search-status")?.textContent, matches()]).toEqual([said, said, []])
})

test("on the page of a collection the search looks in the picked space, where the way back leads", async () => {
  await openStyle(RELEASE)
  await search()

  expect(matches().map(([name]) => name)).toEqual(["release", NOTE])
})

test.each<[string, SpacesView, SpaceId | null, string | null, SpaceId | undefined, string | null]>([
  ["General while it is the only space", ONLY_GENERAL, null, null, undefined, null],
  ["General from the page of every space", TEST_SPACES, null, null, undefined, null],
  ["the space picked on the page of every space", TEST_SPACES, null, "Client", CLIENT, null],
  ["General from its own page", TEST_SPACES, GENERAL, null, undefined, "General"],
  ["the space whose page is open", TEST_SPACES, CAUDRA, null, CAUDRA, "Caudra"],
])("a new collection goes to %s", async (_, view, page, picked, space, named) => {
  const hub = await open(page, { view })
  await click(testId("memory-new-collection-open"))
  expect([document.querySelector("[role=dialog] h2")?.textContent, shows("new-thing-space")]).toEqual([inSpace(NEW_COLLECTION, named), page === null && view !== ONLY_GENERAL])

  if (picked) await choose(testId("new-thing-space"), picked)
  await type(testId("memory-new-name"), NEW)
  await click(testId("memory-new-save"))
  expect(hub.sent[0]).toMatchObject({ method: "POST", path: COLLECTIONS_PATH, body: { name: NEW, everywhere: true } })
  expect((hub.sent[0]!.body as { space?: SpaceId }).space).toBe(space)
  expect(shows("memory-new-collection")).toBe(false)
})

test("a collection that the server refuses for its space says why in the form, which stays open", async () => {
  await open(CLIENT, { write: () => unknownSpace(CLIENT) })
  await click(testId("memory-new-collection-open"))
  await type(testId("memory-new-name"), NEW)
  await click(testId("memory-new-save"))

  expect(testId("memory-new-failed")?.textContent).toBe(((await unknownSpace(CLIENT).json()) as { error: string }).error)
})

test("notes whose folder no project has are those of General", async () => {
  await open(GENERAL, {}, "?tab=local")

  expect([tabs(), listed()]).toEqual([[`${LOCAL_SECTION} · 1`, `${SHARED_SECTION} · 1`], [LAB_NOTES.id]])
})

test.each<[string, SpaceId | null, boolean]>([
  ["a space waits for them", CAUDRA, true],
  ["every space does not", null, false],
])("while the projects are read, which tell where the project notes are, the page of %s", async (_, space, waits) => {
  await open(space, { answers: WITHOUT_PROJECTS })
  const said = [...document.querySelectorAll('[role="status"]')].map(({ textContent }) => textContent)

  expect([said.includes(LOADING_MEMORY), listed().length === 0]).toEqual([waits, waits])
})

test("when the projects cannot be read, a space lists its collections and says that its project notes are missing", async () => {
  await open(CAUDRA, { down: [HUB_PROJECTS_PATH] })
  expect([tabs(), listed()]).toEqual([[LOCAL_SECTION, `${SHARED_SECTION} · 2`], ["style", "brand"]])
  await search()
  expect(testId("memory-search-unplaced")?.textContent).toBe(LOCAL_UNPLACED)

  await press(testId("memory-tab-local"), "Enter")
  expect([testId("memory-unplaced")?.textContent, listed()]).toEqual([LOCAL_UNPLACED, []])
})

test("the activity of every collection shows only on the page of every space", async () => {
  await open(CAUDRA, {}, `?view=${ACTIVITY_VIEW}`)

  expect([shows("memory-activity-page"), shows("memory-activity-open"), listed()]).toEqual([false, false, ["style", "brand"]])
})

test("every collection can be moved and shared, but the default one not deleted", async () => {
  await open(null)

  expect(await menuOf(menu("default"))).toEqual([MANAGE_NODES, MOVE_ITEM, SHARE_ITEM])
  expect(await menuOf(menu("style"))).toEqual([MANAGE_NODES, MOVE_ITEM, SHARE_ITEM, DELETE])
})

test("the page of a collection says where it is and can move and share it, and gets the focus back from the dialog", async () => {
  const shared = testItem("memory", STYLE.id, STYLE.id, { home: CAUDRA, shared: [{ space: CLIENT, access: "read" }] })
  await openStyle(null, { items: { revision: TEST_SPACES.revision, items: [shared] } })
  expect(testId("item-place")?.textContent).toBe(inAndSharedWith("Caudra", ["Client"]))

  menu(STYLE.id)!.focus()
  await pickFromMenu(menu(STYLE.id), MOVE_ITEM)
  await click(buttonNamed(CANCEL))
  await pause()
  expect(document.activeElement === menu(STYLE.id)).toBe(true)
  expect(await menuOf(menu(STYLE.id))).toEqual([MOVE_ITEM, SHARE_ITEM, stopSharingWith("Client"), DELETE])
})
