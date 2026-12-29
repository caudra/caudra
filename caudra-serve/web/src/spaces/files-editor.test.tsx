import { afterEach, expect, test } from "bun:test"

import { addressOf, buttonNamed, click, openPage, pause, saveButton, shows, testId, testIds, unmount } from "#web/test/spaces"
import { ALL_SPACES, SPACE_ITEMS_PATH, type SpaceView } from "@/spaces/api"
import { COMMANDS_CHANGE_ELSEWHERE, HOLDS_FOR_OPEN, NO_LIMIT, noProjects, READ_ONLY_PROJECT_WARNING, SAME_AS_ABOVE, SERVERS_CHANGE_ELSEWHERE, TRY_AGAIN } from "@/spaces/text"
import { CAUDRA, CLIENT, ONLY_GENERAL, RELEASE, saves, spacesHub, TEST_SPACES, testItem, withSpace } from "@/test/spaces"

const FILES = "changes_only_in_projects"
const LIMITED = { changes_only_in_projects: true } as const
const OTHER_LIMITS = { effort: "low", read_only_commands: true }
const projects = () => [...document.querySelectorAll('[data-testid="files-project-list"] li')].map((row) => row.textContent)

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
    testItem("project", "p4", "Other"),
    testItem("memory", "m1", "Notes", { home: CLIENT }),
  ]
  await openPage(spacesHub({ items: { revision: TEST_SPACES.revision, items } }), addressOf("limits", CLIENT))
  const rows = testIds("space-limit-row")
  expect(rows.slice(0, 3).map(({ dataset }) => dataset.part)).toEqual(["tools", "commands", FILES])
  expect(testId("space-limit-value", rows[2])?.textContent).toBe(NO_LIMIT)
  await click(testId("space-limit-change", rows[2]))
  await click(testId("files-projects"))
  expect(projects()).toEqual(["Billing", "Website/work/web"])
  expect(testId("files-editor")?.querySelector("h3")?.textContent).toBe("Projects of Client")
  await click(testId("files-anywhere"))
  expect([shows("files-project-list"), shows("files-warning")]).toEqual([false, false])
})

test("an inherited limit names the outer space but lists the inner space's own projects", async () => {
  const view = withSpace(TEST_SPACES, CAUDRA, { limits: LIMITED })
  const items = [testItem("project", "p1", "Outer", { home: CAUDRA }), testItem("project", "p2", "Inner", { home: RELEASE })]
  await openPage(spacesHub({ view, items: { revision: view.revision, items } }), addressOf("limits", RELEASE, { edit: FILES }))
  const row = testIds("space-limit-row").find(({ dataset }) => dataset.part === FILES)
  expect(testId("space-limit-value", row)?.textContent).toBe(SAME_AS_ABOVE)
  expect(testId("space-limit-around", row)?.textContent).toBe("Caudra: Only in projects")
  expect(testId("files-anywhere")?.closest("label")?.textContent).toBe(`${SAME_AS_ABOVE}Caudra: Only in projects`)
  await click(testId("files-projects"))
  expect(projects()).toEqual(["Inner"])
})

test.each<[string, Partial<SpaceView>, string, string]>([
  ["all", {}, "files-warning", COMMANDS_CHANGE_ELSEWHERE],
  ["read-only", { limits: { read_only_commands: true } }, "files-servers", SERVERS_CHANGE_ELSEWHERE],
  ["no", { shell: false }, "files-servers", SERVERS_CHANGE_ELSEWHERE],
])("with %s commands, the dialog explains what still writes elsewhere and warns about an empty space", async (_, extra, warning, text) => {
  await openPage(spacesHub({ view: withSpace(TEST_SPACES, CLIENT, extra) }), addressOf("limits", CLIENT, { edit: FILES }))
  await click(testId("files-projects"))
  expect(testId("files-no-project")?.textContent).toBe(noProjects("Client"))
  expect(testId(warning)?.textContent).toBe(text)
})

test("a failed read offers to retry instead of saying the space has no project", async () => {
  const hub = spacesHub({ down: [SPACE_ITEMS_PATH] })
  await openPage(hub, addressOf("limits", CLIENT, { edit: FILES }))
  await click(testId("files-projects"))
  expect([shows("files-no-project"), shows("files-projects-failed")]).toEqual([false, true])
  hub.down = []
  await click(buttonNamed(TRY_AGAIN))
  expect([shows("files-no-project"), shows("files-projects-failed")]).toEqual([true, false])
})

test.each([true, false])("whether the outermost limit lists projects when General is alone: %p", async (alone) => {
  const view = alone ? ONLY_GENERAL : TEST_SPACES
  const items = [testItem("project", "p1", "Site")]
  await openPage(spacesHub({ view, items: { revision: view.revision, items } }), addressOf("limits", ALL_SPACES, { edit: FILES }))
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
  expect(testId("commands-warning")?.textContent).toBe(READ_ONLY_PROJECT_WARNING)
  expect(testId("space-shell")?.textContent).toBe(READ_ONLY_PROJECT_WARNING)
})
