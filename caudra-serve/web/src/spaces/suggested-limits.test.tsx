import { act } from "react"
import { afterEach, expect, test } from "bun:test"

import { ActivityPage } from "#web/spaces/activity-page"
import { LimitsPage } from "#web/spaces/limits-page"
import { buttonNamed, changeElsewhere, click, flush, mount, pause, saveButton, shows, testId, testIds, toastsSaid, type, unmount } from "#web/test/spaces"
import { SPACE_ITEMS_PATH, SPACES_PATH, type SpaceActivity, type SpaceChoices, type SpacesView } from "@/spaces/api"
import { CANCEL, INSIDE_COMPUTERS, LIMITS_ONLY_TOOLS, limitsSaved, SHELL_GETS_AROUND, SPACE_CHANGED, suggestedTools } from "@/spaces/text"
import { activityPath, CLIENT, NOTHING_DONE, RELEASE, saves, spacesHub, TEST_SPACES, testItem, withSpace, type SpacesHub } from "@/test/spaces"

const TOOLS = ["file_read", "memory", "shell"]
const OFFERED: SpaceActivity = { ...NOTHING_DONE, offer: { tools: TOOLS } }
const WITH_EFFORT = { ...withSpace(TEST_SPACES, CLIENT, { limits: { effort: "low" } }), revision: TEST_SPACES.revision }
const OTHER_CHANGE = withSpace(TEST_SPACES, RELEASE, { paused: true })
const TOOLS_CHANGED = withSpace(TEST_SPACES, CLIENT, { limits: { tools: { except: ["shell"] } } })
const CHOICES: SpaceChoices = { tools: [{ group: "", names: ["code", "file_read", "memory"] }, { group: "browser", names: ["browser:open"] }, { group: "Shell", names: ["shell"] }], efforts: [], computers_only: null }

const options = () => testIds("set-filter-option")
const nameBox = (name: string) => options().find((row) => row.dataset.id === name) ?? null
const listed = () => options().map(({ dataset }) => dataset.id)
const chosen = () => options().filter((box) => box.getAttribute("aria-selected") === "true").map(({ dataset }) => dataset.id)
const notes = () => [...testId("space-offer-notes")!.children].map(({ textContent }) => textContent)

afterEach(unmount)

async function activity(hub: SpacesHub) {
  const page = await mount(hub, <ActivityPage />, { at: `/spaces/${CLIENT}/activity` })
  await act(async () => page.store.getState().refreshSpaceItems())
  return page
}

/** Opens the limits that `hub` offers for Client. */
async function review(hub: SpacesHub) {
  const page = await activity(hub)
  await click(testId("space-offer-review"))
  return page
}

/** Presses Enter where the focus is. As in a browser, that presses a button, and in a field the one that saves the form,
 * unless the page takes the key. */
async function enter() {
  const focused = document.activeElement as HTMLElement
  const pressed = focused instanceof HTMLInputElement ? saveButton() : focused
  await act(async () => { if (focused.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }))) pressed.click() })
  await flush()
}

test.each([
  ["twice within a quarter of a second", 2, 250],
  ["without letting go", 40, 33],
])("Enter pressed %s opens the limits of an offer and saves nothing", async (_, times, apart) => {
  const hub = spacesHub({ activity: OFFERED, write: saves(CLIENT) })
  await activity(hub)
  act(() => testId("space-offer-review")!.focus())
  for (let time = 0; time < times; time++) {
    await enter()
    await pause(apart)
  }
  expect([document.activeElement === testId("set-form-only"), saveButton().disabled]).toEqual([true, false])
  expect(hub.sent.map(({ preview }) => preview)).toEqual([true])
})

test.each([
  ["the tools alone", false, {}],
  ["the tools and the mode new sessions start in", true, { default_mode: "yolo" }],
])("the offer saves %s as one change beside the other limits, and nothing before Save is pressed", async (_, stopAsking, mode) => {
  const said = toastsSaid()
  const hub = spacesHub({ view: WITH_EFFORT, activity: OFFERED, write: saves(CLIENT) })
  await review(hub)
  const change = { method: "PATCH", path: `${SPACES_PATH}/${CLIENT}`, revision: '"12"', body: { limits: { effort: "low", tools: { only: TOOLS } } } }
  expect(hub.sent).toEqual([{ ...change, preview: true }])
  if (stopAsking) await click(testId("space-stop-asking"))
  await pause()
  await click(saveButton())
  expect(hub.sent.filter(({ preview }) => !preview)).toEqual([{ ...change, preview: false, body: { ...change.body, ...mode } }])
  expect([said(), shows("space-limit")]).toEqual([[[limitsSaved("Client"), true]], false])
})

