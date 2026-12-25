import { expect, test, type Page } from "@playwright/test"

import { ALL_SPACES, GENERAL, SPACES_PATH, type Written } from "../client/src/spaces/api"
import { allowIn, blockedBy, blockIn, BLOCKS_THE_TOOL } from "../client/src/spaces/text"
import { askBeforeCalls, startSession } from "./actions"
import { runtime, signIn } from "./linked-machine"
import { NODE_PROMPT, NODE_REPLY } from "./model"

const DEVICE_TOKEN = "caudra-device-token"
/** The space of a project that was put in no other. */
const SPACE = "General"

/** Asks for the shell command, and waits for the reply of turn `count` unless the call is to wait for an answer. */
async function runCommand(page: Page, count?: number) {
  await page.getByTestId("prompt").fill(NODE_PROMPT)
  await page.getByTestId("send").click()
  if (count !== undefined) await expect(page.getByText(NODE_REPLY, { exact: true })).toHaveCount(count)
}

/** Changes the spaces from the signed-in page, at the revision they have now. */
function changeSpaces(page: Page, method: string, path: string, body?: object): Promise<Written> {
  return page.evaluate(async ({ token, spaces, method, path, body }) => {
    const headers = { Authorization: `Bearer ${localStorage.getItem(token)}`, "Content-Type": "application/json" }
    const { revision } = await (await fetch(spaces, { headers })).json()
    const written = await fetch(path, { method, headers: { ...headers, "If-Match": `"${revision}"` }, body: JSON.stringify(body) })
    if (!written.ok) throw new Error(`${method} ${path} answered ${written.status}: ${await written.text()}`)
    return written.json()
  }, { token: DEVICE_TOKEN, spaces: SPACES_PATH, method, path, body })
}

test("a prompt blocks its tool in the whole space, so the next call is refused without asking until it is allowed again", async ({ page }, testInfo) => {
  const hub = await runtime()
  const prompt = page.getByTestId("permission-card")
  const dialog = page.getByTestId("space-allow")
  const save = dialog.getByTestId("space-edit-save")
  await signIn(page, hub)
  const { space } = await changeSpaces(page, "POST", SPACES_PATH, { name: `Release ${testInfo.project.name}`, parent: ALL_SPACES })
  try {
    await startSession(page, hub.project)
    await askBeforeCalls(page)

    await runCommand(page)
    await prompt.getByRole("button", { name: blockIn(SPACE), exact: true }).click()
    await expect(dialog).toContainText(BLOCKS_THE_TOOL)
    await save.click()
    await expect(page.getByText(`${SPACE} blocks shell now.`, { exact: true })).toBeVisible()
    await expect(page.getByText(NODE_REPLY, { exact: true })).toHaveCount(1)
    await expect(prompt).toHaveCount(0)

    await runCommand(page, 2)
    await expect(prompt).toHaveCount(0)
    const refused = page.getByTestId("refusal-card").filter({ hasText: blockedBy(SPACE) }).last()
    await refused.getByRole("button", { name: allowIn(SPACE), exact: true }).click()
    await save.click()
    await expect(dialog).toHaveCount(0)

    await runCommand(page)
    await prompt.locator('[data-kind="allow_once"]').click()
    await expect(page.getByText(NODE_REPLY, { exact: true })).toHaveCount(3)
    await expect(page.getByTestId("tool-card").last()).toHaveAttribute("data-status", "succeeded")
  } finally {
    await changeSpaces(page, "PATCH", `${SPACES_PATH}/${GENERAL}`, { limits: {} })
    await changeSpaces(page, "DELETE", `${SPACES_PATH}/${space}?into=${GENERAL}`)
  }
})
