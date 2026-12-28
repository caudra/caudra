import { afterEach, expect, test } from "bun:test"
import { act } from "react"

import { CenterArea } from "#web/center/center-area"
import { NO_MATCHES } from "#web/components/list-picker"
import { SidebarProvider } from "#web/components/ui/sidebar"
import { activityLabel } from "#web/sessions/activity-mark"
import { OVERVIEW } from "#web/spaces/space-pages"
import { EVERY_SPACE } from "#web/spaces/switch"
import { MANAGE_SPACES, SpaceSwitcher, SWITCH_SPACE } from "#web/spaces/switcher"
import { addressOf, click, mount, pause, press, saveButton, shows, testId, testIds, type, unmount } from "#web/test/spaces"
import { activeTab, chatTab, tabId } from "@/center/model"
import { SELF_NODE } from "@/lib/node"
import { projectGroup, type Project } from "@/projects/api"
import type { SpaceId } from "@/spaces/api"
import { NEW_SPACE as NEW, PAUSED, PICKED_SPACE } from "@/spaces/text"
import { CANARY, CAUDRA, CLIENT, NEW_SPACE, ONLY_GENERAL, RELEASE, saves, spacesHub, TEST_SPACES, testSpace, testStatus, TWO_RELEASES, withSpace } from "@/test/spaces"

const SPACES_LISTED = [EVERY_SPACE, "General", "Caudra", "Caudra / Release", "Caudra / Release / Canary", "Client"]
const ACTIONS = [MANAGE_SPACES, NEW]
const SESSION = "ses_01kd0000000000000000000001"
const CHAT = `/sessions/${SESSION}`
const PROJECT: Project = { id: "app", root: "/work/app", name: "App", worktrees: null, sessions: [], spaces: [RELEASE] }

afterEach(unmount)

const options = () => [...document.querySelectorAll<HTMLElement>('[role="option"]')]
const listed = () => options().map(({ textContent }) => textContent)
/** The option that the arrow keys are on, as the search box tells it. */
const active = () => document.getElementById(testId("space-search")!.getAttribute("aria-activedescendant")!)?.textContent
const choice = (space: SpaceId | null) => (space === null ? testId("space-choice-all") : testIds("space-choice").find((option) => option.dataset.space === space)!)

/** The switcher at the address `at`, with `picked` picked and its list open. */
async function openSwitcher({ hub = spacesHub(), at = "/", picked = null }: { hub?: ReturnType<typeof spacesHub>; at?: string; picked?: SpaceId | null } = {}) {
  const page = await mount(hub, <SidebarProvider><SpaceSwitcher look="sidebar" /></SidebarProvider>, { at })
  await act(async () => page.store.getState().pickSpace(picked))
  await click(testId("space-switcher"))
  return page
}

test("the list has each space below the one around it, whose name a screen reader says first", async () => {
  await openSwitcher()
  expect(listed()).toEqual([...SPACES_LISTED, ...ACTIONS])
  expect(options().map((option) => option.querySelector(".sr-only")?.textContent)).toEqual(["", "", "", "Caudra / ", "Caudra / Release / ", "", "", ""])
})

test("the picked space is named on the button and marked in the list, and so is a pause that holds it", async () => {
  await openSwitcher({ hub: spacesHub({ view: withSpace(TEST_SPACES, CAUDRA, { paused: true }) }), picked: RELEASE })
  expect(testId("space-switcher")!.getAttribute("aria-label")).toBe(`${SWITCH_SPACE}. Caudra / Release, ${PAUSED}`)
  expect(options().filter((option) => option.getAttribute("aria-current") === "true").map(({ dataset }) => dataset.space!)).toEqual([RELEASE])
  expect([active(), choice(CAUDRA)!.textContent]).toEqual(["Caudra / Release", `Caudra${PAUSED}`])
})

test("two spaces of one name are told apart on the button and in the list", async () => {
  await openSwitcher({ hub: spacesHub({ view: TWO_RELEASES }), picked: NEW_SPACE })
  expect(testId("space-switcher")!.textContent).toBe("Client / Release")
  await type(testId("space-search"), "release")
  expect(testIds("space-choice").map(({ textContent }) => textContent)).toEqual(["Caudra / Release", "Caudra / Release / Canary", "Client / Release"])
})

test("typing finds a space by any part of its path, and Enter picks the first", async () => {
  const { store } = await openSwitcher()
  await type(testId("space-search"), " caudra / re ")
  expect(listed()).toEqual(["Caudra / Release", "Caudra / Release / Canary", ...ACTIONS])
  await press(testId("space-search"), "Enter")
  expect([store.getState().space, shows("space-search")]).toEqual([RELEASE, false])
})

test("what no space matches says so, and leaves what else to do", async () => {
  await openSwitcher()
  await type(testId("space-search"), "shop")
  expect([listed(), document.querySelector('[role="listbox"]')!.textContent!.startsWith(NO_MATCHES)]).toEqual([ACTIONS, true])
})

