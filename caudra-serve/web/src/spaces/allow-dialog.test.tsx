import { afterEach, expect, test } from "bun:test"

import { AllowDialog } from "#web/spaces/allow-dialog"
import { buttonNamed, changeElsewhere, click, mount, saveButton, shows, testId, toastsSaid, unmount } from "#web/test/spaces"
import { SPACES_PATH, type Allowance, type LimitEdit, type Written } from "@/spaces/api"
import { spaceOf } from "@/spaces/model"
import { allowWords, BLOCKS_THE_TOOL, blockWords, CANCEL, FOR_EVERY_SESSION, READ_ONLY_GETS_AROUND, removesEntry, SHELL_GETS_AROUND, SPACE_CHANGED, type ItemWords } from "@/spaces/text"
import { CAUDRA, CLIENT, NEW_SPACE, refused, RELEASE, SAVED_CHANGE, saves, spacesHub, TEST_SPACES, testMachine, testSpace, withSpace, written, type SpacesHub } from "@/test/spaces"

afterEach(unmount)

const release = spaceOf(TEST_SPACES, RELEASE)!

/** Asks on `hub` about `edit` in its `words`, and keeps what each closing of the dialog brought. */
async function open(hub: SpacesHub, edit: LimitEdit, words: ItemWords) {
  const closed: (Written | undefined)[] = []
  const { store } = await mount(hub, <AllowDialog edit={edit} words={words} close={(saved) => void closed.push(saved)} />, { nodes: [testMachine([])] })
  return { store, closed }
}

const ask = (hub: SpacesHub, allowance: Allowance) => open(hub, { kind: "allow", id: RELEASE, allowance }, allowWords(TEST_SPACES, release, allowance))
const askToBlock = (hub: SpacesHub, tool: string) => open(hub, { kind: "block", id: RELEASE, part: "tool", item: tool }, blockWords(TEST_SPACES, release, tool))

test("before a space allows something, the dialog says what else that allows, and not who loses by it", async () => {
  const said = toastsSaid()
  const allowance = { part: "tool", item: "browser:open" } as const
  const hub = spacesHub({ write: (sent) => ({ ...saves(RELEASE)(sent), removed: ["browser:*", "browser:open"] }) })
  const { closed } = await ask(hub, allowance)
  expect(testId("space-allow")?.querySelector("h2")?.textContent).toBe("Allow browser:open in Caudra/Release?")
  expect(testId("space-allow")?.textContent).toContain(FOR_EVERY_SESSION)
  expect([testId("space-review")?.textContent, shows("space-allow-warning")]).toEqual([removesEntry("browser:*"), false])
  await click(saveButton())
  const request = { method: "POST", path: `${SPACES_PATH}/${RELEASE}/allow`, revision: '"12"', body: allowance }
  expect(hub.sent).toEqual([{ ...request, preview: true }, { ...request, preview: false }])
  expect(said()).toEqual([["Release allows browser:open now.", true]])
  expect(closed.map((saved) => saved?.change)).toEqual([SAVED_CHANGE])
})

test("allowing the shell warns of it, and what is allowed already leaves nothing to undo", async () => {
  const said = toastsSaid()
  const { closed } = await ask(spacesHub({ write: () => written({ removed: ["shell"] }) }), { part: "tool", item: "shell" })
  expect([testId("space-allow-warning")?.textContent, shows("space-review-removed")]).toEqual([SHELL_GETS_AROUND, false])
  await click(buttonNamed(CANCEL))
  expect([said(), closed.map((saved) => saved === undefined)]).toEqual([[], [true]])
  await click(saveButton())
  expect([said(), closed.at(-1)?.change]).toEqual([[["Release allows this already.", false]], null])
})

test("allowing only commands that read warns while agents there can change files", async () => {
  const hub = spacesHub()
  const { store } = await ask(hub, { read_only_commands: true })
  expect([testId("space-allow")?.querySelector("h2")?.textContent, testId("space-allow-warning")?.textContent]).toEqual(["Allow read-only commands in Caudra/Release?", READ_ONLY_GETS_AROUND])
  await changeElsewhere(hub, store, withSpace(TEST_SPACES, RELEASE, { writes: false }))
  expect(shows("space-allow-warning")).toBe(false)
})

test("before a space blocks a tool, the dialog says who loses it", async () => {
  const affected = [{ session: "s1", name: "Ship it", space: RELEASE, stops: false, loses: ["shell"] }]
  await askToBlock(spacesHub({ write: () => written({ affected }) }), "shell")
  expect([testId("space-allow-warning")?.textContent, testId("space-review-affected")?.textContent]).toEqual([BLOCKS_THE_TOOL, "Ship it in Caudra/Release loses shell."])
})

test("where another entry still allows the tool, the dialog says so and leads to the limits", async () => {
  const why = "The entry computer still allows computer:exec. Change that entry in the limits."
  const { closed } = await askToBlock(spacesHub({ write: () => refused(422, { error: why, kind: "invalid", field: "limits.tools" }) }), "computer:exec")
  const link = testId("space-allow")!.querySelector("a")!
  expect([testId("space-allow-problem")?.textContent, shows("space-edit-failed"), saveButton().disabled]).toEqual([why, false, true])
  expect([link.textContent, link.getAttribute("href")]).toEqual(["Open Release", `/spaces/${RELEASE}/limits?edit=tools`])
  await click(link)
  expect(closed).toEqual([undefined])
})

test("the dialog says that the limits of its space changed, and nothing of another space", async () => {
  const hub = spacesHub()
  const { store } = await ask(hub, { part: "tool", item: "browser:open" })
  await changeElsewhere(hub, store, withSpace(TEST_SPACES, CLIENT, { limits: { effort: "low" } }))
  expect(shows("space-changed")).toBe(false)
  await changeElsewhere(hub, store, withSpace(hub.view, RELEASE, { limits: { effort: "low" } }))
  expect(testId("space-changed")?.textContent).toBe(SPACE_CHANGED)
})

test("a space that gave its name to another goes by its new one in the dialog, which says that it changed", async () => {
  const hub = spacesHub()
  const { store } = await ask(hub, { part: "tool", item: "browser:open" })
  const renamed = withSpace(TEST_SPACES, RELEASE, { name: "Launch", path: "Caudra/Launch" })
  await changeElsewhere(hub, store, { ...renamed, spaces: [...renamed.spaces, testSpace(NEW_SPACE, "Release", { parent: CAUDRA, path: "Caudra/Release", depth: 2 })] })
  expect([testId("space-allow")?.querySelector("h2")?.textContent, shows("space-changed")]).toEqual(["Allow browser:open in Caudra/Launch?", true])
})
