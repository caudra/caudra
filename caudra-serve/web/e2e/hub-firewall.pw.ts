import { expect, test, type Locator, type Page, type TestInfo } from "@playwright/test"
import type { ChildProcess } from "node:child_process"
import { join } from "node:path"

import { bulkSummary } from "../client/src/computers/bulk"
import { FIREWALL_PROTOCOL } from "../client/src/computers/firewall"
import { BULK_DONE, HUB_FIREWALL_PATH, REVIEWED_LINE, SOURCE_LABELS } from "../client/src/computers/hub-firewall"
import { linkNode, nodeMachine, runtime, signIn, stop } from "./linked-machine"
import { openServerPage } from "./settings"

const COMPUTERS_PAGE = "/hub/computers"
const FIREWALLS_PAGE = `${COMPUTERS_PAGE}?tab=firewalls`
const RELEASE_BUILD = /[\\/]release[\\/]/
const SYNC_TIMEOUT = 30_000
const PYPI = "pypi.org"
const GITHUB = "github.com"
const PROFILE_ADDRESS = /[?&]profile=/
const DEVICE_TOKEN = "caudra-device-token"
const SELECT_ALL = "ControlOrMeta+a"
const INTERNET = { version: 1, mode: "internet", rules: [] as [] }
const OFFLINE = { version: 1, mode: "offline", rules: [] as [] }
const nodeComputers = (node: string) => `/api/n/${node}/computers`

const hubCard = (page: Page, name: string) => page.locator(`[data-testid="hub-profile"][data-profile="${name}"]`)
const machine = (page: Page, node: string) => page.locator(`[data-testid="firewalls-machine"][data-node="${node}"]`)
const profileRow = (scope: Locator, name: string) => scope.locator(`[data-testid="profile-row"][data-profile="${name}"]`)

