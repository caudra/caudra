import { afterEach, expect, test } from "bun:test"

import { addressOf, buttonNamed, choose, click, openPage, pause, pickFromMenu, saveButton, shows, testId, toastsSaid, type, unmount } from "#web/test/spaces"
import { ALL_SPACES, SPACE_CHOICES_PATH, SPACE_ITEMS_PATH, SPACES_PATH } from "@/spaces/api"
import { COMPUTERS_ONLY_FAILED, createdSpace, LIST_FAILED, MACHINES_STOP, NEW_SPACE_INSIDE, TRY_AGAIN } from "@/spaces/text"
import { CAUDRA, CLIENT, NEW_SPACE, ONLY_GENERAL, refused, RELEASE, saves, spacesHub, TEST_SPACES, testItem, testSpace, UNPROCESSABLE, written } from "@/test/spaces"

const NAME_TAKEN = "There is already a space named Website."
const GPU_STOPS = "Update Caudra on gpu so that agents can work there. Its version does not know spaces and limits."
const IN_COMPUTERS = { tools: { except: ["shell"] }, mcp_servers: { only: ["github"] } }
const WEBSITE = testItem("project", "prj_1", "website")

afterEach(unmount)

const row = (space: string) => document.querySelector(`[data-testid="space-row"][data-space="${space}"]`)!

test("a new space sends its name and nothing it was not told, and the overview marks its row", async () => {
  const said = toastsSaid()
  const hub = spacesHub({ write: () => refused(UNPROCESSABLE, { error: NAME_TAKEN, kind: "invalid", field: "name" }) })
  const { router } = await openPage(hub, "/spaces")
  await click(testId("space-new-start"))
  expect(shows("space-computers-only")).toBe(false)
  await type(testId("space-name"), "Website")
  await pause()
  expect(document.getElementById(testId("space-name")!.getAttribute("aria-describedby")!)?.textContent).toBe(NAME_TAKEN)
  expect(shows("space-edit-failed")).toBe(false)

  hub.write = saves(NEW_SPACE)
  await type(testId("space-name"), " Shop ")
  await pause()
  hub.view = { ...TEST_SPACES, revision: 13, spaces: [...TEST_SPACES.spaces, testSpace(NEW_SPACE, "Shop")] }
  await click(saveButton())
  expect(hub.sent.at(-1)).toEqual({ method: "POST", path: SPACES_PATH, revision: '"12"', preview: false, body: { name: "Shop", parent: ALL_SPACES, projects: [], limits: {}, preferences: true } })
  expect([router.state.location.pathname, shows("space-new"), row(NEW_SPACE).classList.contains("bg-accent"), row(CLIENT).classList.contains("bg-accent")]).toEqual(["/spaces", false, true, false])
  expect(said()).toEqual([[createdSpace("Shop"), false]])
})

test("a space made inside another takes projects, a budget, and what the switches say, and its page opens", async () => {
  const items = [WEBSITE, testItem("project", "prj_2", "caudra", { home: CAUDRA }), testItem("memory", "mem_1", "Team notes")]
  const hub = spacesHub({ items: { revision: 12, items }, choices: { tools: [], efforts: [], computers_only: IN_COMPUTERS } })
  const { router } = await openPage(hub, addressOf("limits", RELEASE))
  await pickFromMenu(testId("space-more"), NEW_SPACE_INSIDE)
  expect(testId("space-inside")?.textContent).toBe("Caudra/Release")
  expect(testId("space-projects")?.textContent).toBe("caudraCaudrawebsiteGeneral")
  await choose(testId("space-inside"), "Client")
  await type(testId("space-name"), "Shop")
  await click(document.querySelector('[data-item="project/prj_1"]'))
  await type(testId("budget-usd"), "20")
  await click(testId("space-computers-only"))
  await click(testId("space-preferences"))
  await pause()
  expect(hub.sent.map(({ body }) => body)).toEqual([{ name: "Shop", parent: CLIENT, projects: ["prj_1"], limits: { ...IN_COMPUTERS, budget: { usd: 20, per: "month" } }, preferences: false }])

  hub.write = saves(NEW_SPACE)
  hub.view = { ...TEST_SPACES, revision: 13, spaces: [...TEST_SPACES.spaces, testSpace(NEW_SPACE, "Shop", { parent: CLIENT, path: "Client/Shop", depth: 2 })] }
  await click(saveButton())
  expect([router.state.location.pathname, shows("space-new")]).toEqual([addressOf("limits", NEW_SPACE), false])
})

test("projects and a switch that do not load say so, and are read again when asked", async () => {
  const hub = spacesHub({ items: { revision: 12, items: [WEBSITE] }, choices: { tools: [], efforts: [], computers_only: IN_COMPUTERS }, down: [SPACE_ITEMS_PATH, SPACE_CHOICES_PATH] })
  await openPage(hub, "/spaces")
  await click(testId("space-new-start"))
  expect([testId("space-projects-failed")?.textContent, testId("space-computers-only-failed")?.textContent]).toEqual([LIST_FAILED, COMPUTERS_ONLY_FAILED])
  hub.down = []
  await click(buttonNamed(TRY_AGAIN))
  await click(buttonNamed(TRY_AGAIN))
  expect(["space-projects-failed", "space-computers-only-failed", "space-projects", "space-computers-only"].map((id) => shows(id))).toEqual([false, false, true, true])
})

test("the projects known before stay on offer when they cannot be read again", async () => {
  const hub = spacesHub({ items: { revision: 12, items: [WEBSITE] } })
  await openPage(hub, "/spaces")
  hub.down = [SPACE_ITEMS_PATH]
  await click(testId("space-new-start"))
  expect([testId("space-projects-failed")?.textContent, testId("space-projects")?.textContent]).toEqual([LIST_FAILED, "websiteGeneral"])
})

test("the first space names the machines that open no more sessions", async () => {
  const hub = spacesHub({ view: ONLY_GENERAL, write: () => written({ machines: [{ node: "gpu", blocked: GPU_STOPS }] }) })
  await openPage(hub, "/spaces")
  await click(testId("space-new-start", testId("spaces-empty")!))
  await type(testId("space-name"), "Shop")
  await pause()
  expect(testId("space-review-machines")?.textContent).toBe(`${MACHINES_STOP}${GPU_STOPS}`)
  expect(saveButton().disabled).toBe(false)
})
