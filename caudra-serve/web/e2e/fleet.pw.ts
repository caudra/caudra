import { expect, test, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { promisify } from "node:util"

import { openServerPage } from "./settings"

const exec = promisify(execFile)
const path = (page: Page) => new URL(page.url()).pathname

async function signIn(page: Page) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
}

test("the server's pages open from Settings, follow Back, and return to the workspace", async ({ page }) => {
  await signIn(page)
  const main = await openServerPage(page, "nodes")
  await expect(main.getByRole("heading", { level: 1, name: "Nodes", exact: true })).toBeVisible()
  await expect(page.getByRole("navigation", { name: "Server", exact: true })).toBeVisible()
  await expect(page.getByTestId("fleet-page-nodes")).toHaveAttribute("aria-current", "page")

  await main.getByTestId("hub-card").getByRole("button", { name: await main.getByTestId("hub-label").innerText(), exact: true }).click()
  await expect.poll(() => path(page)).toBe("/nodes/self/overview")
  await expect(main.getByTestId("hub-details")).toBeVisible()
  await main.getByTestId("node-section-accounts").click()
  await expect.poll(() => path(page)).toBe("/nodes/self/accounts")
  await expect(main.getByTestId("node-accounts")).toBeVisible()

  await page.getByTestId("fleet-page-devices").click()
  await expect(main.getByRole("heading", { level: 1, name: "Devices", exact: true })).toBeVisible()
  await page.getByTestId("fleet-page-integrations").click()
  await expect.poll(() => path(page)).toBe("/hub/integrations")
  await page.getByTestId("fleet-page-connect").click()
  await expect.poll(() => path(page)).toBe("/hub/connect")

  for (const expected of ["/hub/integrations", "/hub/devices", "/nodes/self/accounts", "/nodes/self/overview", "/nodes"]) {
    await page.goBack()
    await expect.poll(() => path(page)).toBe(expected)
  }
  await expect(main.getByRole("heading", { level: 1, name: "Nodes", exact: true })).toBeVisible()

  await page.getByTestId("leave-fleet").click()
  await expect(page.getByTestId("fleet")).toHaveCount(0)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  await expect.poll(() => path(page)).toBe("/")
})

test("a node's address opens its overview, survives a reload, and the picker keeps the section", async ({ page }) => {
  await signIn(page)
  await page.goto("/nodes/self")
  await expect.poll(() => path(page)).toBe("/nodes/self/overview")
  const main = page.getByRole("main")
  await expect(main.getByTestId("hub-details")).toBeVisible()

  await page.goto("/nodes/self/accounts")
  await expect(main.getByTestId("node-accounts")).toBeVisible()
  await page.reload()
  await expect(main.getByTestId("node-accounts")).toBeVisible()
  await expect(page.getByTestId("node-section-accounts")).toHaveAttribute("aria-current", "page")

  await page.getByTestId("node-picker").click()
  await page.getByRole("option").first().click()
  await expect.poll(() => path(page)).toBe("/nodes/self/accounts")

  await page.goto("/nodes/missing-node/overview")
  await expect(main.getByTestId("no-such-node")).toBeVisible()

  await page.goto("/hub/devices")
  await expect(main.getByRole("heading", { level: 1, name: "Devices", exact: true })).toBeVisible()
  await expect(main.getByTestId("device-row").first()).toBeVisible()
})
