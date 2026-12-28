import { afterEach, expect, test } from "bun:test"
import { act } from "react"

import { addressOf, buttonNamed, click, flush, menuOf, openPage, pause, pickFromMenu, saveButton, shows, testId, testIds, toastsSaid, unmount } from "#web/test/spaces"
import { ALL_SPACES, GENERAL, SPACE_ITEMS_PATH, SPACES_PATH, type Limits, type SpaceItems, type SpacesView } from "@/spaces/api"
import {
  ADD_ITEMS,
  CANCEL,
  CHANGE_ON_HUB,
  DELETE,
  KEEP_WORK_APART,
  LIMIT_EVERYTHING,
  managedBy,
  MOVE_SPACE,
  NEW_SPACE_INSIDE,
  PAUSE,
  PAUSED,
  pausedByText,
  RENAME,
  RESUME,
  resumedSpace,
  resumeNamed,
  SPACES,
  SPACES_DETAIL,
} from "@/spaces/text"
import { CANARY, CAUDRA, CLIENT, ONLY_GENERAL, RELEASE, saves, spacesHub, TEST_SPACES, testItem, testMachine, testStatus, withSpace } from "@/test/spaces"

const OVERVIEW = "/spaces"
const MANAGED: SpacesView = { ...TEST_SPACES, managed_by: "Home hub" }
const asking = (action: string) => `${action}…`
/** What the hub tells of General before and after it gets a project, which leaves the spaces at their revision. */
const [BEFORE, AFTER]: [SpaceItems, SpaceItems] = [["website"], ["website", "docs"]].map((names) => ({ revision: TEST_SPACES.revision, items: names.map((name) => testItem("project", `prj_${name}`, name)) })) as [SpaceItems, SpaceItems]

afterEach(unmount)

const row = (space: string) => document.querySelector<HTMLElement>(`[data-testid="space-row"][data-space="${space}"]`)!
const more = (space: string) => testId("space-more", row(space))

test("without spaces the page says what they are for, and leads to the limits of everything", async () => {
  const { router } = await openPage(spacesHub({ view: ONLY_GENERAL }), OVERVIEW)
  expect(testId("spaces-empty")?.textContent).toContain(KEEP_WORK_APART)
  expect(shows("space-tree")).toBe(false)
  await click(buttonNamed(LIMIT_EVERYTHING))
  expect(router.state.location.pathname).toBe(addressOf("limits", ALL_SPACES))
})

test("a machine that a hub manages offers nothing while it has no spaces", async () => {
  await openPage(spacesHub({ view: { ...ONLY_GENERAL, managed_by: "Home hub" } }), OVERVIEW)
  expect(testId("spaces-empty")?.querySelectorAll("button").length).toBe(0)
})

test("the page says what it holds, and its docs stay open beside the page of a space", async () => {
  const { router } = await openPage(spacesHub(), OVERVIEW)
  expect(testId("spaces")?.textContent).toContain(SPACES_DETAIL)
  await click(document.querySelector(`[aria-label="Help with ${SPACES}"]`))
  await click(row(RELEASE))
  expect([router.state.location.pathname, router.state.location.search]).toEqual([addressOf("limits", RELEASE), { panel: "docs", doc: "spaces/web" }])
})

test("the tree shows where each space is, what it holds, and which one runs, waits, is paused, or has spent its budget", async () => {
  const items = [testItem("project", "prj_1", "website", { home: CAUDRA }), testItem("project", "prj_2", "caudra", { home: CAUDRA })]
  const limits: Limits = { budget: { usd: 5, per: "day" } }
  const spent = withSpace(TEST_SPACES, CLIENT, { limits, spent: { usd: 5, tokens: 0, per: "day" } })
  const view = withSpace(withSpace(spent, GENERAL, { limits, spent: { usd: 1, tokens: 0, per: "day" } }), RELEASE, { paused: true })
  const { store } = await openPage(spacesHub({ view, items: { revision: 12, items } }), OVERVIEW)
  await act(async () => store.setState({ statuses: { s1: testStatus("s1", "working", CANARY), s2: testStatus("s2", { blocked: "question" }, CLIENT) } }))
  const around = (space: string) => row(space).closest("li")!.parentElement!.closest("li")?.querySelector<HTMLElement>('[data-testid="space-row"]')?.dataset.space
  expect(testIds("space-row").map(({ dataset }) => [dataset.space, around(dataset.space!)])).toEqual([
    [ALL_SPACES, undefined], [GENERAL, ALL_SPACES], [CAUDRA, ALL_SPACES], [RELEASE, CAUDRA], [CANARY, RELEASE], [CLIENT, ALL_SPACES],
  ])
  expect(testId("space-summary", row(CAUDRA))?.textContent).toBe("caudra and website · starts in YOLO · limits tools")
  expect([RELEASE, CANARY, CAUDRA].map((space) => testId("space-paused", row(space))?.textContent)).toEqual([PAUSED, pausedByText("Release"), undefined])
  expect([ALL_SPACES, CAUDRA, CANARY, CLIENT].map((space) => testId("space-running", row(space))?.textContent)).toEqual(["1 running", "1 running", "1 running", undefined])
  expect(testId("space-waiting", row(CLIENT))?.textContent).toBe("1 waiting")
  expect(row(CLIENT).textContent).toContain("$5.00 of $5 today")
  expect([GENERAL, CLIENT].map((space) => row(space).querySelector('[data-slot="progress-indicator"]')!.classList.contains("bg-destructive"))).toEqual([false, true])
})

