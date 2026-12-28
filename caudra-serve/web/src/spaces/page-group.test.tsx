import { afterEach, expect, spyOn, test } from "bun:test"
import { act } from "react"

import { AttentionContext } from "#web/attention/context"
import { attentionIndex } from "#web/attention/model"
import { SidebarProvider } from "#web/components/ui/sidebar"
import { WORKSPACE } from "#web/fleet/navigation"
import { maxWidthQuery, PHONE_LAYOUT_PX } from "#web/lib/breakpoints"
import { IN_ALL_SPACES, IN_THIS_SPACE, PageGroup } from "#web/spaces/page-group"
import { pageAddress, pageNamed, SPACE_PAGES } from "#web/spaces/space-pages"
import { click, flush, mount, shows, testId, unmount } from "#web/test/spaces"
import type { Issue } from "@/attention/issues"
import { ALL_SPACES, type SpaceId, type SpaceView } from "@/spaces/api"
import { CAUDRA, CLIENT, ONLY_GENERAL, RELEASE, spacesHub, TEST_SPACES, testItem, withSpace } from "@/test/spaces"

const BOARD = "board"
const ISSUES: Issue[] = [
  { kind: "review", key: "held", review: "held", count: 2, priority: "waiting" },
  { kind: "app", key: `app:${BOARD}`, name: BOARD, health: "failing", reason: undefined, count: 1, priority: "failure" },
]
const ATTENTION = { ...attentionIndex(ISSUES), risks: [], status: null, overview: () => undefined, visit: () => undefined, connected: true }
const media = spyOn(window, "matchMedia")

afterEach(() => {
  unmount()
  media.mockRestore()
  localStorage.clear()
})

const group = (rail = false) => (
  <AttentionContext.Provider value={ATTENTION}>
    <SidebarProvider><PageGroup rail={rail} /></SidebarProvider>
  </AttentionContext.Provider>
)
const nav = () => document.querySelector("nav")!
const links = () => [...nav().querySelectorAll("a")]
const pick = async (store: Awaited<ReturnType<typeof mount>>["store"], space: SpaceId | null) => {
  await act(async () => store.getState().pickSpace(space))
  await flush()
}

test.each([
  ["a phone", true],
  ["a desktop", false],
])("on %s the pages start folded: %p, and stay as the user left them", async (_, phone) => {
  media.mockImplementation((query) => ({ matches: phone && query === maxWidthQuery(PHONE_LAYOUT_PX), media: query, addEventListener: () => undefined, removeEventListener: () => undefined }) as unknown as MediaQueryList)
  const state = () => [testId("space-pages-fold")!.getAttribute("aria-expanded"), links().length > 0]
  const [first, second] = phone ? [["false", false], ["true", true]] : [["true", true], ["false", false]]

  await mount(spacesHub(), group())
  expect(state()).toEqual(first!)
  await click(testId("space-pages-fold"))
  expect(state()).toEqual(second!)
  unmount()
  await mount(spacesHub(), group())
  expect(state()).toEqual(second!)
  await click(testId("space-pages-fold"))
  expect(state()).toEqual(first!)
})

test("the pages are those of the picked space, or of every space while none is picked, and the open one is marked", async () => {
  const { store } = await mount(spacesHub(), group(), { at: pageAddress(pageNamed("limits"), RELEASE) })
  const shown = () => ({ heading: testId("space-pages-fold")!.textContent, leads: links().map((link) => link.getAttribute("href")), open: links().filter((link) => link.getAttribute("aria-current") === "page").map((link) => link.dataset.testid) })
  const leads = (space: SpaceId | null) => SPACE_PAGES.map((page) => pageAddress(page, space))

  expect(shown()).toEqual({ heading: IN_ALL_SPACES, leads: leads(null), open: ["space-page-limits"] })
  await pick(store, RELEASE)
  expect(shown()).toEqual({ heading: IN_THIS_SPACE, leads: leads(RELEASE), open: ["space-page-limits"] })
})

test("while there is only General, the pages name no space", async () => {
  await mount(spacesHub({ view: ONLY_GENERAL }), group())
  expect([testId("space-pages-fold")!.textContent, nav().getAttribute("aria-label")]).toEqual([WORKSPACE, WORKSPACE])
})

test("the narrow sidebar names each page, without its fold and what was spent", async () => {
  await mount(spacesHub(), group(true))
  expect(links().map((link) => link.getAttribute("aria-label"))).toEqual(SPACE_PAGES.map(({ label }) => label))
  expect([shows("space-pages-fold"), shows("page-spend")]).toEqual([false, false])
})

test.each<[string, SpaceId | null, SpaceId, Partial<SpaceView>, string]>([
  ["a budget in dollars", CLIENT, CLIENT, { spent: { usd: 46.2, tokens: 9, per: "day" }, limits: { budget: { usd: 50, per: "day" } } }, "$46.20 of $50"],
  ["a budget in tokens", CLIENT, CLIENT, { spent: { usd: 9, tokens: 1_830_000, per: "week" }, limits: { budget: { tokens: 5_000_000, per: "week" } } }, "1.8m of 5m"],
  ["no budget", CLIENT, CLIENT, { spent: { usd: 3.1, tokens: 12, per: "month" } }, "$3.10"],
  ["what every space spent while none is picked", null, ALL_SPACES, { spent: { usd: 120.4, tokens: 12, per: "month" } }, "$120"],
])("beside the limits stands %s", async (_, picked, space, change, words) => {
  const { store } = await mount(spacesHub({ view: withSpace(TEST_SPACES, space, change) }), group())
  await pick(store, picked)
  expect(testId("page-spend", testId("space-page-limits")!)?.textContent).toBe(words)
})

test("a page is marked while something it lists needs the user, an app only where the space has it", async () => {
  const { store } = await mount(spacesHub({ items: { revision: TEST_SPACES.revision, items: [testItem("app", BOARD, BOARD, { home: CAUDRA })] } }), group())
  await act(async () => store.getState().refreshSpaceItems())
  const marked = () => links().filter((link) => link.querySelector("[data-testid^=attention-]") !== null).map((link) => link.dataset.testid)

  expect(marked()).toEqual(["space-page-agents", "space-page-apps"])
  await pick(store, CAUDRA)
  expect(marked()).toEqual(["space-page-agents", "space-page-apps"])
  await pick(store, CLIENT)
  expect(marked()).toEqual(["space-page-agents"])
})