test("the offered tools come first in the list, also once they are unchecked", async () => {
  await review(spacesHub({ activity: OFFERED, choices: CHOICES }))
  expect([listed(), chosen()]).toEqual([[...TOOLS, "code", "browser:open"], TOOLS])
  await click(nameBox("file_read"))
  expect([listed(), chosen()]).toEqual([[...TOOLS, "code", "browser:open"], ["memory", "shell"]])
})

test.each([
  ["unset", undefined],
  ["except", { limits: { tools: { except: TOOLS } } }],
])("with the choice %s an offer says nothing of its list, and sends no mode", async (form, body) => {
  const hub = spacesHub({ activity: OFFERED })
  await review(hub)
  await click(testId("space-stop-asking"))
  await pause()
  hub.sent.length = 0
  await click(testId(`set-form-${form}`))
  await pause()
  expect(["space-offer-notes", "space-offer-shell", "space-stop-asking"].map((id) => shows(id))).toEqual([false, false, false])
  expect([hub.sent.map((sent) => sent.body), saveButton().disabled]).toEqual(body ? [[body], false] : [[], true])
})

test("a name that is typed and not added yet leaves the notes of the offer where they are", async () => {
  await review(spacesHub({ activity: OFFERED, choices: CHOICES }))
  await type(testId("set-filter"), "webfetch")
  expect([saveButton().disabled, testId("set-filter-said")?.textContent, notes()]).toEqual([true, "Nothing here is called webfetch yet. You can still add it.", [suggestedTools(TOOLS.length), LIMITS_ONLY_TOOLS]])
})

test("the offer says how many tools it holds and what it leaves alone, and warns of the shell while that is in it", async () => {
  await review(spacesHub({ activity: OFFERED }))
  expect([notes(), testId("space-offer-shell")?.textContent]).toEqual([[suggestedTools(TOOLS.length), LIMITS_ONLY_TOOLS], SHELL_GETS_AROUND])
  await click(nameBox("shell"))
  expect([chosen(), notes()[0], shows("space-offer-shell")]).toEqual([["file_read", "memory"], suggestedTools(TOOLS.length), false])
})

test.each<[string, Partial<SpacesHub>]>([
  ["holds a computer", { items: { revision: 12, items: [testItem("computer", "c", "build-box", { home: CLIENT })] } }],
  ["could not be read", { down: [SPACE_ITEMS_PATH] }],
])("the offer of a space that %s says that sessions inside computers follow the same limits", async (_, start) => {
  await review(spacesHub({ activity: OFFERED, ...start }))
  expect(notes()).toContain(INSIDE_COMPUTERS)
})

test.each<[string, SpacesView, boolean]>([
  ["another space changed", OTHER_CHANGE, true],
  ["the space got tools of its own", TOOLS_CHANGED, false],
  ["a hub took over", { ...OTHER_CHANGE, managed_by: "Home hub" }, false],
])("whether an offer still stands when %s and the next one cannot be read", async (_, view, offered) => {
  const hub = spacesHub({ activity: OFFERED })
  const { store } = await activity(hub)
  hub.down = [activityPath(CLIENT)]
  await changeElsewhere(hub, store, view)
  expect([shows("space-usage-failed"), shows("space-offer")]).toEqual([true, offered])
})

test.each([
  ["takes back", null],
  ["changes", { tools: ["file_read"] }],
])("an offer that the server %s meanwhile stays open with its list, and closing it leaves the focus on the page", async (_, offer) => {
  const hub = spacesHub({ activity: OFFERED })
  const { store } = await activity(hub)
  act(() => testId("space-offer-review")!.focus())
  await click(testId("space-offer-review"))
  hub.activity = { ...NOTHING_DONE, offer }
  await changeElsewhere(hub, store, OTHER_CHANGE)
  expect([shows("space-offer"), notes()[0], chosen()]).toEqual([true, suggestedTools(TOOLS.length), TOOLS])

  await click(buttonNamed(CANCEL))
  await pause()
  expect([shows("space-limit"), shows("space-offer")]).toEqual([false, offer !== null])
  expect(document.activeElement === (testId("space-offer-review") ?? testId("space-usage"))).toBe(true)
})

test("an open offer says that the tools of the space changed elsewhere", async () => {
  const hub = spacesHub({ activity: OFFERED })
  const { store } = await review(hub)
  expect(shows("space-changed")).toBe(false)
  await changeElsewhere(hub, store, TOOLS_CHANGED)
  expect([testId("space-changed")?.textContent, chosen()]).toEqual([SPACE_CHANGED, TOOLS])
})

test("tools that are limited without an offer speak of none", async () => {
  await mount(spacesHub({ view: withSpace(TEST_SPACES, CLIENT, { limits: { tools: { only: TOOLS } } }), activity: OFFERED }), <LimitsPage />, { at: `/spaces/${CLIENT}/limits?edit=tools` })
  expect(chosen()).toEqual(TOOLS)
  expect(["space-offer-notes", "space-offer-shell", "space-stop-asking"].map((id) => shows(id))).toEqual([false, false, false])
})
