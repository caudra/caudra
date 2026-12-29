import { afterEach, expect, test } from "bun:test"

import { addressOf, buttonNamed, click, openPage, pause, saveButton, shows, testId, testIds, unmount } from "#web/test/spaces"
import { ALL_SPACES, SPACE_ITEMS_PATH, type SpaceItem, type SpacesView } from "@/spaces/api"
import { spaceOf } from "@/spaces/model"
import { COMMANDS_CHANGE_ELSEWHERE, everywhereDetail, HOLDS_FOR_OPEN, NO_LIMIT, noProjects, readOnlyWarning, SAME_AS_ABOVE, SERVERS_CHANGE_ELSEWHERE, TRY_AGAIN, WHAT_IS_A_PROJECT } from "@/spaces/text"
import { CAUDRA, CLIENT, ONLY_GENERAL, RELEASE, saves, spacesHub, TEST_SPACES, testItem, withSpace } from "@/test/spaces"

const FILES = "changes_only_in_projects"
const LIMITED = { changes_only_in_projects: true } as const
const OTHER_LIMITS = { effort: "low", read_only_commands: true }
const WEBSITE = testItem("project", "p1", "Website", { home: CLIENT })
const projects = () => [...document.querySelectorAll('[data-testid="files-project-list"] li')].map((row) => row.textContent)
const itemsOf = (view: SpacesView, items: SpaceItem[]) => ({ revision: view.revision, items })
/** Which of the notices about the projects the dialog shows: that there is none, and that they could not be read. */
const notices = () => [shows("files-no-project"), shows("files-projects-failed")]
const openDialog = async () => click(testId("space-limit-change", testIds("space-limit-row").find(({ dataset }) => dataset.part === FILES)))

afterEach(unmount)

test.each([
  ["anywhere", "projects", OTHER_LIMITS, { ...OTHER_LIMITS, ...LIMITED }],
  ["projects", "anywhere", { ...OTHER_LIMITS, ...LIMITED }, OTHER_LIMITS],
] as const)("changing from %s to %s saves only the change to the file limit", async (before, after, limits, saved) => {
  const hub = spacesHub({ view: withSpace(TEST_SPACES, CLIENT, { limits }), write: saves(CLIENT) })
  await openPage(hub, addressOf("limits", CLIENT, { edit: FILES }))
  expect(document.activeElement?.getAttribute("data-testid")).toBe(`files-${before}`)
  expect(saveButton().disabled).toBe(true)
  await click(testId(`files-${after}`))
  await pause()
  expect(testId("space-limit")?.textContent).toContain(HOLDS_FOR_OPEN)
  await click(saveButton())
  expect(hub.sent.filter(({ preview }) => !preview).map(({ body }) => body)).toEqual([{ limits: saved }])
})

test("the row follows Commands and the dialog lists only this space's projects and those shared for use", async () => {
  const items = [
    testItem("project", "p1", "Website", { home: CLIENT, detail: "/work/web" }),
    testItem("project", "p2", "Billing", { shared: [{ space: CLIENT, access: "use" }] }),
    testItem("project", "p3", "Docs", { shared: [{ space: CLIENT, access: "read" }] }),
    testItem("project", "p4", "Other", { shared: [{ space: RELEASE, access: "use" }] }),
    testItem("memory", "m1", "Notes", { home: CLIENT }),
  ]
  await openPage(spacesHub({ items: itemsOf(TEST_SPACES, items) }), addressOf("limits", CLIENT))
  const rows = testIds("space-limit-row")
  expect(rows.slice(0, 3).map(({ dataset }) => dataset.part)).toEqual(["tools", "commands", FILES])
  expect(testId("space-limit-value", rows[2])?.textContent).toBe(NO_LIMIT)
  await openDialog()
  expect(testId("files-anywhere")?.closest("label")?.textContent).toBe(`${NO_LIMIT}${everywhereDetail(true)}`)
  await click(testId("files-projects"))
  expect(projects()).toEqual(["Billing", "Website/work/web"])
  const list = testId("files-project-list")!.closest("section")!
  expect(document.getElementById(list.getAttribute("aria-labelledby")!)?.textContent).toBe("Projects of Client")
  expect(list.lastElementChild?.textContent).toBe(WHAT_IS_A_PROJECT)
  await click(testId("files-anywhere"))
  expect([shows("files-project-list"), shows("files-warning")]).toEqual([false, false])
})

const NESTED = [testItem("project", "p1", "Outer", { home: CAUDRA }), testItem("project", "p2", "Inner", { home: RELEASE })]

test("an outer space lists no project of a space inside it", async () => {
  const view = withSpace(TEST_SPACES, CAUDRA, { limits: LIMITED })
  await openPage(spacesHub({ view, items: itemsOf(view, NESTED) }), addressOf("limits", CAUDRA, { edit: FILES }))
  expect(projects()).toEqual(["Outer"])
})

