import { test, expect, type Locator, type Page, type Route, type TestInfo } from "@playwright/test"
import type { ChildProcess } from "node:child_process"
import { join } from "node:path"

import { selectAllTemplates } from "../client/src/computers/bulk"
import { mirroredOn, mirrorOf, type TransferJob } from "../client/src/computers/transfers"
import { linkNode, nodeMachine, runtime, signIn, stop } from "./linked-machine"
import { selectionAction } from "./menus"
import { openServerPage } from "./settings"

const COMPUTERS_PAGE = "/hub/computers"
const DEVICE_TOKEN = "caudra-device-token"
const SELF = "self"
const RELEASE_BUILD = /[\\/]release[\\/]/
const PHONE = "phone"
/** The image a template is made from, which the in-memory machine holds already: `TEMPLATE_BASE` in the link tests. */
const TEMPLATE_BASE = "desktop-ubuntu"
const TEMPLATE_PROTOCOL = 1
const TEMPLATE_SIZE = { cpus: 2, memory_mib: 4096, disk_gib: 16 }
const HOME_GIB = 8
/** The job the hub's transfer routes answer once they are routed here, which no real transfer would name. */
const FAKE_JOB = "xfr_e2e"
const TRANSFERS_ROUTE = /\/api\/computers\/_transfers(\/xfr_e2e[^?]*)?(\?.*)?$/
const GIB = 1024 ** 3
const MIB = 1024 ** 2
/** How long a routed status read holds before it answers, as the hub's long poll does. */
const POLL_HOLD_MS = 300
const TRANSFER_TIMEOUT = 60_000

interface Listed {
  name: string
  id: string
}

const machine = (page: Page, node: string) => page.locator(`[data-testid="computers-machine"][data-node="${node}"]`)
const row = (scope: Locator, name: string) => scope.locator(`[data-testid="computer-row"][data-computer="${name}"]`)
const templatesOn = (page: Page, node: string) => page.locator(`[data-testid="templates-machine"][data-node="${node}"]`)
const templateRow = (page: Page, node: string, name: string) => templatesOn(page, node).locator(`[data-testid="template-row"][data-template="${name}"]`)

