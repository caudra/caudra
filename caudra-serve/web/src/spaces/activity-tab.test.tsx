import { act } from "react"
import { afterEach, expect, test } from "bun:test"

import { buttonNamed, changeElsewhere, click, flush, openSpaces, openTab, pause, saveButton, shows, testId, testIds, toastsSaid, unmount } from "#web/test/spaces"
import { ALL_SPACES, SPACE_HISTORY_PATH, type SpaceChange } from "@/spaces/api"
import { andMore, CHANGE_FAILED, CHANGES_FAILED, TRY_AGAIN, UNDID } from "@/spaces/text"
import { refused, RELEASE, SAVED_CHANGE, saves, spacesHub, TEST_SPACES, withSpace, type SpacesHub } from "@/test/spaces"

const CONFLICT = 409
const MINUTE_MS = 60_000
const CHANGED_AGAIN = "Caudra/Release changed again after that, so this can no longer be undone."
const OF_RELEASE = `${SPACE_HISTORY_PATH}?space=${RELEASE}`

const entry = (change: number, extra: Partial<SpaceChange> = {}): SpaceChange => ({ change, at_ms: 0, actor: "cli", lines: [`change ${change}`], undo: true, ...extra })
const shown = () => testIds("space-change").map(({ dataset }) => Number(dataset.change))
const lastRead = (hub: SpacesHub) => hub.read.findLast((path) => path.startsWith(SPACE_HISTORY_PATH))
const undoOf = (change: number) => testId("space-change-undo", document.querySelector(`[data-testid="space-change"][data-change="${change}"]`)!)

afterEach(unmount)

test("a change is undone after a look at what that does, unless it has no way back", async () => {
  const said = toastsSaid()
  const hub = spacesHub({ history: { changes: [entry(9), entry(8, { undo: false })], more: false }, write: saves(null) })
  await openSpaces(hub, { space: RELEASE, tab: "activity" })
  expect([9, 8].map((change) => undoOf(change) !== null)).toEqual([true, false])
  expect(document.getElementById(undoOf(9)!.getAttribute("aria-describedby")!)?.textContent).toBe("change 9")

  await click(undoOf(9))
  await pause()
  expect(testId("space-undo-lines")?.textContent).toBe("change 9")
  await click(saveButton())
  expect(hub.sent.map(({ path, preview }) => [path, preview])).toEqual([[`${SPACE_HISTORY_PATH}/9/undo`, true], [`${SPACE_HISTORY_PATH}/9/undo`, false]])
  expect([said(), shows("space-undo")]).toEqual([[[UNDID, true]], false])
})

test("an undo that the server refuses says why and cannot be saved", async () => {
  await openSpaces(spacesHub({ write: () => refused(CONFLICT, { error: CHANGED_AGAIN, kind: "undo_refused" }) }), { space: RELEASE, tab: "activity", undo: 9 })
  await pause()
  expect(testId("space-edit-failed")?.textContent).toBe(CHANGED_AGAIN)
  expect(saveButton().disabled).toBe(true)
})

test("a change that does not load cannot be undone unseen", async () => {
  const hub = spacesHub({ history: { changes: [entry(9)], more: false }, down: [SPACE_HISTORY_PATH] })
  await openSpaces(hub, { undo: 9 })
  await pause()
  expect([testId("space-undo-failed")?.textContent, hub.sent.length, saveButton().disabled]).toEqual([CHANGE_FAILED, 0, true])
  hub.down = []
  await click(buttonNamed(TRY_AGAIN))
  await pause()
  expect([testId("space-undo-lines")?.textContent, saveButton().disabled]).toEqual(["change 9", false])
})

