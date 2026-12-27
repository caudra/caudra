import { act } from "react"
import { afterEach, expect, test } from "bun:test"

import { buttonNamed, changeElsewhere, choose, click, flush, offeredBy, openSpaces, pause, pickFromMenu, press, saveButton, shows, testId, toastsSaid, type, unmount } from "#web/test/spaces"
import { SPACES_PATH, type SpaceView, type Written } from "@/spaces/api"
import {
  affectedText,
  CANCEL,
  DELETE,
  DELETE_DETAIL,
  deletedSpace,
  deleteTitle,
  LINKED_SESSIONS,
  MOVE_SPACE,
  movedSpace,
  PAUSE_DETAIL,
  pausedByText,
  pausedSpace,
  pauseTitle,
  RENAME,
  renamedSpace,
  resumedSpace,
  resumeNamed,
  WHO_THIS_AFFECTS,
} from "@/spaces/text"
import { CANARY, CAUDRA, CLIENT, NEW_SPACE, refused, RELEASE, saves, spacesHub, TEST_SPACES, testMachine, testSpace, UNPROCESSABLE, withSpace, written } from "@/test/spaces"

const NAME_TAKEN = "Caudra already holds a space named Canary."
const BUILD = { session: "s1", name: "Fix the build", space: RELEASE, stops: true, loses: [] }

afterEach(unmount)

const pick = (action: string) => pickFromMenu(testId("space-more"), action)

test("a pause says who stops before it is saved, and resuming asks nothing", async () => {
  const said = toastsSaid()
  const hub = spacesHub({ write: () => written({ affected: [BUILD] }) })
  await openSpaces(hub, { space: RELEASE })
  await click(testId("space-pause-start"))
  await pause()
  expect(testId("space-pause")?.textContent).toContain(PAUSE_DETAIL)
  expect(testId("space-review-affected")?.textContent).toBe(affectedText(BUILD, "Caudra/Release"))

  hub.write = saves(RELEASE)
  hub.view = withSpace(TEST_SPACES, RELEASE, { paused: true })
  await click(saveButton())
  expect(hub.sent.at(-1)).toEqual({ method: "PATCH", path: `${SPACES_PATH}/${RELEASE}`, revision: '"12"', preview: false, body: { paused: true } })
  expect([shows("space-pause"), shows("space-pause-start")]).toEqual([false, false])
  expect(said()).toEqual([[pausedSpace("Release"), true]])

  await click(testId("space-resume"))
  expect(hub.sent.at(-1)).toEqual({ method: "PATCH", path: `${SPACES_PATH}/${RELEASE}`, revision: '"13"', preview: false, body: { paused: false } })
  expect(said()).toEqual([[pausedSpace("Release"), true], [resumedSpace("Release"), true]])
})

test("a pause says that linked machines follow it also when nobody here stops, and a new name says nothing of them", async () => {
  await openSpaces(spacesHub(), { space: RELEASE }, [testMachine(["yolo"])])
  await click(testId("space-pause-start"))
  await pause()
  expect(testId("space-review")?.textContent).toBe(`${WHO_THIS_AFFECTS}${LINKED_SESSIONS}`)
  await click(buttonNamed(CANCEL))

  await pick(RENAME)
  await type(testId("space-name"), "Nightly")
  await pause()
  expect([saveButton().disabled, testId("space-review")?.textContent]).toEqual([false, ""])
})

test("Escape closes a dialog, but not while it saves", async () => {
  const save = Promise.withResolvers<Written>()
  await openSpaces(spacesHub({ write: ({ preview }) => (preview ? written() : save.promise) }), { space: RELEASE })
  for (const saving of [false, true]) {
    await click(testId("space-pause-start"))
    await pause()
    if (saving) await click(saveButton())
    await press(testId("space-pause"), "Escape")
    expect(shows("space-pause")).toBe(saving)
  }
})

test("a second click on Resume asks for nothing while the first is saved", async () => {
  const save = Promise.withResolvers<Written>()
  const hub = spacesHub({ view: withSpace(TEST_SPACES, RELEASE, { paused: true }), write: () => save.promise })
  await openSpaces(hub, { space: RELEASE })
  await click(testId("space-resume"))
  await click(testId("space-resume"))
  expect(hub.sent).toHaveLength(1)
})

test("a space inside a paused one names it, and its button resumes that one", async () => {
  const hub = spacesHub({ view: withSpace(TEST_SPACES, CAUDRA, { paused: true }) })
  await openSpaces(hub, { space: CANARY })
  expect(testId("space-paused", testId("space-details")!)?.textContent).toBe(pausedByText("Caudra"))
  expect(testId("space-resume")?.textContent).toBe(resumeNamed("Caudra"))
  await click(testId("space-resume"))
  expect(hub.sent.map(({ path, body }) => [path, body])).toEqual([[`${SPACES_PATH}/${CAUDRA}`, { paused: false }]])
})

test("a space that is paused itself and from outside stays paused once it is resumed, and the toast says so", async () => {
  const said = toastsSaid()
  const paused = withSpace(withSpace(TEST_SPACES, CAUDRA, { paused: true }), CANARY, { paused: true })
  await openSpaces(spacesHub({ view: paused, write: saves(CANARY) }), { space: CANARY })
  await click(testId("space-resume"))
  expect(said()).toEqual([[resumedSpace("Canary", "Caudra"), true]])
})