test("the name of a space and the rest of its row lead to its limits, and the first row to those of all", async () => {
  const { router } = await openPage(spacesHub(), OVERVIEW)
  expect(testIds("space-row").map((shown) => shown.querySelector("a")!.getAttribute("href"))).toEqual([ALL_SPACES, GENERAL, CAUDRA, RELEASE, CANARY, CLIENT].map((space) => addressOf("limits", space)))
  await click(testId("baseline-limits"))
  expect(router.state.location.pathname).toBe(addressOf("limits", ALL_SPACES))
})

test("each space offers what can be done with it, and General neither a new name nor another place", async () => {
  await openPage(spacesHub({ view: withSpace(TEST_SPACES, RELEASE, { paused: true }) }), OVERVIEW)
  const always = [NEW_SPACE_INSIDE, asking(ADD_ITEMS)]
  const own = [asking(RENAME), MOVE_SPACE, DELETE]
  const offered = []
  for (const space of [GENERAL, CLIENT, RELEASE, CANARY]) offered.push(await menuOf(more(space)))
  expect(offered).toEqual([[...always, asking(PAUSE)], [...always, asking(PAUSE), ...own], [...always, RESUME, ...own], [...always, resumeNamed("Release"), ...own]])
  expect([shows("space-more", row(ALL_SPACES)), shows("baseline-limits", row(ALL_SPACES))]).toEqual([false, true])
})

test("a paused space is resumed from any row that it holds still", async () => {
  const said = toastsSaid()
  const hub = spacesHub({ view: withSpace(TEST_SPACES, RELEASE, { paused: true }), write: saves(RELEASE) })
  await openPage(hub, OVERVIEW)
  await pickFromMenu(more(CANARY), resumeNamed("Release"))
  expect(hub.sent.map(({ method, path, body }) => [method, path, body])).toEqual([["PATCH", `${SPACES_PATH}/${RELEASE}`, { paused: false }]])
  expect(said()).toEqual([[resumedSpace("Release"), true]])
})

test.each([
  [asking(PAUSE), "space-pause"],
  [asking(RENAME), "space-rename"],
  [MOVE_SPACE, "space-move"],
  [NEW_SPACE_INSIDE, "space-new"],
  [asking(ADD_ITEMS), "space-add"],
  [DELETE, "space-delete"],
])("%s asks in a dialog, and the focus goes back to the row once that is closed", async (action, dialog) => {
  await openPage(spacesHub(), OVERVIEW)
  more(CLIENT)!.focus()
  await pickFromMenu(more(CLIENT), action)
  expect(shows(dialog)).toBe(true)
  await click(buttonNamed(CANCEL))
  await pause()
  expect([shows(dialog), document.activeElement === more(CLIENT)]).toEqual([false, true])
})

test.each<[string, SpacesView, () => Promise<void>]>([
  ["the first space", ONLY_GENERAL, () => click(testId("space-new-start", testId("spaces-empty")!))],
  ["a new space", TEST_SPACES, () => click(testId("space-new-start"))],
  ["a space", TEST_SPACES, () => pickFromMenu(more(RELEASE), asking(ADD_ITEMS))],
])("what %s can take is read as the dialog opens, and what was known is offered meanwhile", async (_, view, open) => {
  const hub = spacesHub({ view, items: BEFORE })
  await openPage(hub, OVERVIEW)
  const answer = Promise.withResolvers<SpaceItems>()
  hub.answers[SPACE_ITEMS_PATH] = answer.promise
  await open()
  const offered = () => testIds("space-item-check").map(({ dataset }) => dataset.item)
  expect(offered()).toEqual(["project/prj_website"])

  answer.resolve(AFTER)
  await flush()
  expect(offered()).toEqual(["project/prj_docs", "project/prj_website"])
})

test("what the spaces hold is read as the page opens", async () => {
  const hub = spacesHub({ items: BEFORE })
  const { router } = await openPage(hub, addressOf("limits", CLIENT))
  hub.items = AFTER
  await act(() => router.navigate({ to: OVERVIEW }))
  await flush()
  expect(testId("space-summary", row(GENERAL))?.textContent).toStartWith("docs and website")
})

test("on a machine that a hub manages the page says so, and a space only takes the things that stay there", async () => {
  await openPage(spacesHub({ view: MANAGED }), OVERVIEW)
  expect(testId("spaces-managed")?.textContent).toBe(`${managedBy("Home hub")}${CHANGE_ON_HUB}`)
  expect([shows("space-new-start"), await menuOf(more(CLIENT))]).toEqual([false, [asking(ADD_ITEMS)]])
})

test("a linked machine that keeps out of the spaces says why", async () => {
  const blocked = "gpu has spaces of its own."
  await openPage(spacesHub(), OVERVIEW, [testMachine(["yolo"], { spaces: { confirmed: null, blocked } })])
  expect(testId("space-machines")?.textContent).toBe(blocked)
})

test("a space that is deleted gives its row back to the page, which takes the focus", async () => {
  const hub = spacesHub({
    write: (sent) => {
      if (!sent.preview) hub.view = { ...TEST_SPACES, revision: 13, spaces: TEST_SPACES.spaces.filter(({ id }) => id !== CANARY) }
      return saves(null)(sent)
    },
  })
  const { router } = await openPage(hub, OVERVIEW)
  more(CANARY)!.focus()
  await pickFromMenu(more(CANARY), DELETE)
  await pause()
  await click(saveButton())
  await pause()
  expect([router.state.location.pathname, shows("space-delete"), row(CANARY) === null]).toEqual([OVERVIEW, false, true])
  expect(document.activeElement === testId("space-page-scroller")!.firstElementChild).toBe(true)
})
