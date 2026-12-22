import { test, expect, type Page, type Route, type TestInfo } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { promisify } from "node:util"

import { LATEST_SHOWN, resetDetail, STOP_AND_RESET, STOP_AND_SEAL } from "../client/src/computers/templates"

const COMPUTERS_PAGE = "/hub/computers"
const DEVICE_TOKEN = "caudra-device-token"
const TEMPLATES = "/api/n/self/computers/_templates"
const COMPUTERS = "/api/n/self/computers"
const RELEASE_BUILD = /[\\/]release[\\/]/
const NOTES = "Adds the e2e tools"
const REASON_CHANGED = "changed"

interface Runtime {
  binary: string
  env: Record<string, string>
  project: string
}

interface Template {
  id: string
  name: string
  revision: number
  systems: { id: number }[]
}

interface Listed {
  name: string
  id: string
  lifecycle?: { template: string | null; system: number | null; boot: number } | null
}

const runtimeOf = async (): Promise<Runtime> => JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))

async function signIn(page: Page, runtime: Runtime) {
  const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await page.waitForFunction((key) => localStorage.getItem(key) !== null, DEVICE_TOKEN)
}

async function shot(page: Page, state: string, testInfo: TestInfo) {
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS ?? tmpdir(), `${testInfo.project.name}-templates-${state}.png`), animations: "disabled" })
}

const version = (page: Page, number: number) => page.locator(`[data-testid="template-version"][data-version="${number}"]`)

/** Sends each template change one revision behind, as when another device changed the template a moment before, so the
 * node refuses it as changed. */
async function stale(route: Route) {
  const request = route.request()
  if (request.method() !== "POST") return route.fallback()
  const body = request.postDataJSON() as { revision: number }
  await route.continue({ postData: JSON.stringify({ ...body, revision: body.revision - 1 }) })
}

async function installKernel(page: Page) {
  const runtimeCard = page.getByTestId("computers-runtime")
  await expect(runtimeCard.or(page.locator('[data-testid="computer-new"]:enabled'))).toBeVisible()
  if (await runtimeCard.isVisible()) {
    await page.getByTestId("computers-download-kernel").click()
    await expect(runtimeCard).toBeHidden()
  }
}

/** Removes template `name` in the order the node allows: the previews and linked computers that hold its systems, its
 * systems newest first since a newer one may be built on an older one, then its draft, so a failed run leaves nothing for
 * the next project. */
async function removeTemplate(page: Page, name: string) {
  await page.evaluate(async ([key, templates, computers, name]) => {
    const headers = { Authorization: `Bearer ${localStorage.getItem(key)}`, "Content-Type": "application/json" }
    const read = async <T,>(path: string) => (await (await fetch(path, { headers })).json()) as T
    const current = async () => (await read<{ templates: Template[] }>(templates)).templates.find((candidate) => candidate.name === name)
    const remove = (computer: Listed) => fetch(`${computers}/${computer.name}?stop=true${computer.lifecycle ? `&id=${computer.id}&boot=${computer.lifecycle.boot}` : ""}`, { method: "DELETE", headers })
    const first = await current()
    if (!first) return
    const listed = await read<Listed[]>(computers)
    const systems = new Set(first.systems.map((system) => system.id))
    const from = (computer: Listed) => computer.id !== first.id && (computer.lifecycle?.template === first.id || systems.has(computer.lifecycle?.system ?? -1))
    for (const computer of listed.filter(from)) await remove(computer)
    for (let pass = 0; pass <= first.systems.length; pass++) {
      const template = await current()
      if (!template || template.systems.length === 0) break
      let { revision } = template
      for (const system of template.systems.toSorted((left, right) => right.id - left.id)) {
        const answer = await fetch(templates, { method: "POST", headers, body: JSON.stringify({ protocol: 1, action: "retire", template: template.id, revision, system: system.id }) })
        if (answer.ok) revision = (await answer.json() as { revision: number }).revision
      }
    }
    const draft = listed.find((candidate) => candidate.id === first.id)
    if (draft) await remove(draft)
  }, [DEVICE_TOKEN, TEMPLATES, COMPUTERS, name] as const)
}

/** A person makes a template, seals its draft, tries the candidate in a preview, publishes it, starts a linked computer
 * from it, and is told what stopping that computer resets. The server runs the in-memory computers
 * `CAUDRA_COMPUTERS_FAKE` turns on, which only a debug build has. */
