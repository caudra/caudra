import { act } from "react"
import { afterEach, expect, test } from "bun:test"

import { OVERVIEW, pageAddress, pageNamed, SPACE_PAGES } from "#web/spaces/space-pages"
import { buttonNamed, changeElsewhere, click, flush, openPage, pause, pickFromMenu, saveButton, shows, testId, toastsSaid, unmount } from "#web/test/spaces"
import { projectGroup, type Project } from "@/projects/api"
import { ALL_SPACES, GENERAL, SPACES_PATH, type SpaceId } from "@/spaces/api"
import { BACK_TO_SPACES, DELETE, deletedSpace, NEW_SPACE_INSIDE, READING_SPACES, SPACE_GONE, SPACES_FAILED, TRY_AGAIN } from "@/spaces/text"
import { CANARY, CAUDRA, CLIENT, NEW_SPACE, ONLY_GENERAL, RELEASE, saves, spacesHub, TEST_SPACES, unknownSpace, WITHOUT_CLIENT, type SpacesHub } from "@/test/spaces"

const LIMITS = pageNamed("limits")
const ACTIVITY = pageNamed("activity")
const MEMORY = pageNamed("memory")
const limitsOf = (space: string) => pageAddress(LIMITS, space)
const memoryOf = (space: string | null) => pageAddress(MEMORY, space)
const said = () => testId("space-page-scroller")?.textContent
const inPage = () => testId("space-page-scroller")!.contains(document.activeElement)

afterEach(unmount)

test.each(SPACE_PAGES.map(({ id }) => id))("the %s page of a space that does not exist says so and shows nothing of the others", async (id) => {
  const { router } = await openPage(spacesHub(), pageAddress(pageNamed(id), NEW_SPACE))
  expect(said()).toBe(`${pageNamed(id).label}${SPACE_GONE}${BACK_TO_SPACES}`)
  await click(testId("space-gone")!.querySelector("a"))
  await act(() => router.load())
  expect([router.state.location.pathname, shows("space-tree")]).toEqual(["/spaces", true])
})

test("a space deleted elsewhere says so where its page was, which takes the focus, and only the user leaves it", async () => {
  const hub = spacesHub()
  const { router, store } = await openPage(hub, `${limitsOf(CLIENT)}?edit=tools`)
  expect(store.getState().space).toBe(CLIENT)
  await changeElsewhere(hub, store, WITHOUT_CLIENT)
  expect([testId("space-gone")?.textContent, shows("space-limit"), shows("space-limits")]).toEqual([`${SPACE_GONE}${BACK_TO_SPACES}`, false, false])
  expect([router.state.location.pathname, inPage(), store.getState().space]).toEqual([limitsOf(CLIENT), true, null])

  await changeElsewhere(hub, store, { ...TEST_SPACES, revision: 14 })
  expect([shows("space-gone"), testId("limits-page")?.dataset.space, store.getState().space]).toEqual([false, CLIENT, CLIENT])
})

test("a dialog whose space is gone goes with it, and only the page says so", async () => {
  const toasts = toastsSaid()
  const hub = spacesHub({ write: () => unknownSpace(CLIENT) })
  const { store } = await openPage(hub, `${limitsOf(CLIENT)}?edit=skills`)
  expect(shows("space-limit")).toBe(true)
  await changeElsewhere(hub, store, WITHOUT_CLIENT)
  expect([shows("space-gone"), shows("space-limit"), toasts()]).toEqual([true, false, []])
})

test("a space that was not read yet shows once it is, and is said to be gone only when it is not there then", async () => {
  const hub = spacesHub({ view: WITHOUT_CLIENT })
  const { router } = await openPage(hub, limitsOf(RELEASE))
  const open = async (space: string) => {
    await act(() => router.navigate({ to: limitsOf(space) }))
    await flush()
  }
  hub.view = { ...TEST_SPACES, revision: 14 }
  await open(CLIENT)
  expect(testId("limits-page")?.dataset.space).toBe(CLIENT)

  hub.down = [SPACES_PATH]
  await open(NEW_SPACE)
  expect([testId("spaces-failed")?.textContent, shows("space-gone")]).toEqual([SPACES_FAILED, false])
  hub.down = []
  await click(buttonNamed(TRY_AGAIN))
  expect([shows("spaces-failed"), shows("space-gone")]).toEqual([false, true])
})

