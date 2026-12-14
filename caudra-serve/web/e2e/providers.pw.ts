import { expect, test } from "@playwright/test"
import type { ChildProcess } from "node:child_process"
import { readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"

import { fieldLabel, keyStatus, P } from "../client/src/providers/text"
import type { Providers } from "../client/src/providers/api"
import { linkNode, nodeMachine, runtime, signIn, stop } from "./linked-machine"
import { openServerPage } from "./settings"

const COMMENT = "# Keep this context limit with the deployment notes."
const REFERENCE = "{env:CAUDRA_E2E_PROVIDER_KEY}"

test("the form writes a key reference, shows it as written, and then writes no key", async ({ page }, info) => {
  const hub = await runtime()
  const file = join(hub.env.XDG_CONFIG_HOME!, hub.env.CAUDRA_NAMESPACE!, "providers.toml")
  const original = await readFile(file, "utf8")
  const slug = `e2e-provider-key-${info.project.name}`
  try {
    await writeFile(file, `${original}\n[${slug}]\nprotocol = "openai"\nbase_url = "https://gateway.example.com/v1"\napi_key = "sk-e2e-provider-key-canary"\ndiscover_models = false\n`)
    await signIn(page, hub)
    await page.goto("/nodes/self/providers")
    const row = page.locator(`[data-provider="${slug}"]`)
    const editor = page.getByTestId("provider-editor")
    const save = async () => {
      await editor.getByRole("button", { name: P.save, exact: true }).click()
      await expect(editor).toHaveCount(0)
    }
    await row.getByRole("button", { name: P.edit, exact: true }).click()
    const key = editor.getByLabel(fieldLabel("api_key"), { exact: true })
    await key.fill(REFERENCE)
    await expect(key).toHaveAttribute("type", "text")
    await save()
    await expect.poll(() => readFile(file, "utf8")).toContain(`api_key = "${REFERENCE}"`)

    await row.getByRole("button", { name: P.edit, exact: true }).click()
    await expect(editor).toContainText(keyStatus("reference", REFERENCE))
    await editor.getByRole("button", { name: P.noKey, exact: true }).click()
    await expect(editor).toContainText(P.noKeySaved)
    await save()
    await expect.poll(() => readFile(file, "utf8")).toMatch(new RegExp(`\\[${slug}\\][^[]*\\napi_key = ""\\n`))
    await row.getByRole("button", { name: P.edit, exact: true }).click()
    await expect(editor).toContainText(keyStatus("none"))
  } finally {
    await writeFile(file, original)
  }
})

test("the hub edits provider defaults and TOML, and cannot delete a provider lent to a linked node", async ({ page }, info) => {
  test.setTimeout(180_000)
  const hub = await runtime()
  const machine = await nodeMachine(hub, `providers-${info.project.name}`)
  const label = `providers box ${info.project.name}`
  const file = join(hub.env.XDG_CONFIG_HOME!, hub.env.CAUDRA_NAMESPACE!, "providers.toml")
  const original = await readFile(file, "utf8")
  let box: ChildProcess | undefined
  try {
    await signIn(page, hub)
    await openServerPage(page, "nodes")
    const linked = await linkNode(page, hub, machine, label)
    box = linked.node
    await page.goto("/hub/providers")
    await page.getByTestId("hub-add-provider").click()
    await page.getByTestId("provider-name").fill(`E2E gateway ${info.project.name}`)
    await page.getByTestId("provider-base-url").fill("https://gateway.example.com/v1")
    await page.getByTestId("provider-models").fill("example-model")
    await page.getByTestId("provider-key").fill("e2e-provider-test-key")
    const created = page.waitForResponse((r) => r.url().endsWith("/api/hub-provider-accounts/providers") && r.request().method() === "POST")
    await page.getByTestId("provider-save").click()
    const { provider: slug } = await (await created).json()
    const row = page.locator(`[data-provider="${slug}"]`)
    await expect(row.getByRole("button", { name: P.options })).toBeVisible()
    const editor = page.getByTestId("provider-editor")
    await row.getByRole("button", { name: P.options }).click()
    await editor.getByLabel(fieldLabel("context_window"), { exact: true }).fill("65536")
    await editor.getByRole("button", { name: P.save, exact: true }).click()
    await expect(editor).toHaveCount(0)
    const written = await readFile(file, "utf8")
    expect(written).toContain("context_window = 65536")
    await writeFile(file, written.replace(`[${slug}]`, `[${slug}]\n${COMMENT}`))

    await page.goto("about:blank")
    const listing = page.waitForResponse((response) => response.url().endsWith("/api/n/self/manage/providers") && response.request().method() === "GET")
    await page.goto("/nodes/self/providers")
    const { providers }: Providers = await (await listing).json()
    const text = providers.find((p) => p.slug === slug)!.toml!
    await row.getByRole("button", { name: P.edit, exact: true }).click()
    await editor.getByRole("tab", { name: P.toml }).click()
    const cm = editor.locator(".cm-content")
    await expect(cm).toContainText(COMMENT)
    await cm.click()
    await page.keyboard.press("ControlOrMeta+a")
    await page.keyboard.insertText(text.replace("65536", "98304"))
    await editor.getByRole("button", { name: P.save, exact: true }).click()
    await expect(editor).toHaveCount(0)
    const saved = await readFile(file, "utf8")
    expect(saved).toContain(COMMENT)
    expect(saved).toContain("context_window = 98304")

    const assign = async (on: boolean) => {
      await page.goto(`/nodes/${linked.id}/providers`)
      await page.locator(`[data-provider-account^="${slug}/"]`).setChecked(on)
      await page.getByTestId("save-hub-provider-accounts").click()
      await expect(page.getByTestId("node-hub-provider-accounts-saved")).toBeVisible()
    }
    await assign(true)
    await page.goto(`/nodes/${linked.id}/providers`)
    await expect(async () => { await page.reload(); await expect(row.getByRole("button", { name: P.view })).toBeVisible({ timeout: 2_000 }) }).toPass({ timeout: 30_000 })
    await row.getByRole("button", { name: P.view }).click()
    await expect(editor.getByLabel(fieldLabel("context_window"), { exact: true })).toHaveValue("98304")
    await page.goto("/hub/providers")
    await row.getByRole("button", { name: P.delete, exact: true }).click()
    const deletion = page.getByRole("dialog")
    await deletion.getByRole("checkbox", { name: P.deleteProviderAccounts }).check()
    await deletion.getByRole("button", { name: P.delete, exact: true }).click()
    await expect(deletion.getByRole("alert")).toContainText(label)
    await assign(false)
    await page.goto("/hub/providers")
    await row.getByRole("button", { name: P.delete, exact: true }).click()
    await deletion.getByRole("checkbox", { name: P.deleteProviderAccounts }).check()
    await deletion.getByRole("button", { name: P.delete, exact: true }).click()
    await expect(row).toHaveCount(0)
  } finally {
    await stop(box)
    await writeFile(file, original)
  }
})