test("a person makes a template, publishes a tried version and links a computer to it", async ({ page }, testInfo) => {
  const runtime = await runtimeOf()
  test.skip(RELEASE_BUILD.test(runtime.binary), "a release build runs no in-memory computers")
  const name = `e2e-tpl-${testInfo.project.name}`
  const linked = `e2e-linked-${testInfo.project.name}`
  await signIn(page, runtime)
  try {
    await page.goto(COMPUTERS_PAGE)
    await installKernel(page)
    await page.getByTestId("computers-tab-templates").click()
    await expect(page.getByTestId("templates-empty").or(page.getByTestId("templates"))).toBeVisible()
    await shot(page, "list", testInfo)
    await page.getByTestId("template-new").click()
    const dialog = page.getByTestId("template-new-dialog")
    await dialog.getByTestId("template-new-name").fill(name)
    await dialog.getByTestId("template-size-memory").fill("0.5")
    await expect(dialog.getByTestId("template-new-base")).toBeVisible()
    await shot(page, "new", testInfo)
    await dialog.getByTestId("template-new-submit").click()
    await expect(page).toHaveURL(/\/templates\//)
    const templatePage = page.url()
    const draftRow = page.getByTestId("template-draft").getByTestId("computer-row")
    await expect(draftRow.getByTestId("computer-state")).toHaveAttribute("data-state", "running")
    await expect(page.getByTestId("computer-draft-notice")).toBeVisible()
    await shot(page, "draft", testInfo)

    await page.getByTestId("template-seal").click()
    await expect(page.getByTestId("template-seal-confirm")).toHaveText(STOP_AND_SEAL)
    await page.getByTestId("template-seal-confirm").click()
    const candidate = page.getByTestId("template-candidate").first()
    await expect(candidate.getByTestId("template-system-state")).toHaveAttribute("data-state", "candidate")

    await candidate.getByTestId("template-preview").click()
    await page.waitForURL((url) => url.href !== templatePage)
    await expect(page.getByTestId("computer-preview-notice").or(page.getByTestId("computer-left")).first()).toBeVisible()
    await page.goto(templatePage)
    await expect(candidate.getByTestId("template-system-state")).toHaveAttribute("data-state", "tested")
    await expect(page.getByTestId("template-previews").getByTestId("computer-left")).toBeVisible()

    await candidate.getByTestId("template-publish").click()
    const publish = page.getByTestId("template-publish-dialog")
    await publish.getByTestId("template-publish-notes").fill(NOTES)
    await publish.getByTestId("template-publish-view-home").click()
    await expect(page.getByTestId("initial-home-entries")).toBeVisible()
    await page.keyboard.press("Escape")
    await expect(publish.getByTestId("template-publish-home-summary")).toContainText("2 files listed")
    await expect(publish.getByTestId("template-publish-notes")).toHaveValue(NOTES)
    await shot(page, "publish", testInfo)
    await page.route(TEMPLATES, stale)
    await publish.getByTestId("template-publish-submit").click()
    const failed = publish.getByTestId("template-publish-failed")
    await expect(failed).toHaveAttribute("data-reason", REASON_CHANGED)
    await expect(failed).toContainText(LATEST_SHOWN)
    await shot(page, "publish-conflict", testInfo)
    await page.unroute(TEMPLATES, stale)
    await publish.getByTestId("template-publish-submit").click()
    await expect(publish).toBeHidden()
    await expect(version(page, 1).getByTestId("template-current")).toBeVisible()

    await page.goto(`${COMPUTERS_PAGE}?create=true`)
    const create = page.getByTestId("computer-create-dialog")
    await create.getByTestId("computer-create-source").click()
    await page.getByTestId("computer-create-template").filter({ hasText: name }).click()
    await expect(create.getByTestId("computer-create-linked-version")).toBeVisible()
    await expect(create.getByTestId("template-size-memory")).toHaveValue("0.5")
    await expect(create.getByTestId("computer-create-image")).toBeHidden()
    await shot(page, "create-linked", testInfo)
    await page.keyboard.press("Escape")
    await expect(create).toBeHidden()
    await page.goto(templatePage)

    await page.getByTestId("template-link").click()
    const link = page.getByTestId("template-link-dialog")
    await link.getByTestId("template-link-name").fill(linked)
    await expect(link.getByTestId("disposable-network-mode")).toHaveText("Offline")
    await link.getByTestId("disposable-network").click()
    await link.getByTestId("firewall-preset-ubuntu").click()
    await expect(link.getByTestId("template-link-submit")).toBeDisabled()
    await link.getByTestId("disposable-network-consent").click()
    await link.getByTestId("template-link-submit").click()
    const linkedRow = page.getByTestId("template-linked").locator(`[data-computer="${linked}"]`)
    await expect(linkedRow.getByTestId("computer-state")).toHaveAttribute("data-state", "running")
    await expect(linkedRow.getByTestId("computer-firewall")).toContainText("Restricted · 6")
    await shot(page, "template", testInfo)
    await expect(version(page, 1).getByTestId("template-blocked")).toBeVisible()
    await version(page, 1).getByTestId("template-version-menu").click()
    await expect(page.getByTestId("template-delete-version")).toHaveAttribute("aria-disabled", "true")
    await page.keyboard.press("Escape")

    await linkedRow.getByTestId("computer-stop").click()
    const reset = page.getByTestId("computer-reset-confirm")
    await expect(reset).toHaveText(STOP_AND_RESET)
    await expect(page.getByRole("alertdialog")).toContainText(resetDetail(1))
    await shot(page, "reset", testInfo)
    await reset.click()
    await expect(linkedRow.getByTestId("computer-state")).toHaveAttribute("data-state", "stopped")
  } finally {
    await removeTemplate(page, name)
  }
})
