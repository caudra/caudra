import { expect, test } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { promisify } from "node:util"

const exec = promisify(execFile)
const TEXT = "The deployment is ready for review"

test("preview a topic post and inspect the recorded message without an active subscriber", async ({ page }) => {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  await page.goto("/hub/messaging")
  const topic = `web.release.${Date.now()}`
  await page.getByRole("button", { name: "Compose", exact: true }).click()
  const dialog = page.getByRole("dialog")
  await dialog.getByLabel("Send to").selectOption("topic")
  await dialog.getByLabel("Topic", { exact: true }).fill(topic)
  await dialog.getByLabel("Message", { exact: true }).fill(TEXT)
  await dialog.getByRole("button", { name: "Preview delivery" }).click()
  await expect(dialog.getByText(TEXT)).toBeVisible()
  await dialog.getByRole("button", { name: "Confirm and send" }).click()
  await expect(dialog.getByText("Delivery receipt")).toBeVisible()
  await dialog.getByRole("button", { name: "Done" }).click()
  await page.goto(`/hub/messaging?view=activity&topic=${topic}`)
  await page.getByRole("button", { name: new RegExp(topic) }).click()
  await expect(page.getByText(TEXT, { exact: true })).toBeVisible()
  await page.getByRole("button", { name: "Trace delivery" }).click()
  await expect(page).toHaveURL(/view=map/)
  await page.goBack()
  await expect(page.getByText(TEXT, { exact: true })).toBeVisible()
})
