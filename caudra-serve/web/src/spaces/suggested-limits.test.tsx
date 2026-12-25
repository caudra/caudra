import { afterEach, expect, test } from "bun:test"

import { changeElsewhere, click, openSpaces, pause, saveButton, shows, testId, testIds, toastsSaid, unmount } from "#web/test/spaces"
import { SPACES_PATH, type SpaceActivity } from "@/spaces/api"
import { ALSO_CAUDRAS_TOOLS, INSIDE_COMPUTERS, limitsSaved, REST_STAYS_OPEN, SHELL_GETS_AROUND } from "@/spaces/text"
import { CLIENT, NOTHING_DONE, RELEASE, saves, spacesHub, TEST_SPACES, testItem, withSpace, type SpacesHub } from "@/test/spaces"

const TOOLS = ["file_read", "memory", "shell"]
const OFFERED: SpaceActivity = { ...NOTHING_DONE, offer: { tools: TOOLS } }

const nameBox = (name: string) => document.querySelector<HTMLElement>(`[data-testid="set-name"][data-name="${name}"]`)
const chosen = () => testIds("set-name").filter((box) => box.getAttribute("aria-checked") === "true").map(({ dataset }) => dataset.name)
const notes = () => [...testId("space-offer-notes")!.children].map(({ textContent }) => textContent)

afterEach(unmount)

/** Opens the limits that `hub` offers for Client. */
async function review(hub: SpacesHub) {
  const page = await openSpaces(hub, { space: CLIENT, tab: "activity" })
  await click(testId("space-offer-review"))
  return page
}

test.each([
  ["the tools alone", false, {}],
  ["the tools and the mode new sessions start in", true, { default_mode: "yolo" }],
])("the offer saves %s as one change, and nothing before Save is pressed", async (_, stopAsking, mode) => {
  const said = toastsSaid()
  const hub = spacesHub({ activity: OFFERED, write: saves(CLIENT) })
  await review(hub)
  const change = { method: "PATCH", path: `${SPACES_PATH}/${CLIENT}`, revision: '"12"', body: { limits: { tools: { only: TOOLS } } } }
  expect(hub.sent).toEqual([{ ...change, preview: true }])
  if (stopAsking) await click(testId("space-stop-asking"))
  await pause()
  await click(saveButton())
  expect(hub.sent.filter(({ preview }) => !preview)).toEqual([{ ...change, preview: false, body: { ...change.body, ...mode } }])
  expect([said(), shows("space-limit")]).toEqual([[[limitsSaved("Client"), true]], false])
})

test("the offer says what else its list holds and what stays open, and warns of the shell while that is in it", async () => {
  await review(spacesHub({ activity: OFFERED }))
  expect([notes(), testId("space-offer-shell")?.textContent]).toEqual([[ALSO_CAUDRAS_TOOLS, REST_STAYS_OPEN], SHELL_GETS_AROUND])
  await click(nameBox("shell"))
  expect([chosen(), shows("space-offer-shell")]).toEqual([["file_read", "memory"], false])
})

test("the offer of a space with a computer says that sessions inside follow the same limits", async () => {
  await review(spacesHub({ activity: OFFERED, items: { revision: 12, items: [testItem("computer", "c", "build-box", { home: CLIENT })] } }))
  expect(notes()).toEqual([ALSO_CAUDRAS_TOOLS, REST_STAYS_OPEN, INSIDE_COMPUTERS])
})

test("an offer that the server takes back meanwhile stays open with its list", async () => {
  const hub = spacesHub({ activity: OFFERED })
  const { store } = await review(hub)
  hub.activity = NOTHING_DONE
  await changeElsewhere(hub, store, withSpace(TEST_SPACES, RELEASE, { paused: true }))
  expect([shows("space-offer"), shows("space-limit"), chosen()]).toEqual([false, true, TOOLS])
})

test("tools that are limited without an offer speak of none", async () => {
  await openSpaces(spacesHub({ view: withSpace(TEST_SPACES, CLIENT, { limits: { tools: { only: TOOLS } } }), activity: OFFERED }), { space: CLIENT, tab: "limits", edit: "tools" })
  expect(chosen()).toEqual(TOOLS)
  expect(["space-offer-notes", "space-offer-shell", "space-stop-asking"].map((id) => shows(id))).toEqual([false, false, false])
})