async function shot(page: Page, state: string, info: TestInfo) {
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-hub-firewall-${state}.png`), animations: "disabled" })
}

/** Fails when the page scrolls sideways, as it would on a phone when something overflows. */
async function expectNoOverflow(page: Page) {
  expect(await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth)).toBeLessThanOrEqual(0)
}

/** On a phone a sheet takes the whole width. */
async function expectFullWidth(page: Page, sheet: Locator, info: TestInfo) {
  if (info.project.use.hasTouch) expect((await sheet.boundingBox())!.width).toBeCloseTo(page.viewportSize()!.width, 0)
}

/** Downloads the computers' kernel on `node`, whose computers apply its firewall profiles. Making and editing hub
 * profiles needs none on the hub. */
async function installKernel(page: Page, node: string) {
  await page.goto(COMPUTERS_PAGE)
  const section = page.locator(`[data-testid="computers-machine"][data-node="${node}"]`)
  await expect(section).toHaveAttribute("data-offline", "false")
  const download = section.getByTestId("computers-download-kernel")
  await expect(download.or(section.getByTestId("computers-empty"))).toBeVisible()
  if (await download.isVisible()) await download.click()
  await expect(section.getByTestId("computers-runtime")).toBeHidden()
  await expect(section.getByTestId("computers-empty")).toBeVisible()
}

/** Creates computer `name` on `node` behind the firewall and has it follow the machine's profile `profile`, as the
 * browser signed in. */
async function follow(page: Page, node: string, name: string, profile: string) {
  const failure = await page.evaluate(async ([key, computers, name, profile, protocol]) => {
    const headers = { Authorization: `Bearer ${localStorage.getItem(key)}`, "Content-Type": "application/json" }
    const [image] = (await (await fetch(`${computers}/images`, { headers })).json()) as { id: string }[]
    const network = { version: 1, mode: "offline", rules: [] }
    const created = await fetch(computers, { method: "POST", headers, body: JSON.stringify({ name, image: image!.id, network }) })
    if (!created.ok) return `create: ${await created.text()}`
    const catalog = (await (await fetch(`${computers}/_firewalls`, { headers })).json()) as { computers: { id: string; name: string; boot: number; revision: number }[]; profiles: { id: number; name: string; revision: number }[] }
    const computer = catalog.computers.find((row) => row.name === name)!
    const copy = catalog.profiles.find((row) => row.name === profile)!
    const target = { id: computer.id, boot: computer.boot, revision: computer.revision }
    const attached = await fetch(`${computers}/_firewalls`, { method: "POST", headers, body: JSON.stringify({ protocol, action: "attach", target, profile: copy.id, revision: copy.revision }) })
    return attached.ok ? null : `attach: ${await attached.text()}`
  }, [DEVICE_TOKEN, nodeComputers(node), name, profile, FIREWALL_PROTOCOL] as const)
  expect(failure).toBeNull()
}

async function removeComputer(page: Page, node: string, name: string) {
  await page.evaluate(async ([key, computers, name]) => {
    await fetch(`${computers}/${name}?stop=true`, { method: "DELETE", headers: { Authorization: `Bearer ${localStorage.getItem(key)}` } })
  }, [DEVICE_TOKEN, nodeComputers(node), name] as const)
}

/** Changes hub profile `name`'s rules to `policy` through the API without naming any computer as reviewed, as a script
 * or another person would. */
async function changeOnHub(page: Page, name: string, policy: { version: number; mode: string; rules: [] }) {
  const failure = await page.evaluate(async ([key, path, name, policy]) => {
    const headers = { Authorization: `Bearer ${localStorage.getItem(key)}`, "Content-Type": "application/json" }
    const listing = (await (await fetch(path, { headers })).json()) as { revision: string; profiles: { profile: { id: string; name: string } }[] }
    const { id } = listing.profiles.find((listed) => listed.profile.name === name)!.profile
    const saved = await fetch(`${path}/profiles/${id}`, { method: "PUT", headers: { ...headers, "If-Match": `"${listing.revision}"` }, body: JSON.stringify({ policy }) })
    return saved.ok ? null : await saved.text()
  }, [DEVICE_TOKEN, HUB_FIREWALL_PATH, name, policy] as const)
  expect(failure).toBeNull()
}

/** Fails unless the selection bar's last action did all `count` items, which it then names only by number. */
async function expectAllDone(page: Page, done: string, count: number) {
  await expect(page.getByTestId("profiles-bulk-outcomes").getByRole("status")).toHaveText(bulkSummary(done, Array.from({ length: count }, () => ({ outcome: "done" as const }))))
  await expect(page.getByTestId("profiles-bulk-outcome")).toHaveCount(0)
}

/** Adds `destination` on HTTPS to the Restricted rules in `scope`. */
async function allow(scope: Locator, destination: string) {
  await scope.getByTestId("firewall-destination").fill(destination)
  await scope.getByTestId("firewall-add").click()
  await expect(scope.getByTestId("firewall-rule").filter({ hasText: destination })).toBeVisible()
}

async function deleteHubProfile(page: Page, name: string) {
  await hubCard(page, name).getByTestId("hub-profile-menu").click()
  await page.getByTestId("hub-profile-delete").click()
  await page.getByTestId("hub-profile-delete-confirm").click()
  await expect(hubCard(page, name)).toHaveCount(0)
}

/** A person makes a hub profile for a linked machine and sees it applied there, opens the machine's copy on the hub,
 * moves a machine's own profile to the hub, then deletes both on the hub and keeps or removes the copies left behind.
 * Both servers run the in-memory computers `CAUDRA_COMPUTERS_FAKE` turns on, which only a debug build has. */
test("hub firewall profiles reach a linked machine, take over its own, and leave copies it can keep or remove", async ({ page }, info) => {
  test.setTimeout(300_000)
  const hub = await runtime()
  test.skip(RELEASE_BUILD.test(hub.binary), "a release build runs no in-memory computers")
  const shared = `e2e-shared-${info.project.name}`
  const own = `e2e-own-${info.project.name}`
  const away = `e2e-away-${info.project.name}`
  const follower = `e2e-fw-${info.project.name}`
  const label = `firewall box ${info.project.name}`
  const node = await nodeMachine(hub, `fw-${info.project.name}`)
  let box: ChildProcess | undefined
  try {
    await signIn(page, hub)
    await openServerPage(page, "nodes")
    const linked = await linkNode(page, hub, node, label)
    box = linked.node
    await installKernel(page, linked.id)
    await expectNoOverflow(page)
    await shot(page, "no-computers", info)
    await page.goto(FIREWALLS_PAGE)
    const there = machine(page, linked.id)

    await test.step("the hub lists the built-in presets once, and duplicating one starts a hub profile", async () => {
      await expect(there.getByTestId("profile-new")).toBeVisible()
      await expect(page.getByTestId("built-in-presets")).toHaveCount(1)
      await shot(page, "empty", info)
      const preset = page.getByTestId("hub-profiles").getByTestId("preset-web")
      await preset.locator("summary").click()
      await preset.getByTestId("preset-duplicate").click()
      const sheet = page.getByTestId("hub-profile-sheet")
      await expect(sheet.getByTestId("firewall-rule")).toHaveCount(2)
      await page.keyboard.press("Escape")
      await expect(sheet).toBeHidden()
      await there.getByTestId("firewall-computers-empty").scrollIntoViewIfNeeded()
      await expectNoOverflow(page)
      await shot(page, "empty-machine", info)
    })

    await test.step("a hub profile chosen for the machine is applied there", async () => {
      await page.getByTestId("hub-profile-new").click()
      const sheet = page.getByTestId("hub-profile-sheet")
      await expectFullWidth(page, sheet, info)
      await sheet.getByTestId("hub-profile-name").fill(shared)
      await expect(sheet.locator(`[data-testid^="firewall-preset-"]`).first()).toBeVisible()
      await allow(sheet, PYPI)
      await sheet.locator(`[data-testid="hub-profile-machine"][data-node="${linked.id}"]`).getByRole("checkbox").click()
      await expectNoOverflow(page)
      await shot(page, "create", info)
      await sheet.getByTestId("hub-profile-save").click()
      await expect(sheet.getByTestId("hub-profile-said")).toBeVisible()
      await expect(sheet.locator(`[data-testid="hub-profile-result"][data-node="${linked.id}"]`)).toHaveAttribute("data-status", "applied", { timeout: SYNC_TIMEOUT })
      await shot(page, "applied", info)
      await page.keyboard.press("Escape")
      await expect(sheet).toBeHidden()
      await expect(hubCard(page, shared).locator(`[data-testid="hub-profile-holder"][data-holder="${linked.id}"]`)).toHaveAttribute("data-status", "applied")
      await hubCard(page, shared).scrollIntoViewIfNeeded()
      await expectNoOverflow(page)
      await shot(page, "card", info)
    })

    await test.step("the machine's copy is marked Hub and opens the hub profile", async () => {
      const copy = profileRow(there, shared)
      await expect(copy).toHaveAttribute("data-source", "hub")
      await expect(copy.getByTestId("profile-source")).toHaveText(SOURCE_LABELS.hub)
      await copy.getByTestId("profile-edit-on-hub").click()
      await expect(page).toHaveURL(PROFILE_ADDRESS)
      const sheet = page.getByTestId("hub-profile-sheet")
      await expect(sheet.getByTestId("hub-profile-name")).toHaveValue(shared)
      await expect(sheet.locator(`[data-testid="hub-profile-result"][data-node="${linked.id}"]`)).toHaveAttribute("data-status", "applied")
      await page.keyboard.press("Escape")
      await expect(sheet).toBeHidden()
      await expect(page).not.toHaveURL(PROFILE_ADDRESS)
    })

    await test.step("widening a hub profile a computer uses asks to allow the access first", async () => {
      await follow(page, linked.id, follower, shared)
      await expect(there.locator(`[data-testid="firewall-computer"][data-computer="${follower}"]`)).toBeVisible()
      await hubCard(page, shared).getByTestId("hub-profile-menu").click()
      await page.getByTestId("hub-profile-edit").click()
      const sheet = page.getByTestId("hub-profile-sheet")
      await expect(sheet.getByTestId("hub-profile-name")).toHaveValue(shared)
      await allow(sheet, GITHUB)
      await expect(sheet.getByTestId("firewall-follower").filter({ hasText: follower })).toBeVisible()
      const save = sheet.getByTestId("hub-profile-save")
      await expect(save).toBeDisabled()
      await sheet.getByTestId("firewall-consent").click()
      await expectNoOverflow(page)
      await shot(page, "widen", info)
      await save.click()
      await expect(sheet.locator(`[data-testid="hub-profile-result"][data-node="${linked.id}"]`)).toHaveAttribute("data-status", "applied", { timeout: SYNC_TIMEOUT })
      await page.keyboard.press("Escape")
      await expect(sheet).toBeHidden()
    })

    await test.step("rules widened without a review wait on the machine until someone reviews its computers", async () => {
      await changeOnHub(page, shared, INTERNET)
      await page.getByTestId("hub-profiles-refresh").click()
      const holder = hubCard(page, shared).locator(`[data-testid="hub-profile-holder"][data-holder="${linked.id}"]`)
      await expect(holder).toHaveAttribute("data-status", "unreviewed", { timeout: SYNC_TIMEOUT })
      await hubCard(page, shared).getByTestId("hub-profile-menu").click()
      await page.getByTestId("hub-profile-edit").click()
      const sheet = page.getByTestId("hub-profile-sheet")
      await expect(sheet.getByTestId("hub-profile-review-again")).toBeVisible()
      await expect(sheet.getByTestId("hub-profile-diff")).toHaveText(REVIEWED_LINE)
      await expect(sheet.getByTestId("firewall-follower").filter({ hasText: follower })).toBeVisible()
      const save = sheet.getByTestId("hub-profile-save")
      await expect(save).toBeDisabled()
      await sheet.getByTestId("firewall-consent").click()
      await expectNoOverflow(page)
      await shot(page, "review-again", info)
      await save.click()
      await expect(sheet.locator(`[data-testid="hub-profile-result"][data-node="${linked.id}"]`)).toHaveAttribute("data-status", "applied", { timeout: SYNC_TIMEOUT })
      await page.keyboard.press("Escape")
      await expect(sheet).toBeHidden()
      await removeComputer(page, linked.id, follower)
      await expect(there.locator(`[data-testid="firewall-computer"][data-computer="${follower}"]`)).toHaveCount(0)
    })

    await test.step("rules someone changes while the sheet is open wait for a review before a save", async () => {
      await hubCard(page, shared).getByTestId("hub-profile-menu").click()
      await page.getByTestId("hub-profile-edit").click()
      const sheet = page.getByTestId("hub-profile-sheet")
      await expect(sheet.getByTestId("hub-profile-name")).toHaveValue(shared)
      await changeOnHub(page, shared, OFFLINE)
      await sheet.getByTestId("firewall-mode-restricted").check()
      await allow(sheet, PYPI)
      const save = sheet.getByTestId("hub-profile-save")
      await save.click()
      await expect(sheet.getByTestId("hub-profile-conflict")).toBeInViewport()
      await expect(save).toBeDisabled()
      await shot(page, "conflict", info)
      await sheet.getByTestId("hub-profile-review").click()
      await expect(sheet.getByTestId("hub-profile-conflict")).toBeHidden()
      await expect(sheet.getByTestId("firewall-rule").filter({ hasText: PYPI })).toBeVisible()
      await save.click()
      await expect(sheet.getByTestId("hub-profile-said")).toBeVisible()
      await page.keyboard.press("Escape")
      await expect(sheet).toBeHidden()
    })

    await test.step("a machine's own profile moves to the hub from the selection bar", async () => {
      await there.getByTestId("profile-new").click()
      const create = page.getByTestId("profile-sheet")
      await create.getByTestId("profile-name").fill(own)
      await allow(create, GITHUB)
      await create.getByTestId("profile-apply").click()
      await expect(create).toBeHidden()
      const row = profileRow(there, own)
      await expect(row).toHaveAttribute("data-source", "local")
      await expect(profileRow(there, shared).getByTestId("profile-select")).toHaveCount(0)
      const choose = row.getByTestId("profile-select")
      const bar = page.getByTestId("profiles-bulk-bar")
      await choose.focus()
      await page.keyboard.press(SELECT_ALL)
      await expect(choose).toBeChecked()
      await expect(bar).toBeVisible()
      await page.keyboard.press("Escape")
      await expect(choose).not.toBeChecked()
      await expect(bar).toBeHidden()
      await choose.click()
      await expect(bar).toBeVisible()
      await expectNoOverflow(page)
      await shot(page, "selected", info)
      await bar.getByTestId("profiles-bulk-move").click()
      await page.getByTestId("profiles-bulk-confirm").click()
      await expectAllDone(page, BULK_DONE.move, 1)
      await expect(hubCard(page, own)).toBeVisible()
      await expect(row).toHaveAttribute("data-source", "hub", { timeout: SYNC_TIMEOUT })
      await expect(hubCard(page, own).locator(`[data-testid="hub-profile-holder"][data-holder="${linked.id}"]`)).toHaveAttribute("data-status", "applied", { timeout: SYNC_TIMEOUT })
    })

    await test.step("deleting them on the hub leaves detached copies the machine keeps or removes", async () => {
      await deleteHubProfile(page, shared)
      await deleteHubProfile(page, own)
      const kept = profileRow(there, shared)
      const dropped = profileRow(there, own)
      await expect(kept).toHaveAttribute("data-source", "detached", { timeout: SYNC_TIMEOUT })
      await expect(dropped).toHaveAttribute("data-source", "detached", { timeout: SYNC_TIMEOUT })
      await expect(kept.getByTestId("profile-source")).toHaveText(SOURCE_LABELS.detached)
      await kept.scrollIntoViewIfNeeded()
      await shot(page, "detached", info)
      await kept.getByTestId("profile-menu").click()
      await page.getByTestId("profile-keep").click()
      await expect(there.getByTestId("profile-said")).toBeVisible()
      await expect(kept).toHaveAttribute("data-source", "local")
      for (const row of [kept, dropped]) {
        await expect(row.getByTestId("profile-select")).not.toBeChecked()
        await row.getByTestId("profile-select").click()
      }
      await page.getByTestId("profiles-bulk-bar").getByTestId("profiles-bulk-remove").click()
      await page.getByTestId("profiles-bulk-confirm").click()
      await expectAllDone(page, BULK_DONE.remove, 2)
      await expect(kept).toHaveCount(0)
      await expect(dropped).toHaveCount(0)
    })

    await test.step("a machine the hub can't reach shows in the review with the computers last seen using the profile", async () => {
      await page.getByTestId("hub-profile-new").click()
      const create = page.getByTestId("hub-profile-sheet")
      await create.getByTestId("hub-profile-name").fill(away)
      await allow(create, PYPI)
      await create.locator(`[data-testid="hub-profile-machine"][data-node="${linked.id}"]`).getByRole("checkbox").click()
      await create.getByTestId("hub-profile-save").click()
      await expect(create.locator(`[data-testid="hub-profile-result"][data-node="${linked.id}"]`)).toHaveAttribute("data-status", "applied", { timeout: SYNC_TIMEOUT })
      await page.keyboard.press("Escape")
      await expect(create).toBeHidden()
      await expect(profileRow(there, away)).toBeVisible()
      await follow(page, linked.id, follower, away)
      await expect(there.locator(`[data-testid="firewall-computer"][data-computer="${follower}"]`)).toBeVisible()
      await stop(box)
      await expect(there.getByTestId("firewalls-offline")).toBeVisible({ timeout: SYNC_TIMEOUT })
      await hubCard(page, away).getByTestId("hub-profile-menu").click()
      await page.getByTestId("hub-profile-edit").click()
      const sheet = page.getByTestId("hub-profile-sheet")
      await allow(sheet, GITHUB)
      await expect(sheet.getByTestId("hub-profile-unreachable")).toBeVisible()
      await expect(sheet.getByTestId("hub-profile-last-seen").filter({ hasText: follower })).toBeVisible()
      const save = sheet.getByTestId("hub-profile-save")
      await expect(save).toBeDisabled()
      await sheet.getByTestId("firewall-consent").click()
      await expectNoOverflow(page)
      await shot(page, "unreachable", info)
      await save.click()
      await expect(sheet.getByTestId("hub-profile-said")).toBeVisible()
      await expect(sheet.locator(`[data-testid="hub-profile-result"][data-node="${linked.id}"]`)).toHaveAttribute("data-status", "offline", { timeout: SYNC_TIMEOUT })
    })
  } finally {
    await stop(box)
  }
})
