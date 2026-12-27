import { afterEach, expect, test } from "bun:test"

import { ShareItemDialog } from "#web/spaces/item-dialogs"
import { choose, click, mount, pause, saveButton, shows, testId, toastsSaid, unmount } from "#web/test/spaces"
import { sharedItems } from "@/spaces/text"
import { CLIENT, RELEASE, saves, spacesHub, TEST_SPACES, testItem } from "@/test/spaces"

const TOKEN = testItem("secret", `${RELEASE}/NPM_TOKEN`, "NPM_TOKEN", { home: RELEASE })

afterEach(unmount)

test("a saved secret is shared for use without a choice or a warning, which cannot be undone", async () => {
  const said = toastsSaid()
  const hub = spacesHub({ write: saves(CLIENT) })
  await mount(hub, <ShareItemDialog view={TEST_SPACES} item={TOKEN} close={() => undefined} />)
  expect([shows("space-item-access"), shows("space-shares-browser")]).toEqual([false, false])

  await choose(testId("space-item-into"), "Client")
  await pause()
  await click(saveButton())
  expect(hub.sent.at(-1)).toMatchObject({ preview: false, body: { items: [{ kind: "secret", item: TOKEN.item }], access: "use" } })
  expect(said()).toEqual([[sharedItems(["NPM_TOKEN"], "Client"), false]])
})
