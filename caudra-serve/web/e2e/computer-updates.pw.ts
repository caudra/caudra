import { test, expect, type Page, type Route, type TestInfo } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { promisify } from "node:util"

import { ALREADY_RUNNING } from "../client/src/computers/bulk"
import { HIDE_LOG, LOG_EMPTY, logLabel, RUNNING_DRAFT_NOTE, SHOW_LOG, STOPPED_NOTE, UPDATE_PROTOCOL, UPDATES_ROUTE, type UpdateJob, type UpdatePlan } from "../client/src/computers/updates"
import { selectionAction } from "./menus"

const COMPUTERS_PAGE = "/hub/computers"
const DEVICE_TOKEN = "caudra-device-token"
const COMPUTERS = "/api/n/self/computers"
const UPDATES = `**${COMPUTERS}/${UPDATES_ROUTE}`
const RELEASE_BUILD = /[\\/]release[\\/]/
const CONFLICT = 409
const TEMPLATE = { id: "cmp_e2e_template", name: "e2e-template", template: true, running: false, linked: ["e2e-web-1"] }
const FOLLOWERS = [
  { id: "cmp_e2e_web_1", name: "e2e-web-1", boot: 3, running: true },
  { id: "cmp_e2e_web_2", name: "e2e-web-2", boot: 1, running: false },
]
const SKIPPED = { name: "e2e-scratch", reason: "Temporary computers are not updated." }
const UPGRADE_LINE = "Unpacking libc6 (2.39-0ubuntu8.4) over (2.39-0ubuntu8.3) ..."
const UPGRADE_FAILED = "The package upgrade failed (exit code 100). E: Could not get lock /var/lib/dpkg/lock-frontend"
const SCRIPT_WARNING = "The upgrade script 50-rea failed (exit code 1)."
/** What the first computer's upgrade printed while it ran, longer than the log's box, and then up to its end. */
const LIVE_LOG = [...Array.from({ length: 60 }, (_, index) => `Unpacking package ${index} ...`), UPGRADE_LINE, ""].join("\n")
const WHOLE_LOG = `${LIVE_LOG}${UPGRADE_FAILED}\n`
const RUNNING_ELSEWHERE = { error: "an update is running already. Wait for it to end or cancel it", reason: "invalid" }

interface Runtime {
  binary: string
  env: Record<string, string>
  project: string
}

interface Listed {
  name: string
  id: string
  state: string
  lifecycle?: { boot: number } | null
}

interface Sent {
  action: string
  names?: string[]
  job?: number
  after?: number
  targets?: { id: string; boot: number }[]
}

const runtimeOf = async (): Promise<Runtime> => JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))

async function signIn(page: Page, runtime: Runtime) {
  const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await page.waitForFunction((key) => localStorage.getItem(key) !== null, DEVICE_TOKEN)
}

async function shot(page: Page, state: string, testInfo: TestInfo) {
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS ?? tmpdir(), `${testInfo.project.name}-updates-${state}.png`), animations: "disabled" })
}

async function installKernel(page: Page) {
  const runtimeCard = page.getByTestId("computers-runtime")
  await expect(runtimeCard.or(page.locator('[data-testid="computer-new"]:enabled'))).toBeVisible()
  if (await runtimeCard.isVisible()) {
    await page.getByTestId("computers-download-kernel").click()
    await expect(runtimeCard).toBeHidden()
  }
}

/** Creates computers `names` from the first image the machine offers, as the browser signed in, and answers them as listed. */
async function create(page: Page, names: string[]): Promise<Listed[]> {
  return page.evaluate(async ([key, computers, names]) => {
    const headers = { Authorization: `Bearer ${localStorage.getItem(key)}`, "Content-Type": "application/json" }
    const [image] = (await (await fetch(`${computers}/images`, { headers })).json()) as { id: string }[]
    const created: Listed[] = []
    for (const name of names) created.push(await (await fetch(computers, { method: "POST", headers, body: JSON.stringify({ name, image: image!.id }) })).json() as Listed)
    return created
  }, [DEVICE_TOKEN, COMPUTERS, names] as const)
}