test("an inherited limit names the outer space but lists the inner space's own projects", async () => {
  const view = withSpace(TEST_SPACES, CAUDRA, { limits: LIMITED })
  await openPage(spacesHub({ view, items: itemsOf(view, NESTED) }), addressOf("limits", RELEASE, { edit: FILES }))
  const row = testIds("space-limit-row").find(({ dataset }) => dataset.part === FILES)
  expect(testId("space-limit-value", row)?.textContent).toBe(SAME_AS_ABOVE)
  expect(testId("space-limit-around", row)?.textContent).toBe("Caudra: Only in projects")
  expect(testId("files-anywhere")?.closest("label")?.textContent).toBe(`${SAME_AS_ABOVE}Caudra: Only in projects`)
  await click(testId("files-projects"))
  expect(projects()).toEqual(["Inner"])
})

test.each<[string, SpacesView, string, string]>([
  ["all", TEST_SPACES, "files-warning", COMMANDS_CHANGE_ELSEWHERE],
  ["read-only", withSpace(TEST_SPACES, CLIENT, { limits: { read_only_commands: true } }), "files-servers", SERVERS_CHANGE_ELSEWHERE],
  ["an outer space's read-only", withSpace(TEST_SPACES, ALL_SPACES, { limits: { read_only_commands: true } }), "files-servers", SERVERS_CHANGE_ELSEWHERE],
  ["no", withSpace(TEST_SPACES, CLIENT, { shell: false }), "files-servers", SERVERS_CHANGE_ELSEWHERE],
])("with %s commands, the dialog says aloud what still writes elsewhere and that the space is empty", async (_, view, warning, text) => {
  await openPage(spacesHub({ view }), addressOf("limits", CLIENT, { edit: FILES }))
  const aloud = testId("files-editor")!.querySelector<HTMLElement>('[role="status"]')!
  expect(aloud.textContent).toBe("")
  await click(testId("files-projects"))
  expect(testId("files-no-project", aloud)?.textContent).toBe(noProjects("Client"))
  expect(testId(warning, aloud)?.textContent).toBe(text)
})

test("a failed read offers to retry instead of saying the space has no project", async () => {
  const hub = spacesHub({ down: [SPACE_ITEMS_PATH] })
  await openPage(hub, addressOf("limits", CLIENT, { edit: FILES }))
  expect(notices()).toEqual([false, false])
  await click(testId("files-projects"))
  expect(notices()).toEqual([false, true])
  hub.down = []
  await click(buttonNamed(TRY_AGAIN))
  expect(notices()).toEqual([true, false])
})

test.each([
  ["lists one that started since the page opened", [], [], ["Website"], [false, false]],
  ["keeps those it knows when that fails", [WEBSITE], [SPACE_ITEMS_PATH], ["Website"], [false, true]],
  ["does not say there is none when that fails", [], [SPACE_ITEMS_PATH], [], [false, true]],
])("the dialog reads the projects again, and %s", async (_, before, down, listed, shown) => {
  const hub = spacesHub({ items: itemsOf(TEST_SPACES, before) })
  await openPage(hub, addressOf("limits", CLIENT))
  Object.assign(hub, { items: itemsOf(TEST_SPACES, [WEBSITE]), down })
  await openDialog()
  await click(testId("files-projects"))
  expect([projects(), notices()]).toEqual([listed, shown])
})

test("without a project, the only space says so by no name", async () => {
  await openPage(spacesHub({ view: ONLY_GENERAL }), addressOf("limits", ALL_SPACES, { edit: FILES }))
  await click(testId("files-projects"))
  expect(testId("files-no-project")?.textContent).toBe(noProjects(null))
})

test.each([true, false])("whether the outermost limit lists projects when General is alone: %p", async (alone) => {
  const view = alone ? ONLY_GENERAL : TEST_SPACES
  await openPage(spacesHub({ view, items: itemsOf(view, [testItem("project", "p1", "Site")]) }), addressOf("limits", ALL_SPACES, { edit: FILES }))
  await click(testId("files-projects"))
  const dialog = testId("space-limit")!.textContent
  if (alone) {
    expect(dialog).not.toMatch(/space/i)
    expect(dialog).toContain("Your projects")
    expect(projects()).toEqual(["Site"])
  } else {
    expect(dialog).toContain("only in the projects of their space")
    expect([shows("files-project-list"), shows("files-no-project")]).toEqual([false, false])
  }
})

test.each([
  ["local", withSpace(TEST_SPACES, CLIENT, { limits: { ...OTHER_LIMITS, ...LIMITED } })],
  ["inherited", withSpace(withSpace(TEST_SPACES, ALL_SPACES, { limits: LIMITED }), CLIENT, { limits: OTHER_LIMITS })],
] as const)("the Commands row and editor describe the %s file limit", async (_, view) => {
  await openPage(spacesHub({ view }), addressOf("limits", CLIENT, { edit: "commands" }))
  const warning = readOnlyWarning(view, spaceOf(view, CLIENT)!)!
  expect(warning).toContain("in the projects of this space")
  expect([testId("commands-warning")?.textContent, testId("space-shell")?.textContent]).toEqual([warning, warning])
})