async function shot(page: Page, state: string, testInfo: TestInfo) {
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${testInfo.project.name}-transfers-${state}.png`), animations: "disabled" })
}

/** Calls the API at `path` as the signed-in browser, which `/api` writes need, and answers the JSON reply. */
async function call<T>(page: Page, method: string, path: string, body?: unknown): Promise<T> {
  return page.evaluate(async ([key, method, path, body]) => {
    const headers = { Authorization: `Bearer ${localStorage.getItem(key)}`, "Content-Type": "application/json" }
    const reply = await fetch(path, { method, headers, ...(body === undefined ? {} : { body: JSON.stringify(body) }) })
    if (!reply.ok) throw new Error(`${method} ${path}: ${reply.status} ${await reply.text()}`)
    return reply.status === 204 ? null : reply.json()
  }, [DEVICE_TOKEN, method, path, body] as const) as Promise<T>
}

const computersOn = (node: string) => `/api/n/${node}/computers`

/** Installs the kernel on `node` and creates computers `names` there from its first image. */
async function createOn(page: Page, node: string, names: string[]) {
  await call(page, "POST", `${computersOn(node)}/runtime/install`, { consent: true })
  await expect.poll(async () => (await call<{ installed: boolean }>(page, "GET", `${computersOn(node)}/runtime`)).installed).toBe(true)
  const [image] = await call<{ id: string }[]>(page, "GET", `${computersOn(node)}/images`)
  for (const name of names) await call(page, "POST", computersOn(node), { name, image: image!.id })
}

/** Makes template `name` on the hub, publishes its first version, and links computer `follower` to it, as the template
 * page and its dialogs would. */
async function publishTemplate(page: Page, name: string, follower: string) {
  const templates = `${computersOn(SELF)}/_templates`
  const send = <T,>(body: object) => call<T>(page, "POST", templates, { protocol: TEMPLATE_PROTOCOL, ...body })
  const revision = async () => (await call<{ templates: { name: string; revision: number }[] }>(page, "GET", templates)).templates.find((template) => template.name === name)!.revision
  const images = await call<{ id: string; local_digest: string | null }[]>(page, "GET", `${computersOn(SELF)}/images`)
  const base = images.find((image) => image.id === TEMPLATE_BASE)!
  const draft = await send<{ computer: Listed }>({ action: "draft", name, image: base.id, digest: base.local_digest, home_gib: HOME_GIB, size: TEMPLATE_SIZE })
  const id = draft.computer.id
  await call(page, "POST", `${computersOn(SELF)}/${name}/stop`)
  const { system } = await send<{ system: number }>({ action: "seal", template: id, revision: await revision() })
  const preview = await send<{ computer: Listed }>({ action: "preview", template: id, revision: await revision(), system })
  await call(page, "DELETE", `${computersOn(SELF)}/${preview.computer.name}?stop=true`)
  await send({ action: "publish", template: id, revision: await revision(), system, notes: "" })
  await send({ action: "link", name: follower, template: id, version: 1, follow: true, home_gib: HOME_GIB, size: TEMPLATE_SIZE })
}

/** Picks `node` in the review's machine list when it asks, and waits for the review of what goes there. */
async function review(page: Page, node: string): Promise<Locator> {
  const sheet = page.getByTestId("transfer-sheet")
  const choice = sheet.locator(`[data-testid="transfer-machine"][data-node="${node}"][data-usable="true"]`)
  const start = sheet.getByTestId("transfer-start")
  await expect(choice.or(start)).toBeVisible({ timeout: TRANSFER_TIMEOUT })
  if (await choice.isVisible()) await choice.click()
  await expect(start).toBeEnabled({ timeout: TRANSFER_TIMEOUT })
  return sheet
}

/** Waits for the transfer to end with each of `rows` in its state, then leaves the dialog. */
async function finish(page: Page, rows: Record<string, string>) {
  const dialog = page.getByTestId("transfer-dialog")
  for (const [name, state] of Object.entries(rows)) {
    await expect(dialog.locator(`[data-testid="transfer-row"][data-computer="${name}"]`)).toHaveAttribute("data-state", state, { timeout: TRANSFER_TIMEOUT })
  }
  await dialog.getByTestId("transfer-done").click()
  await expect(dialog).toBeHidden()
}

function fakeItem(computer: Listed, change: Partial<TransferJob["items"][number]> = {}): TransferJob["items"][number] {
  return { node: SELF, id: computer.id, name: computer.name, proposed_name: computer.name, dependency: false, phase: "preparing", result: null, ...change }
}

/** The hub's transfer routes for one job that sends its first row slowly and waits on its second until a person cancels
 * them. Each cancel it was sent lands in `cancelled`. */
function slowTransfer(to: string, computers: [Listed, Listed]) {
  const cancelled: string[] = []
  let job: TransferJob = {
    job: FAKE_JOB, to, mode: "move", done: false, recovering: null, seq: 1,
    items: [fakeItem(computers[0], { phase: "sending", bytes: 200 * MIB, total: GIB, rate: 410 * MIB }), fakeItem(computers[1])],
  }
  const change = (next: Partial<TransferJob>) => {
    job = { ...job, ...next, seq: job.seq + 1 }
  }
  const handle = async (route: Route) => {
    const request = route.request()
    const path = new URL(request.url()).pathname
    if (request.method() === "DELETE") {
      cancelled.push(path)
      const item = path.match(/\/items\/(\d+)$/)?.[1]
      const items = job.items.map((entry, index) => (item === undefined || Number(item) === index) && entry.result === null ? { ...entry, result: { status: "cancelled" as const } } : entry)
      change({ items, done: items.every((entry) => entry.result !== null) })
      return route.fulfill({ json: job })
    }
    if (path.endsWith(FAKE_JOB)) {
      await new Promise((resolve) => setTimeout(resolve, POLL_HOLD_MS))
      return route.fulfill({ json: job })
    }
    if (request.method() === "POST") return route.fulfill({ json: job })
    return route.fulfill({ json: { job, settlements: [] } })
  }
  return { cancelled, handle }
}

/** A person moves computers between two machines, renaming one that would clash, copies one back, cancels a slow move,
 * and moves a linked computer whose template the other machine mirrors first. The machines run the in-memory computers
 * `CAUDRA_COMPUTERS_FAKE` turns on, which only a debug build has. */
test("a person moves and copies computers between machines and the template they follow", async ({ page }, testInfo) => {
  test.setTimeout(240_000)
  const hub = await runtime()
  test.skip(RELEASE_BUILD.test(hub.binary), "a release build runs no in-memory computers")
  const project = testInfo.project.name
  const phone = project === PHONE
  const label = `e2e-web-2-${project}`
  const first = `mv-a-${project}`
  const second = `mv-b-${project}`
  const renamed = `moved-a-${project}`
  const kept = `keep-${project}`
  const template = `tpl-${project}`
  const follower = `follow-${project}`
  const hubComputers = [first, second, kept, follower, renamed]
  const box = await nodeMachine(hub, `transfers-${project}`)
  let node: ChildProcess | undefined
  let id: string | undefined
  try {
    await signIn(page, hub)
    await openServerPage(page, "nodes")
    const linked = await linkNode(page, hub, box, label)
    node = linked.node
    id = linked.id
    await createOn(page, SELF, [first, second])
    await createOn(page, id, [first, kept])
    await publishTemplate(page, template, follower)
    await page.goto(COMPUTERS_PAGE)
    const here = machine(page, SELF)
    const there = machine(page, id)
    for (const name of [first, second]) await expect(row(here, name).getByTestId("computer-state")).toHaveAttribute("data-state", "running")
    await expect(row(here, follower)).toBeVisible()
    for (const name of [first, kept]) await expect(row(there, name).getByTestId("computer-state")).toHaveAttribute("data-state", "running")
    const hubLabel = (await here.getByTestId("computers-machine-heading").innerText()).trim()
    const bar = page.getByRole("toolbar", { name: "Selected computers" })
    const summary = bar.getByTestId("computers-bulk-summary")

    await test.step("one selection spans machines, and Escape leaves it", async () => {
      await row(here, first).getByTestId("computer-select").click()
      await row(there, kept).getByTestId("computer-select").click()
      await expect(summary).toHaveText("2 computers on 2 machines")
      await shot(page, "selection", testInfo)
      await row(there, kept).getByTestId("computer-select").focus()
      await page.keyboard.press("Escape")
      await expect(bar).toBeHidden()
      if (!phone) {
        await row(there, first).getByTestId("computer-select").focus()
        await page.keyboard.press("ControlOrMeta+a")
        await expect(summary).toHaveText("2 selected")
        await expect(row(here, first).getByTestId("computer-select")).not.toBeChecked()
        await page.keyboard.press("Escape")
        await expect(bar).toBeHidden()
      }
    })

    if (!phone) {
      await test.step("dropping a card on another machine's heading opens a move there", async () => {
        await row(here, second).dragTo(there.getByTestId("computers-machine-heading"))
        const sheet = await review(page, id!)
        await expect(sheet.getByTestId("transfer-start")).toHaveText(`Move 1 computer to ${label}`)
        await page.keyboard.press("Escape")
        await expect(sheet).toBeHidden()
      })
    }

    await test.step("moving two computers renames the one whose name the machine has", async () => {
      await row(here, first).getByTestId("computer-select").click()
      if (phone) await row(here, second).getByTestId("computer-select").click()
      else await row(here, second).getByTestId("computer-select").click({ modifiers: ["Shift"] })
      await expect(summary).toHaveText("2 selected")
      await selectionAction(page, "computers-bulk-move")
      const sheet = await review(page, id!)
      const clash = sheet.locator(`[data-testid="transfer-item"][data-computer="${first}"]`)
      await expect(clash.getByTestId("transfer-name")).toBeVisible()
      await expect(sheet.locator(`[data-testid="transfer-item"][data-computer="${second}"]`).getByTestId("transfer-name")).toHaveCount(0)
      await clash.getByTestId("transfer-name").fill("2bad")
      await expect(sheet.getByTestId("transfer-start")).toBeDisabled()
      await clash.getByTestId("transfer-name").fill(renamed)
      await expect(sheet.getByTestId("transfer-start")).toHaveText(`Move 2 computers to ${label}`)
      await shot(page, "review", testInfo)
      await sheet.getByTestId("transfer-start").click()
      await finish(page, { [first]: "moved", [second]: "moved" })
      await expect(row(there, renamed)).toBeVisible()
      await expect(row(there, second)).toBeVisible()
      await expect(row(here, first)).toHaveCount(0)
      await expect(row(here, second)).toHaveCount(0)
      await expect(bar).toBeHidden()
    })

    await test.step("copying a computer leaves it where it was", async () => {
      await row(there, kept).getByTestId("computer-select").click()
      await selectionAction(page, "computers-bulk-copy")
      const sheet = await review(page, SELF)
      await expect(sheet.getByTestId("transfer-start")).toHaveText(`Copy 1 computer to ${hubLabel}`)
      await sheet.getByTestId("transfer-start").click()
      await finish(page, { [kept]: "copied" })
      await expect(row(here, kept)).toBeVisible()
      await expect(row(there, kept)).toBeVisible()
    })

    await test.step("a slow move shows its progress, closes to a pill, and cancels row by row", async () => {
      const listed = await call<Listed[]>(page, "GET", computersOn(SELF))
      const of = (name: string) => listed.find((computer) => computer.name === name)!
      const routed = slowTransfer(id!, [of(follower), of(kept)])
      await page.route(TRANSFERS_ROUTE, routed.handle)
      try {
        await row(here, follower).getByTestId("computer-select").click()
        await row(here, kept).getByTestId("computer-select").click()
        await selectionAction(page, "computers-bulk-move")
        const sheet = await review(page, id!)
        await sheet.getByTestId("transfer-start").click()
        const dialog = page.getByTestId("transfer-dialog")
        await expect(dialog).toContainText(`Moving 2 items to ${label}`)
        await expect(row(here, follower).getByTestId("computer-transfer")).toHaveText(`Moving to ${label}…`)
        await shot(page, "progress", testInfo)
        await dialog.getByTestId("transfer-hide").click()
        const pill = page.getByTestId("transfer-pill")
        await expect(pill).toHaveText("Moving 1 of 2 · 410 MB/s")
        await pill.click()
        await dialog.locator(`[data-testid="transfer-row"][data-computer="${follower}"]`).getByTestId("transfer-cancel-item").click()
        await expect(dialog.locator(`[data-testid="transfer-row"][data-computer="${follower}"]`)).toHaveAttribute("data-state", "cancelled")
        await dialog.getByTestId("transfer-cancel-all").click()
        await finish(page, { [kept]: "cancelled" })
        expect(routed.cancelled).toEqual([`/api/computers/_transfers/${FAKE_JOB}/items/0`, `/api/computers/_transfers/${FAKE_JOB}`])
        await expect(pill).toBeHidden()
      } finally {
        await page.unrouteAll({ behavior: "ignoreErrors" })
      }
    })

    await test.step("moving a linked computer installs its template's mirror first", async () => {
      for (const name of [first, renamed, second, kept]) await call(page, "POST", `${computersOn(id!)}/${name}/stop`)
      await row(here, follower).getByTestId("computer-select").click()
      await selectionAction(page, "computers-bulk-move")
      const sheet = await review(page, id!)
      await expect(sheet.getByTestId("transfer-dependencies").locator(`[data-testid="transfer-mirror"][data-template="${template}"]`)).toContainText("v1")
      await shot(page, "mirror-first", testInfo)
      await sheet.getByTestId("transfer-start").click()
      await finish(page, { [template]: "copied", [follower]: "moved" })
      await expect(row(there, follower)).toBeVisible()
    })

    await test.step("the template names its home and mirrors, and the mirror points home", async () => {
      await page.getByTestId("computers-tab-templates").click()
      const home = templateRow(page, SELF, template)
      await expect(home.getByTestId("template-home")).toContainText(mirroredOn([label]))
      await expect(home.locator(`[data-testid="template-mirror"][data-node="${id}"]`)).toHaveAttribute("data-label", "Synced v1")
      const mirror = templateRow(page, id!, template)
      await expect(mirror).toHaveAttribute("data-source", "mirror")
      await expect(mirror).toContainText(mirrorOf(template, hubLabel))
      await expect(mirror.getByTestId("template-select")).toHaveCount(0)
      await expect(templatesOn(page, id!).getByTestId("templates-select-all")).toHaveCount(0)
      const all = templatesOn(page, SELF).getByRole("checkbox", { name: selectAllTemplates(hubLabel) })
      await all.click()
      await expect(home.getByTestId("template-select")).toBeChecked()
      await expect(page.getByTestId("templates-bulk-summary")).toBeVisible()
      await all.click()
      await expect(home.getByTestId("template-select")).not.toBeChecked()
      await expect(page.getByTestId("templates-bulk-summary")).toBeHidden()
      await shot(page, "mirrors", testInfo)
      await home.getByTestId("template-menu").click()
      await page.getByRole("menuitem").and(page.getByTestId("template-sync")).click()
      await expect(home.locator(`[data-testid="template-mirror"][data-node="${id}"]`)).toHaveAttribute("data-label", "Synced v1")
      await mirror.getByTestId("template-open-home").click()
      await expect(page).toHaveURL(/\/templates\//)
    })
  } finally {
    if (await page.evaluate((key) => localStorage.getItem(key) !== null, DEVICE_TOKEN).catch(() => false)) {
      for (const name of hubComputers) await call(page, "DELETE", `${computersOn(SELF)}/${name}?stop=true`).catch(() => undefined)
      if (id) await call(page, "DELETE", `/api/nodes/${encodeURIComponent(id)}`).catch(() => undefined)
    }
    await stop(node)
  }
})
