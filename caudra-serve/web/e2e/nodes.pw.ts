import { expect, test } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { promisify } from "node:util"

const exec = promisify(execFile)
const LINK_COMMAND = /^caudra link 'wss?:\/\/[^']+\/api\/link#v=1&[^']+'$/
const EXPIRY = /^Expires in \d+:\d\d$/

test("the Nodes sheet lists what is linked and the Pair dialog mints a link command", async ({ page }, info) => {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  const phone = info.project.name.startsWith("phone")
  if (phone) await page.getByRole("button", { name: "Toggle Sidebar", exact: true }).click()

  await page.getByTestId("open-nodes").filter({ visible: true }).click()
  const sheet = page.getByRole("dialog", { name: "Nodes", exact: true })
  await expect(sheet).toBeVisible()
  await expect(sheet.getByTestId("nodes-unavailable")).toHaveCount(0)
  await expect(sheet.getByTestId("nodes-error")).toHaveCount(0)

  await sheet.getByTestId("pair-node").click()
  const pair = page.getByRole("dialog", { name: "Pair a node", exact: true })
  await expect(pair).toBeVisible()
  const commands = pair.getByTestId("link-command").locator("code")
  await expect(commands.first()).toHaveText(LINK_COMMAND)
  for (const command of await commands.allTextContents()) expect(command).toMatch(LINK_COMMAND)
  await expect(pair.getByTestId("invitation-expiry")).toHaveText(EXPIRY)
  await expect(pair.getByTestId("pair-error")).toHaveCount(0)

  await page.keyboard.press("Escape")
  await expect(pair).not.toBeVisible()
  await expect(sheet).toBeVisible()
  await page.keyboard.press("Escape")
  await expect(sheet).not.toBeVisible()
  if (phone) {
    const sidebar = page.getByRole("dialog", { name: "Sidebar", exact: true })
    if (await sidebar.isVisible()) await page.keyboard.press("Escape")
    await expect(sidebar).not.toBeVisible()
  }
})