async function remove(page: Page, names: string[]) {
  await page.evaluate(async ([key, computers, names]) => {
    const headers = { Authorization: `Bearer ${localStorage.getItem(key)}` }
    for (const name of names) await fetch(`${computers}/${name}?stop=true`, { method: "DELETE", headers })
  }, [DEVICE_TOKEN, COMPUTERS, names] as const)
}

function job(finished: boolean, items: UpdateJob["items"]): UpdateJob {
  return { protocol: UPDATE_PROTOCOL, job: 7, finished, logs: true, items, skipped: [SKIPPED], nodes: [] }
}

/** The update route of a node that plans `plan`, runs the job through `jobs` one status read at a time, the last one from
 * then on, and refuses a start while `busy` runs instead. Every action it was sent lands in `sent`. */
function updates(plan: UpdatePlan, jobs: UpdateJob[], busy: UpdateJob | null = null) {
  const sent: Sent[] = []
  const handle = async (route: Route) => {
    const body = route.request().postDataJSON() as Sent
    sent.push(body)
    switch (body.action) {
      case "plan":
        return route.fulfill({ json: plan })
      case "start":
        return busy ? route.fulfill({ status: CONFLICT, json: RUNNING_ELSEWHERE }) : route.fulfill({ json: jobs[0] })
      case "list":
        return route.fulfill({ json: { jobs: busy && sent.some((earlier) => earlier.action === "start") ? [busy] : [] } })
      case "status":
        return route.fulfill({ json: jobs.length > 1 ? jobs.shift() : jobs[0] })
      case "log": {
        const printed = jobs.length > 1 ? LIVE_LOG : WHOLE_LOG
        return route.fulfill({ json: { from: body.after, next: printed.length, end: printed.length, text: printed.slice(body.after) } })
      }
      case "restart":
        return route.fulfill({ json: { results: body.targets!.map((target) => ({ id: target.id, error: null })) } })
      default:
        return route.fulfill({ json: jobs[0] })
    }
  }
  return { sent, handle }
}

const row = (page: Page, name: string) => page.locator(`[data-testid="computer-row"][data-computer="${name}"]`)

/** A person picks computers with their boxes, stops and starts them together, then updates them: the dialog first says
 * what the update does, then how each computer goes, and after it offers to restart the computers linked to the
 * template it published, none chosen at first. The node's update route is answered here, since in-memory computers
 * neither fail an upgrade nor publish a template. */