test("older changes follow the ones shown, and stay when a new one comes", async () => {
  const hub = spacesHub({ history: { changes: [entry(9), entry(8)], more: true } })
  const { store } = await openSpaces(hub, { space: RELEASE, tab: "activity" })
  hub.history = { changes: [entry(7), entry(6)], more: false }
  await click(testId("space-changes-older"))
  expect(lastRead(hub)).toBe(`${OF_RELEASE}&before=8`)
  expect([shown(), shows("space-changes-older")]).toEqual([[9, 8, 7, 6], false])

  hub.history = { changes: [entry(SAVED_CHANGE), entry(9)], more: true }
  await changeElsewhere(hub, store, withSpace(TEST_SPACES, RELEASE, { paused: true }))
  expect(lastRead(hub)).toBe(OF_RELEASE)
  expect([shown(), shows("space-changes-older")]).toEqual([[SAVED_CHANGE, 9, 8, 7, 6], false])

  hub.history = { changes: [entry(99), entry(98)], more: true }
  await changeElsewhere(hub, store, withSpace(hub.view, RELEASE, { paused: false }))
  expect(shown()).toEqual([99, 98])
})

test("older changes that arrive once the list began anew are left out", async () => {
  const older = Promise.withResolvers<Response>()
  const hub = spacesHub({ history: { changes: [entry(9), entry(8)], more: true } })
  const { fetch } = hub
  hub.fetch = (path, init) => (path.endsWith("before=8") ? older.promise : fetch(path, init))
  const { store } = await openSpaces(hub, { space: RELEASE, tab: "activity" })
  await click(testId("space-changes-older"))
  hub.history = { changes: [entry(99), entry(98)], more: true }
  await changeElsewhere(hub, store, withSpace(TEST_SPACES, RELEASE, { paused: true }))
  await act(async () => older.resolve(Response.json({ changes: [entry(7)], more: false })))
  await flush()
  expect([shown(), shows("space-changes-older")]).toEqual([[99, 98], true])
})

test("All spaces shows the changes of every space, and a long one in part", async () => {
  const lines = Array.from({ length: 14 }, (_, index) => `line ${index}`)
  const hub = spacesHub({ history: { changes: [entry(9, { lines, actor: "web:Living room laptop" })], more: false } })
  await openSpaces(hub, { space: ALL_SPACES, tab: "activity" })
  expect(lastRead(hub)).toBe(SPACE_HISTORY_PATH)
  const [change] = testIds("space-change")
  expect([...change!.querySelectorAll("li")].map(({ textContent }) => textContent)).toEqual([...lines.slice(0, 10), andMore(4)])
  expect(change!.textContent).toContain("Living room laptop, ")
})

test("a change made since the page last read the time was made now", async () => {
  await openSpaces(spacesHub({ history: { changes: [entry(9, { at_ms: Date.now() + MINUTE_MS })], more: false } }), { space: RELEASE, tab: "activity" })
  expect(testId("space-change")?.querySelector("time")?.textContent).toBe("now")
})

test("changes that do not load say so and are read again when asked", async () => {
  const hub = spacesHub({ history: { changes: [entry(9)], more: false }, down: [SPACE_HISTORY_PATH] })
  await openSpaces(hub, { space: RELEASE, tab: "activity" })
  expect(testId("space-changes-failed")?.textContent).toBe(CHANGES_FAILED)
  hub.down = []
  await click(buttonNamed(TRY_AGAIN))
  expect([shows("space-changes-failed"), shown()]).toEqual([false, [9]])
})

test.each(["space-changes-older", "space-tab-activity"])("the focus stays at %s, or goes to the tab when that is gone", async (focused) => {
  const hub = spacesHub({ history: { changes: [entry(9)], more: true } })
  await openSpaces(hub, { space: RELEASE, tab: "activity" })
  hub.history = { changes: [entry(8)], more: false }
  for (const id of ["space-changes-older", focused]) act(() => testId(id)!.focus())
  await click(testId("space-changes-older"))
  expect([shows("space-changes-older"), document.activeElement === (testId(focused) ?? openTab())]).toEqual([false, true])
})
