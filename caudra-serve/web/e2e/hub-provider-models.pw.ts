import { expect, test, type Page } from "@playwright/test"
import type { ChildProcess } from "node:child_process"
import { readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"

import { P } from "../client/src/providers/text"
import { linkNode, nodeMachine, runtime, signIn, stop } from "./linked-machine"
import { openServerPage } from "./settings"

const NODE_TIMEOUT = 30_000
const BASE_URL = "https://gateway.example.com/v1"
const API_KEY = "e2e-lent-models-key"

/** Allows the scripted model the node starts on and every model of `slug`. */
const nodeConfig = (slug: string) =>
  `version = 7\n[provider]\ndefault_model = "scripted/scripted"\nallowed_models = ["scripted/*", "${slug}/*"]\n[models]\nrefresh = false\n[telemetry]\nenabled = false\n[link]\nauto_local = false\n`

/** Checks or clears every account of `provider` the hub lends `node`, and saves. */
async function lend(page: Page, node: string, provider: string, on: boolean) {
  await page.goto(`/nodes/${node}/providers`)
  await page.locator(`[data-provider-account^="${provider}/"]`).setChecked(on)
  await page.getByTestId("save-hub-provider-accounts").click()
  await expect(page.getByTestId("node-hub-provider-accounts-saved")).toBeVisible()
}

test("a model of a provider the hub lends a running node shows in the model search of a session there", async ({ page }, info) => {
  test.setTimeout(180_000)
  const phone = info.project.name.startsWith("phone")
  const hub = await runtime()
  const machine = await nodeMachine(hub, `lent-models-${info.project.name}`)
  const label = `lent models box ${info.project.name}`
  const model = `lent-model-${info.project.name}`
  const file = join(hub.env.XDG_CONFIG_HOME!, hub.env.CAUDRA_NAMESPACE!, "providers.toml")
  const original = await readFile(file, "utf8")
  const sidebar = page.getByRole("dialog", { name: "Sidebar", exact: true })
  let box: ChildProcess | undefined
  try {
    await signIn(page, hub)
    await page.goto("/hub/providers")
    await page.getByTestId("hub-add-provider").click()
    await page.getByTestId("provider-name").fill(`E2E lent models ${info.project.name}`)
    await page.getByTestId("provider-base-url").fill(BASE_URL)
    await page.getByTestId("provider-models").fill(model)
    await page.getByTestId("provider-key").fill(API_KEY)
    const created = page.waitForResponse((r) => r.url().endsWith("/api/hub-provider-accounts/providers") && r.request().method() === "POST")
    await page.getByTestId("provider-save").click()
    const slug = (await (await created).json()).provider as string
    await expect(page.locator(`[data-provider="${slug}"]`).first()).toBeVisible()
    await writeFile(join(machine.env.XDG_CONFIG_HOME!, machine.env.CAUDRA_NAMESPACE!, "caudra.toml"), nodeConfig(slug))

    await page.goto("/")
    await expect(page.getByTestId("new-session-flow").filter({ visible: true })).toBeVisible()
    await openServerPage(page, "nodes")
    const linked = await linkNode(page, hub, machine, label)
    box = linked.node
    await lend(page, linked.id, slug, true)

    await page.goto("/")
    if (phone && await sidebar.isVisible()) await page.keyboard.press("Escape")
    const flow = page.getByTestId("new-session-flow").filter({ visible: true })
    const chip = flow.getByTestId("place-chip")
    await expect(chip).toBeVisible()
    if ((await chip.getAttribute("aria-expanded")) !== "true") await chip.click()
    await flow.getByRole("combobox", { name: "Machine", exact: true }).selectOption(linked.id)
    const project = flow.getByRole("combobox", { name: "Project", exact: true })
    await expect(project.getByRole("option", { name: machine.root, exact: true })).toBeAttached()
    await project.selectOption({ label: machine.root })
    await flow.getByTestId("use-place").click()
    await expect(chip).toContainText(label)
    await flow.getByTestId("new-session").click()
    await expect(page.getByTestId("prompt")).toBeVisible()

    if (phone) await page.getByRole("button", { name: "Session settings", exact: true }).click()
    await page.getByRole("button", { name: "Model", exact: true }).click()
    const picker = page.getByRole("dialog", { name: "Choose a model" })
    await picker.getByRole("textbox", { name: "Search models" }).fill(model)
    await expect(picker.getByRole("list", { name: "Models", exact: true })).toContainText(model, { timeout: NODE_TIMEOUT })
    await page.keyboard.press("Escape")

    await lend(page, linked.id, slug, false)
    await page.goto("/hub/providers")
    await page.locator(`[data-provider="${slug}"]`).getByRole("button", { name: P.delete, exact: true }).click()
    const deletion = page.getByRole("dialog")
    await deletion.getByRole("checkbox", { name: P.deleteProviderAccounts }).check()
    await deletion.getByRole("button", { name: P.delete, exact: true }).click()
    await expect(page.locator(`[data-provider="${slug}"]`)).toHaveCount(0)
  } finally {
    await stop(box)
    await writeFile(file, original)
  }
})
