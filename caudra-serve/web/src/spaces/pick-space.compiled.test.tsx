import { afterEach, expect, test } from "bun:test"
import { join } from "node:path"

import { importCompiled } from "#web/test/compiled"
import { choose, mount, pause, pickFromMenu, saveButton, testId, unmount } from "#web/test/spaces"
import { MOVE_SPACE } from "@/spaces/text"
import { CLIENT, RELEASE, spacesHub, TEST_SPACES, testItem } from "@/test/spaces"

const { SpaceMenu } = await importCompiled<typeof import("./space-menu")>(join(import.meta.dir, "space-menu.tsx"))
const { MoveItemDialog, ShareItemDialog } = await importCompiled<typeof import("./item-dialogs")>(join(import.meta.dir, "item-dialogs.tsx"))

const PROJECT = testItem("project", "prj_1", "caudra", { home: RELEASE })
const RELEASE_SPACE = TEST_SPACES.spaces.find(({ id }) => id === RELEASE)!
const nothing = () => undefined

afterEach(unmount)

/** Picks a space in the open dialog and answers whether that can be saved. */
async function picked(select: string) {
  await choose(testId(select), "Client")
  await pause()
  return !saveButton().disabled
}

test("the dialogs that move and share, as the React Compiler builds them, open before a space is picked", async () => {
  const hub = spacesHub()
  await mount(hub, <SpaceMenu view={TEST_SPACES} space={RELEASE_SPACE} create={nothing} remove={nothing} />)
  await pickFromMenu(testId("space-more"), MOVE_SPACE)
  expect(await picked("space-move-into")).toBe(true)
  unmount()
  await mount(hub, <MoveItemDialog view={TEST_SPACES} item={PROJECT} close={nothing} />)
  expect(await picked("space-item-into")).toBe(true)
  unmount()
  await mount(hub, <ShareItemDialog view={TEST_SPACES} item={PROJECT} close={nothing} />)
  expect(await picked("space-item-into")).toBe(true)
  expect(hub.sent.map(({ path, body }) => [path.includes(CLIENT), body])).toEqual([
    [false, { parent: CLIENT }],
    [true, { items: [{ kind: "project", item: "prj_1" }], access: "home" }],
    [true, { items: [{ kind: "project", item: "prj_1" }], access: "use" }],
  ])
})