test("a person updates chosen computers and restarts a linked computer onto the new version", async ({ page }, testInfo) => {
  const runtime = await runtimeOf()
  test.skip(RELEASE_BUILD.test(runtime.binary), "a release build runs no in-memory computers")
  const names = [`e2e-upd-a-${testInfo.project.name}`, `e2e-upd-b-${testInfo.project.name}`]
  const [first, second] = names as [string, string]
  await signIn(page, runtime)
  try {
    await page.goto(COMPUTERS_PAGE)
    await installKernel(page)
    const [created] = await create(page, names)
    for (const name of names) await expect(row(page, name).getByTestId("computer-state")).toHaveAttribute("data-state", "running")

    const bar = page.getByRole("toolbar", { name: "Selected computers" })
    await row(page, second).getByTestId("computer-select").click()
    await expect(bar).toContainText("1 selected")
    await selectionAction(page, "computers-bulk-stop")
    await expect(page.getByTestId("computers-bulk-outcomes")).toContainText("1 stopped")
    await expect(row(page, second).getByTestId("computer-state")).toHaveAttribute("data-state", "stopped")

    await row(page, first).getByTestId("computer-select").click()
    await expect(bar).toContainText("2 selected")
    await selectionAction(page, "computers-bulk-start")
    await expect(page.getByTestId("computers-bulk-outcomes")).toContainText("1 started, 1 skipped")
    await expect(page.locator(`[data-testid="computers-bulk-outcome"][data-name="${first}"]`)).toContainText(ALREADY_RUNNING)
    await expect(row(page, second).getByTestId("computer-state")).toHaveAttribute("data-state", "running")

    const target = { id: created!.id, name: first, template: false, running: true, linked: [] }
    const running = job(false, [
      { target, progress: { phase: "upgrading", line: UPGRADE_LINE }, result: null, restarted: [], followers: [] },
      { target: TEMPLATE, progress: { phase: "waiting", line: null }, result: null, restarted: [], followers: [] },
    ])
    const finished = job(true, [
      { target, progress: { phase: "upgrading", line: UPGRADE_LINE }, result: { result: "failed", error: UPGRADE_FAILED }, restarted: [], followers: [] },
      { target: TEMPLATE, progress: null, result: { result: "published", version: 2 }, warning: SCRIPT_WARNING, restarted: [], followers: FOLLOWERS },
    ])
    const route = updates({ targets: [target, TEMPLATE], skipped: [SKIPPED], nodes: [] }, [running, running, finished])
    await page.route(UPDATES, route.handle)
    await selectionAction(page, "computers-bulk-update")
    const dialog = page.getByTestId("computer-update-dialog")
    await expect(dialog.getByTestId("computer-update-summary")).toHaveText("Updates 2 computers, 1 of them a template. Skips 1.")
    const planned = dialog.locator(`[data-testid="computer-update-target"][data-computer="${TEMPLATE.name}"]`)
    await expect(planned).toContainText("Publishes a new version. Linked: e2e-web-1")
    await expect(planned).toContainText(STOPPED_NOTE)
    await expect(planned).not.toContainText(RUNNING_DRAFT_NOTE)
    await expect(dialog.getByTestId("computer-update-skipped")).toContainText(SKIPPED.reason)
    await shot(page, "plan", testInfo)
    expect(route.sent.find((body) => body.action === "plan")?.names).toEqual(names)

    await dialog.getByTestId("computer-update-start").click()
    const upgrading = dialog.locator(`[data-testid="computer-update-item"][data-computer="${first}"]`)
    await expect(upgrading).toHaveAttribute("data-result", "upgrading")
    await expect(upgrading).toContainText(UPGRADE_LINE)
    await expect(row(page, first).getByTestId("computer-updating")).toHaveCount(1)
    await shot(page, "progress", testInfo)
    await upgrading.getByRole("button", { name: `${SHOW_LOG} ${first}` }).click()
    const log = upgrading.getByRole("region", { name: logLabel(first) })
    await expect(log).toContainText(UPGRADE_LINE)

    await expect(upgrading).toHaveAttribute("data-result", "failed")
    await expect(upgrading).toContainText(UPGRADE_FAILED)
    await expect(log).toHaveText(WHOLE_LOG)
    await expect.poll(() => log.evaluate((box) => box.scrollTop > 0 && box.scrollHeight - box.scrollTop - box.clientHeight < 1)).toBe(true)
    await shot(page, "log", testInfo)
    await upgrading.getByRole("button", { name: `${HIDE_LOG} ${first}` }).click()
    await expect(log).toHaveCount(0)
    await expect(dialog.getByTestId("computer-update-warning")).toHaveText(SCRIPT_WARNING)
    await expect(dialog.getByTestId("computer-update-status")).toContainText("Update finished")
    await expect(row(page, first).getByTestId("computer-updating")).toHaveCount(0)
    const followers = dialog.getByTestId("computer-update-followers")
    await expect(followers).toContainText("Restart computers linked to e2e-template onto v2")
    const web1 = followers.getByRole("checkbox", { name: "Restart e2e-web-1" })
    const web2 = followers.getByRole("checkbox", { name: "Restart e2e-web-2" })
    await expect(web1).not.toBeChecked()
    await expect(web1).toBeEnabled()
    await expect(web2).toBeDisabled()
    const restart = followers.getByTestId("computer-update-restart")
    await expect(restart).toBeDisabled()
    await web1.click()
    await restart.click()
    await expect(followers.getByTestId("computer-update-restarted")).toHaveCount(1)
    expect(route.sent.find((body) => body.action === "restart")?.targets).toEqual([{ id: FOLLOWERS[0]!.id, boot: FOLLOWERS[0]!.boot }])
    await shot(page, "followers", testInfo)
    await dialog.getByTestId("computer-update-done").click()
    await expect(dialog).toBeHidden()
    await expect(page.getByTestId("computer-update-banner")).toHaveCount(0)

    await row(page, first).getByTestId("computer-select").focus()
    await page.keyboard.press("Escape")
    await expect(bar).toBeHidden()
  } finally {
    await remove(page, names)
  }
})