test("only another name is previewed, and one that is taken is told at its field", async () => {
  const said = toastsSaid()
  const hub = spacesHub()
  await openSpaces(hub, { space: RELEASE })
  await pick(RENAME)
  await type(testId("space-name"), "Release ")
  await pause()
  expect([hub.sent.length, saveButton().disabled]).toEqual([0, true])

  hub.write = () => refused(UNPROCESSABLE, { error: NAME_TAKEN, kind: "invalid", field: "name" })
  await type(testId("space-name"), "Canary")
  await pause()
  expect(document.getElementById(testId("space-name")!.getAttribute("aria-describedby")!)?.textContent).toBe(NAME_TAKEN)
  expect(shows("space-edit-failed")).toBe(false)

  hub.write = saves(RELEASE)
  await type(testId("space-name"), " Nightly ")
  await pause()
  await click(saveButton())
  expect(hub.sent.at(-1)).toMatchObject({ preview: false, body: { name: "Nightly" } })
  expect(said()).toEqual([[renamedSpace("Release", "Nightly"), true]])
})

test.each<[string, Partial<SpaceView>]>([
  [RENAME, { name: "Nightly" }],
  [MOVE_SPACE, { parent: CLIENT }],
])("the dialog behind %j says when what it changes was changed elsewhere, and nothing of other changes", async (action, same) => {
  const hub = spacesHub()
  const { store } = await openSpaces(hub, { space: RELEASE })
  await pick(action)
  const saysSo = async (change: Partial<SpaceView>) => {
    await changeElsewhere(hub, store, withSpace(hub.view, RELEASE, change))
    return shows("space-changed")
  }
  expect([await saysSo({ paused: true }), await saysSo(same)]).toEqual([false, true])
})

test("a space moves neither into itself nor to where it is", async () => {
  const said = toastsSaid()
  const hub = spacesHub({ write: saves(RELEASE) })
  await openSpaces(hub, { space: RELEASE })
  await pick(MOVE_SPACE)
  expect(await offeredBy(testId("space-move-into"))).toEqual(["All spaces", "General", "Client"])
  await choose(testId("space-move-into"), "Client")
  await pause()
  await click(saveButton())
  expect(hub.sent.at(-1)).toMatchObject({ method: "PATCH", path: `${SPACES_PATH}/${RELEASE}`, preview: false, body: { parent: CLIENT } })
  expect(said()).toEqual([[movedSpace("Release", "Client"), true]])
})

test.each([
  [RELEASE, "Caudra", ["General", "Caudra", "Client"]],
  [CLIENT, "General", ["General", "Caudra", "Caudra/Release", "Caudra/Release/Canary"]],
])("deleting %s proposes %s for everything in it, out of %j", async (space, into, heirs) => {
  await openSpaces(spacesHub(), { space })
  await pick(DELETE)
  expect(testId("space-delete-into")?.textContent).toBe(into)
  expect(await offeredBy(testId("space-delete-into"))).toEqual(heirs)
})

test("the dialog that pauses a space goes by the name that it has now, and says that it changed", async () => {
  const hub = spacesHub()
  const { store } = await openSpaces(hub, { space: RELEASE })
  await click(testId("space-pause-start"))
  await changeElsewhere(hub, store, withSpace(TEST_SPACES, RELEASE, { name: "Launch", path: "Caudra/Launch" }))
  expect([testId("space-pause")?.querySelector("h2")?.textContent, shows("space-changed")]).toEqual([pauseTitle("Launch"), true])
})

test("the dialog that deletes a space goes by the name that has now, and says that it changed", async () => {
  const hub = spacesHub()
  const { store } = await openSpaces(hub, { space: RELEASE })
  await pick(DELETE)
  const renamed = withSpace(TEST_SPACES, RELEASE, { name: "Launch", path: "Caudra/Launch" })
  await changeElsewhere(hub, store, { ...renamed, spaces: [...renamed.spaces, testSpace(NEW_SPACE, "Release", { parent: CAUDRA, path: "Caudra/Release", depth: 2 })] })
  expect([testId("space-delete")?.querySelector("h2")?.textContent, shows("space-changed")]).toEqual([deleteTitle("Launch"), true])
})

test("a deleted space says first that nothing brings it back, and the page shows where everything went", async () => {
  const said = toastsSaid()
  const save = Promise.withResolvers<Written>()
  const hub = spacesHub({ write: ({ preview }) => (preview ? written() : save.promise) })
  const { router, store } = await openSpaces(hub, { space: RELEASE, tab: "activity" })
  await pick(DELETE)
  expect(testId("space-delete")?.textContent).toContain(DELETE_DETAIL)
  await choose(testId("space-delete-into"), "Client")
  await pause()
  await click(saveButton())
  await changeElsewhere(hub, store, { ...TEST_SPACES, revision: 13, spaces: TEST_SPACES.spaces.filter(({ id }) => id !== RELEASE && id !== CANARY) })
  expect(["space-gone", "space-delete"].map((id) => shows(id))).toEqual([false, true])
  await act(async () => save.resolve(written({ revision: 13, change: 40, space: CLIENT })))
  await flush()
  expect(hub.sent.at(-1)).toEqual({ method: "DELETE", path: `${SPACES_PATH}/${RELEASE}?into=${CLIENT}`, revision: '"12"', preview: false, body: undefined })
  expect([router.state.location.search, shows("space-delete")]).toEqual([{ space: CLIENT, tab: "activity" }, false])
  expect(said()).toEqual([[deletedSpace("Release"), false]])
})
