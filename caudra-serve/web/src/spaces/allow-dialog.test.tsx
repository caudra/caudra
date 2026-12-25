import { afterEach, expect, test } from "bun:test"

import { AllowDialog } from "#web/spaces/allow-dialog"
import { buttonNamed, changeElsewhere, click, mount, saveButton, shows, testId, toastsSaid, unmount } from "#web/test/spaces"
import { SPACES_PATH, type Allowance, type Written } from "@/spaces/api"
import { spaceOf } from "@/spaces/model"
import { allowWords, CANCEL, FOR_EVERY_SESSION, removesEntry, SHELL_GETS_AROUND, SPACE_CHANGED } from "@/spaces/text"
import { CLIENT, RELEASE, SAVED_CHANGE, saves, spacesHub, TEST_SPACES, testMachine, withSpace, written, type SpacesHub } from "@/test/spaces"

afterEach(unmount)

/** Asks on `hub` whether to allow `allowance` in Release, and keeps what each closing of the dialog brought. */
async function ask(hub: SpacesHub, allowance: Allowance) {
  const closed: (Written | undefined)[] = []
  const words = allowWords(TEST_SPACES, spaceOf(TEST_SPACES, RELEASE)!, allowance)
  const { store } = await mount(hub, <AllowDialog edit={{ kind: "allow", id: RELEASE, allowance }} words={words} close={(saved) => void closed.push(saved)} />, { nodes: [testMachine([])] })
  return { store, closed }
}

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

test("the dialog says that the limits of its space changed, and nothing of another space", async () => {
  const hub = spacesHub()
  const { store } = await ask(hub, { part: "tool", item: "browser:open" })
  await changeElsewhere(hub, store, withSpace(TEST_SPACES, CLIENT, { limits: { effort: "low" } }))
  expect(shows("space-changed")).toBe(false)
  await changeElsewhere(hub, store, withSpace(hub.view, RELEASE, { limits: { effort: "low" } }))
  expect(testId("space-changed")?.textContent).toBe(SPACE_CHANGED)
})