/** Against the node's own update route, whose in-memory computers answer the update script as an Ubuntu that upgrades:
 * a stopped computer starts for its update, then stops again. */
test("updating a stopped computer upgrades it and leaves it stopped", async ({ page }, testInfo) => {
  const runtime = await runtimeOf()
  test.skip(RELEASE_BUILD.test(runtime.binary), "a release build runs no in-memory computers")
  const name = `e2e-upd-real-${testInfo.project.name}`
  await signIn(page, runtime)
  try {
    await page.goto(COMPUTERS_PAGE)
    await installKernel(page)
    await create(page, [name])
    const state = row(page, name).getByTestId("computer-state")
    await expect(state).toHaveAttribute("data-state", "running")
    await row(page, name).getByTestId("computer-select").click()
    await selectionAction(page, "computers-bulk-stop")
    await expect(state).toHaveAttribute("data-state", "stopped")

    await selectionAction(page, "computers-bulk-update")
    const dialog = page.getByTestId("computer-update-dialog")
    await expect(dialog.getByTestId("computer-update-summary")).toHaveText("Updates 1 computer.")
    await expect(dialog.locator(`[data-testid="computer-update-target"][data-computer="${name}"]`)).toContainText(STOPPED_NOTE)
    await dialog.getByTestId("computer-update-start").click()

    await expect(dialog.locator(`[data-testid="computer-update-item"][data-computer="${name}"]`)).toHaveAttribute("data-result", "updated")
    await expect(dialog.getByTestId("computer-update-status")).toContainText("Update finished")
    await expect(state).toHaveAttribute("data-state", "stopped")
    await dialog.getByTestId("computer-update-log-toggle").click()
    await expect(dialog.getByTestId("computer-update-log")).toHaveText(LOG_EMPTY)
  } finally {
    await remove(page, [name])
  }
})

/** A start refused because an update already runs on the machine shows that update rather than the refusal. */
test("Update all while another update runs shows the running update", async ({ page }, testInfo) => {
  const runtime = await runtimeOf()
  test.skip(RELEASE_BUILD.test(runtime.binary), "a release build runs no in-memory computers")
  const name = `e2e-upd-busy-${testInfo.project.name}`
  await signIn(page, runtime)
  try {
    await page.goto(COMPUTERS_PAGE)
    await installKernel(page)
    const [created] = await create(page, [name])
    await expect(row(page, name).getByTestId("computer-state")).toHaveAttribute("data-state", "running")
    const target = { id: created!.id, name, template: false, running: true, linked: [] }
    const busy = job(false, [{ target, progress: { phase: "upgrading", line: UPGRADE_LINE }, result: null, restarted: [], followers: [] }])
    const route = updates({ targets: [target], skipped: [], nodes: [] }, [busy], busy)
    await page.route(UPDATES, route.handle)
    await page.getByTestId("computers-update-all").click()
    const dialog = page.getByTestId("computer-update-dialog")
    await dialog.getByTestId("computer-update-start").click()
    await expect(dialog.getByTestId("computer-update-status")).toContainText("Updating 1 computer")
    await expect(dialog.getByTestId("computer-update-refused")).toHaveCount(0)
    expect(route.sent.find((body) => body.action === "plan")?.names).toBeUndefined()
    await dialog.getByTestId("computer-update-hide").click()
    await expect(page.getByTestId("computer-update-banner")).toContainText("Updating 1 computer")
    await page.getByTestId("computer-update-show").click()
    await dialog.getByTestId("computer-update-cancel").click()
    expect(route.sent.some((body) => body.action === "cancel" && body.job === busy.job)).toBe(true)
  } finally {
    await remove(page, [name])
  }
})