test("the arrow keys go over every line and stop at both ends", async () => {
  const { store } = await openSwitcher({ picked: CANARY })
  const search = testId("space-search")
  const walk = async (key: string, times: number) => {
    const seen = []
    for (let step = 0; step < times; step++) {
      await press(search, key)
      seen.push(active())
    }
    return seen
  }
  expect(await walk("ArrowDown", 4)).toEqual(["Client", MANAGE_SPACES, NEW, NEW])
  expect((await walk("ArrowUp", 8)).slice(-2)).toEqual([EVERY_SPACE, EVERY_SPACE])
  await press(search, "Enter")
  expect(store.getState().space).toBeNull()
})

test.each<[string, string, SpaceId | null, string]>([
  ["an open chat stays", CHAT, CLIENT, CHAT],
  ["the overview stays", OVERVIEW, CLIENT, OVERVIEW],
  ["a page follows, and closes the dialog of the space it leaves", addressOf("limits", RELEASE, { edit: "tools" }), CLIENT, addressOf("limits", CLIENT)],
  ["a page of every space follows to one", "/hub/secrets", CLIENT, addressOf("secrets", CLIENT)],
  ["a page of one space follows to all of them", addressOf("computers", RELEASE), null, "/hub/computers"],
  ["the open list and the docs beside the page stay", `${addressOf("agents", RELEASE)}?view=topics&panel=docs&doc=spaces`, CLIENT, `${addressOf("agents", CLIENT)}?view=topics&panel=docs&doc=spaces`],
  ["the page of a note is left for its list", "/hub/memory/notes/notes/today", CLIENT, addressOf("memory", CLIENT)],
  ["the page of a computer is left for its list, also for every space", "/hub/computers/self/builder", null, "/hub/computers"],
])("when a space is picked, %s", async (_, at, space, address) => {
  const { store, router } = await openSwitcher({ at, picked: RELEASE })
  await click(choice(space))
  const { pathname, search } = router.state.location
  expect([store.getState().space, pathname, search]).toEqual([space, address.split("?")[0]!, Object.fromEntries(new URLSearchParams(address.split("?")[1]))])
})

test("an open chat stays in front with its address when its project is not in the picked space", async () => {
  const { store, router } = await mount(spacesHub(), <SidebarProvider><SpaceSwitcher look="sidebar" /><CenterArea /></SidebarProvider>, { at: CHAT })
  const chat = chatTab(SESSION, SELF_NODE)
  await act(async () => {
    store.getState().hearProjects(SELF_NODE, [PROJECT])
    store.getState().pickProject(projectGroup(PROJECT))
    store.getState().openCenterTab(chat, { focus: true })
  })
  await click(testId("space-switcher"))
  await click(choice(CLIENT))
  const { center, group, space } = store.getState()
  expect([group, space, activeTab(center), router.latestLocation.pathname]).toEqual([null, CLIENT, tabId(chat), CHAT])
})

test("the list, which counts the sessions of each space, is there only while it is open", async () => {
  const { store } = await openSwitcher()
  await act(async () => store.setState({ statuses: { asks: testStatus("asks", { blocked: "question" }, CANARY) } }))
  const waits = activityLabel({ pill: "input", count: 1, subagents: 0, shells: 0 })
  expect(testIds("space-choice").filter(({ textContent }) => textContent!.includes(waits)).map(({ dataset }) => dataset.space!)).toEqual([CAUDRA, RELEASE, CANARY])
  await click(testId("space-switcher"))
  expect(options().length).toBe(0)
})

test("a new space opens its limits, and the overview is one line away", async () => {
  const hub = spacesHub({ write: saves(NEW_SPACE) })
  const { router } = await openSwitcher({ hub })
  await click(testId("switcher-new-space"))
  await type(testId("space-name"), "Shop")
  await pause()
  hub.view = { ...TEST_SPACES, revision: 13, spaces: [...TEST_SPACES.spaces, testSpace(NEW_SPACE, "Shop")] }
  await click(saveButton())
  expect([router.state.location.pathname, shows("space-new")]).toEqual([addressOf("limits", NEW_SPACE), false])

  await click(testId("space-switcher"))
  await click(testId("manage-spaces"))
  expect(router.state.location.pathname).toBe(OVERVIEW)
})

test("a machine that a hub manages offers no new space", async () => {
  await openSwitcher({ hub: spacesHub({ view: { ...TEST_SPACES, managed_by: "Home hub" } }) })
  expect(listed()).toEqual([...SPACES_LISTED, MANAGE_SPACES])
})

test("while the spaces are not read, a picked space can be left, and nothing shows while none is picked", async () => {
  const { store } = await openSwitcher({ picked: RELEASE })
  await act(async () => store.setState({ spaces: null }))
  expect([testId("space-switcher")!.textContent, listed()]).toEqual([PICKED_SPACE, [EVERY_SPACE, MANAGE_SPACES]])
  await click(choice(null))
  expect([store.getState().space, shows("space-switcher")]).toEqual([null, false])
})

test("while there is only General there is nothing to switch", async () => {
  await mount(spacesHub({ view: ONLY_GENERAL }), <SidebarProvider><SpaceSwitcher look="sidebar" /></SidebarProvider>)
  expect(shows("space-switcher")).toBe(false)
})