test.each([
  ["memory of a space shows nothing of every space", MEMORY, RELEASE],
  ["limits of every space say so", LIMITS, null],
  ["activity of every space says so", ACTIVITY, null],
])("while the spaces are read, the %s", async (_, page, space) => {
  const hub = spacesHub()
  const { fetch } = hub
  const answer = Promise.withResolvers<void>()
  let slow = false
  hub.fetch = async (path, init) => {
    if (slow && path === SPACES_PATH) await answer.promise
    return fetch(path, init)
  }
  const { store } = await openPage(hub, pageAddress(page, space))
  slow = true
  await act(async () => store.setState({ spaces: null }))
  await flush()
  expect(said()).toBe(`${page.label}${READING_SPACES}`)
  await act(async () => answer.resolve())
  await flush()
  expect(said()).not.toContain(READING_SPACES)
})

test.each([
  [limitsOf(ALL_SPACES), "limits-page"],
  [pageAddress(ACTIVITY, null), "activity-page"],
  [OVERVIEW, "space-tree"],
])("%s says that the spaces could not be read, and shows them after another try", async (address, content) => {
  const hub = spacesHub({ down: [SPACES_PATH] })
  await openPage(hub, address)
  expect([testId("spaces-failed")?.textContent, shows(content)]).toEqual([SPACES_FAILED, false])
  hub.down = []
  await click(buttonNamed(TRY_AGAIN))
  expect([shows("spaces-failed"), shows(content)]).toEqual([false, true])
})

test("a page that lists things picks the space of its address, and so do Back and Forward", async () => {
  const { router, store } = await openPage(spacesHub(), memoryOf(RELEASE))
  const go = async (move: () => void) => {
    await act(async () => {
      move()
      await router.load()
    })
    await flush()
    return store.getState().space
  }
  const picked = [store.getState().space]
  for (const to of [memoryOf(CAUDRA), memoryOf(null), limitsOf(CLIENT), "/hub/memory/notes", "/spaces"]) picked.push(await go(() => void router.navigate({ to })))
  expect(picked).toEqual([RELEASE, CAUDRA, null, CLIENT, CLIENT, CLIENT])
  expect(await go(() => router.history.go(-4))).toBe(CAUDRA)
  expect(await go(() => router.history.forward())).toBeNull()
})

test.each([
  [NEW_SPACE_INSIDE, "space-new"],
  [DELETE, "space-delete"],
])("Back to the page of another space leaves the dialog of %s behind", async (action, dialog) => {
  const { router } = await openPage(spacesHub(), limitsOf(CLIENT))
  await act(() => router.navigate({ to: limitsOf(RELEASE) }))
  await flush()
  await pickFromMenu(testId("space-more"), action)
  expect(shows(dialog)).toBe(true)
  await act(async () => {
    router.history.back()
    await router.load()
  })
  await flush()
  expect([testId("limits-page")?.dataset.space, shows(dialog)]).toEqual([CLIENT, false])
})

test.each<[string, SpaceId, string, SpaceId | null]>([
  ["a project outside the picked space lets go of it, and the page shows every space", CLIENT, memoryOf(null), null],
  ["a project in the picked space leaves the page and the space as they are", CANARY, memoryOf(RELEASE), RELEASE],
])("%s", async (_, home, address, picked) => {
  const { router, store } = await openPage(spacesHub(), memoryOf(RELEASE))
  const project: Project = { id: "site", root: "/work/site", name: "Site", worktrees: null, sessions: [], spaces: [home] }
  await act(async () => {
    store.setState({ projectTree: [project] })
    store.getState().pickProject(projectGroup(project))
    await router.load()
  })
  await flush()
  expect([router.state.location.pathname, store.getState().space, store.getState().group]).toEqual([address, picked, projectGroup(project)])
})

test("while there is only General no space is picked", async () => {
  const { store } = await openPage(spacesHub({ view: ONLY_GENERAL }), memoryOf(GENERAL))
  expect([store.getState().space, shows("space-gone")]).toEqual([null, false])
})

test("the page of a space that the user deletes gives way to that of the space which takes its things", async () => {
  const toasts = toastsSaid()
  const hub: SpacesHub = spacesHub({
    write: (sent) => {
      if (!sent.preview) hub.view = { ...TEST_SPACES, revision: 13, spaces: TEST_SPACES.spaces.filter(({ id }) => id !== CANARY) }
      return saves(null)(sent)
    },
  })
  const { router, store } = await openPage(hub, limitsOf(CANARY))
  await pickFromMenu(testId("space-more"), DELETE)
  await pause()
  await click(saveButton())
  expect([router.state.location.pathname, store.getState().space, router.history.length]).toEqual([limitsOf(RELEASE), RELEASE, 1])
  expect([shows("space-delete"), shows("space-gone"), toasts()]).toEqual([false, false, [[deletedSpace("Canary"), false]]])
})
