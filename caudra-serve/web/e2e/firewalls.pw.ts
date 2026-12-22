import { test, expect, type Locator, type Page, type TestInfo } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { promisify } from "node:util"

import { FIREWALL_PROTOCOL, MODE_LABEL } from "../client/src/computers/firewall"

const COMPUTERS_PAGE = "/hub/computers"
const DEVICE_TOKEN = "caudra-device-token"
const COMPUTERS = "/api/n/self/computers"
const FIREWALLS = `${COMPUTERS}/_firewalls`
const SHORTCUTS_KEY = "caudra-disposable-shortcuts"
const RELEASE_BUILD = /[\\/]release[\\/]/
const PYPI = "pypi.org"
const GITHUB_URL = "https://github.com/caudra/caudra"
const GITHUB = "github.com"
const PRIVATE_ADDRESS = "10.0.0.1"
const MIN_TARGET_PX = 44

interface Runtime {
  binary: string
  env: Record<string, string>
  project: string
}

interface Listed {
  name: string
  id: string
  lifecycle?: { boot: number } | null
}

const runtimeOf = async (): Promise<Runtime> => JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))

async function signIn(page: Page, runtime: Runtime) {
  const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
}

async function shot(page: Page, state: string, testInfo: TestInfo) {
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS ?? tmpdir(), `${testInfo.project.name}-firewalls-${state}.png`), animations: "disabled" })
}

async function installKernel(page: Page) {
  const runtimeCard = page.getByTestId("computers-runtime")
  await expect(runtimeCard.or(page.locator('[data-testid="computer-new"]:enabled'))).toBeVisible()
  if (await runtimeCard.isVisible()) {
    await page.getByTestId("computers-download-kernel").click()
    await expect(runtimeCard).toBeHidden()
  }
}

/** Fails when the page scrolls sideways, as it would on a phone when something overflows. */
async function expectNoOverflow(page: Page) {
  expect(await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth)).toBeLessThanOrEqual(0)
}

async function expectTouchTarget(locator: Locator, testInfo: TestInfo) {
  if (testInfo.project.use.hasTouch) expect((await locator.boundingBox())!.height).toBeGreaterThanOrEqual(MIN_TARGET_PX)
}

/** Adds `destination` on HTTPS to the Restricted rules in `scope`. */
async function allow(scope: Locator, destination: string) {
  await scope.getByTestId("firewall-destination").fill(destination)
  await scope.getByTestId("firewall-add").click()
  await expect(scope.getByTestId("firewall-rule").filter({ hasText: new URL(destination.includes("://") ? destination : `https://${destination}`).hostname })).toBeVisible()
}

async function removeLeftovers(page: Page, profile: string, computer: Listed | null) {
  await page.evaluate(async ([key, computers, firewalls, profile, computer, protocol]) => {
    const headers = { Authorization: `Bearer ${localStorage.getItem(key)}` }
    if (computer?.lifecycle) {
      const fence = `&id=${computer.id}&boot=${computer.lifecycle.boot}`
      await fetch(`${computers}/${computer.name}?stop=true${fence}`, { method: "DELETE", headers })
    }
    const answer = await fetch(firewalls, { headers })
    if (!answer.ok) return
    const { profiles } = (await answer.json()) as { profiles: { id: number; name: string; revision: number }[] }
    for (const saved of profiles.filter((candidate) => candidate.name === profile)) {
      await fetch(firewalls, {
        method: "POST",
        headers: { ...headers, "Content-Type": "application/json" },
        body: JSON.stringify({ protocol, action: "remove_profile", profile: saved.id, revision: saved.revision }),
      })
    }
  }, [DEVICE_TOKEN, COMPUTERS, FIREWALLS, profile, computer, FIREWALL_PROTOCOL] as const)
}

/** A person starts a disposable computer allowed to reach one site, saves that as a shortcut, checks and widens its
 * rules, blocks it in one click, then gives it a shared profile and changes the profile after seeing what it changes.
 * The server runs the in-memory computers `CAUDRA_COMPUTERS_FAKE` turns on, which only a debug build has. */
test("a person limits a computer's network, blocks it at once, and shares rules through a profile", async ({ page }, testInfo) => {
  const runtime = await runtimeOf()
  test.skip(RELEASE_BUILD.test(runtime.binary), "a release build runs no in-memory computers")
  const profile = `e2e-python-${testInfo.project.name}`
  const shortcut = `e2e-pypi-${testInfo.project.name}`
  let created: Listed | null = null
  await signIn(page, runtime)
  try {
    await page.goto(COMPUTERS_PAGE)
    await installKernel(page)

    await page.getByTestId("disposable-new").click()
    const launch = page.getByTestId("disposable-sheet")
    await expect(launch.getByTestId("disposable-source")).toBeVisible()
    await launch.getByTestId("template-choice-desktop").check()
    await expect(launch.getByTestId("disposable-network-mode")).toHaveText(MODE_LABEL.offline)
    await launch.getByTestId("disposable-network").click()
    const start = launch.getByTestId("disposable-start")
    const github = launch.getByTestId("firewall-preset-github")
    await expectTouchTarget(github, testInfo)
    await github.click()
    await shot(page, "presets", testInfo)
    await expect(launch.getByTestId("firewall-rules")).toContainText("api.github.com")
    await expect(launch.getByTestId("firewall-rules")).toContainText("TCP 443")
    await launch.getByTestId("disposable-network-consent").click()
    await launch.getByTestId("firewall-preset-development").click()
    await expect(start).toBeDisabled()
    await expect(launch.getByTestId("firewall-rules")).toContainText(PYPI)
    await expect(launch.getByTestId("firewall-rules")).toContainText("api.github.com")
    await launch.getByTestId("disposable-save-shortcut").click()
    await launch.getByTestId("disposable-shortcut-name").fill(shortcut)
    await launch.getByTestId("disposable-shortcut-save").click()
    await launch.getByTestId("firewall-preset-offline").click()
    await launch.getByTestId("disposable-shortcut").click()
    await page.getByRole("option", { name: shortcut }).click()
    await expect(github).toHaveAttribute("aria-pressed", "true")
    await expect(start).toBeDisabled()
    await launch.getByTestId("firewall-preset-offline").click()
    await launch.getByTestId("firewall-mode-restricted").check()
    await allow(launch, PYPI)
    await expect(start).toBeDisabled()
    await launch.getByTestId("disposable-network-consent").click()
    await expect(start).toBeEnabled()
    await expect(launch.getByTestId("disposable-shortcut")).toBeVisible()
    expect(await page.evaluate((key) => localStorage.getItem(key), SHORTCUTS_KEY)).toContain(PYPI)
    await expectTouchTarget(start, testInfo)
    await expectNoOverflow(page)
    await shot(page, "launch", testInfo)
    const launched = page.waitForResponse((response) => response.url().endsWith("/computers/_launches") && response.request().method() === "POST")
    await start.click()
    const result = await launched
    expect(result.ok()).toBe(true)
    created = (await result.json() as { computer: Listed }).computer
    await expect(launch).toBeHidden()

    await page.goto(COMPUTERS_PAGE)
    const row = page.locator(`[data-testid="computer-row"][data-computer="${created.name}"]`)
    const pill = row.getByTestId("computer-firewall")
    await expect(pill).toHaveAttribute("data-status", "live")
    await expect(pill).toContainText(MODE_LABEL.restricted)
    const name = (await row.getAttribute("data-computer"))!
    await expectTouchTarget(pill, testInfo)
    await expectNoOverflow(page)
    await shot(page, "list", testInfo)

    await pill.click()
    const sheet = page.getByTestId("firewall-sheet")
    await expect(sheet.getByTestId("firewall-state")).toHaveAttribute("data-state", "live")
    await expect(sheet.getByTestId("firewall-diff")).toContainText("No changes")
    await allow(sheet, GITHUB_URL)
    await expect(sheet.getByTestId("firewall-form-note")).toContainText(GITHUB)
    await expect(sheet.getByTestId("firewall-diff")).toContainText(`Allows ${GITHUB} on HTTPS`)
    await sheet.getByTestId("firewall-check-destination").fill(PYPI)
    await sheet.getByTestId("firewall-check").click()
    await expect(sheet.getByTestId("firewall-verdict").locator("[data-allowed]")).toHaveAttribute("data-allowed", "true")
    await sheet.getByTestId("firewall-check-protocol").click()
    await page.getByRole("option", { name: "UDP" }).click()
    await sheet.getByTestId("firewall-check-port").fill("123")
    await sheet.getByTestId("firewall-check").click()
    await expect(sheet.getByTestId("firewall-verdict").locator("[data-allowed]")).toHaveAttribute("data-allowed", "false")
    await sheet.getByTestId("firewall-check-destination").fill(PRIVATE_ADDRESS)
    await sheet.getByTestId("firewall-check").click()
    await expect(sheet.getByTestId("firewall-verdict").locator("[data-allowed]")).toHaveAttribute("data-allowed", "false")
    await expect(sheet.getByTestId("firewall-block-now")).toBeEnabled()
    await expectTouchTarget(sheet.getByTestId("firewall-apply"), testInfo)
    expect(await sheet.getByTestId("firewall-consent").evaluate((checkbox) => {
      const label = checkbox.closest("label")!
      return label.scrollHeight <= label.clientHeight
    })).toBe(true)
    await expectNoOverflow(page)
    await shot(page, "sheet", testInfo)
    await expect(sheet.getByTestId("firewall-apply")).toBeDisabled()
    await sheet.getByTestId("firewall-consent").click()
    await sheet.getByTestId("firewall-apply").click()
    await expect(sheet.getByTestId("firewall-said")).toContainText(name)
    await expect(sheet.getByTestId("firewall-diff")).toContainText("No changes")
    await expect(pill).toContainText(`${MODE_LABEL.restricted} · 2`)

    await sheet.getByTestId("firewall-block-now").click()
    await expect(sheet.getByTestId("firewall-said")).toContainText(MODE_LABEL.offline)
    await expect(pill).toContainText(MODE_LABEL.offline)
    await shot(page, "blocked", testInfo)
    await page.keyboard.press("Escape")
    await expect(sheet).toBeHidden()
    await expect(pill).toBeFocused()

    await page.getByTestId("computers-tab-firewalls").click()
    const web = page.getByTestId("preset-web")
    await web.locator("summary").click()
    await expect(web.getByTestId("firewall-rule")).toHaveCount(2)
    await web.getByTestId("preset-duplicate").click()
    // A machine another spec linked moves the presets to the hub's profiles.
    const copy = page.getByTestId("profile-sheet").or(page.getByTestId("hub-profile-sheet"))
    await copy.getByTestId("firewall-rule-remove").first().click()
    await expect(copy.getByTestId("firewall-rule")).toHaveCount(1)
    await page.keyboard.press("Escape")
    await expect(copy).toBeHidden()
    await expect(web.getByTestId("firewall-rule")).toHaveCount(2)
    await page.getByTestId("profile-new").click()
    const create = page.getByTestId("profile-sheet")
    await create.getByTestId("profile-name").fill(profile)
    await allow(create, PYPI)
    await create.getByTestId("profile-apply").click()
    await expect(create).toBeHidden()
    const profileRow = page.locator(`[data-testid="profile-row"][data-profile="${profile}"]`)
    await expect(profileRow).toBeVisible()

    const computer = page.locator(`[data-testid="firewall-computer"][data-computer="${name}"]`)
    await computer.getByTestId("computer-firewall").click()
    await expect(sheet).toBeVisible()
    await sheet.getByTestId("firewall-source").click()
    await page.getByRole("option", { name: new RegExp(`^${profile}`) }).click()
    await expect(sheet.getByTestId("firewall-diff")).toContainText(profile)
    await sheet.getByTestId("firewall-consent").click()
    await sheet.getByTestId("firewall-apply").click()
    await expect(sheet.getByTestId("firewall-said")).toContainText(name)
    await page.keyboard.press("Escape")
    await expect(profileRow).toContainText(name)

    await profileRow.click()
    const edit = page.getByTestId("profile-sheet")
    await allow(edit, GITHUB)
    await expect(edit.getByTestId("firewall-follower")).toHaveCount(1)
    await expect(edit.getByTestId("profile-remove")).toBeDisabled()
    await expectNoOverflow(page)
    await shot(page, "profile", testInfo)
    await expect(edit.getByTestId("profile-apply")).toBeDisabled()
    await edit.getByTestId("firewall-consent").click()
    await edit.getByTestId("profile-apply").click()
    await expect(edit.getByTestId("profile-said")).toBeVisible()
    await expect(edit.getByTestId("firewall-result")).toHaveCount(1)
    await expect(computer.getByTestId("computer-firewall")).toContainText(`${MODE_LABEL.restricted} · 2`)
    await shot(page, "profile-applied", testInfo)

    await page.goto(`${COMPUTERS_PAGE}/self/${name}`)
    await page.getByRole("tab", { name: "Desktop", exact: true }).click()
    const viewer = page.getByTestId("desktop-view").filter({ visible: true })
    await viewer.locator("canvas[data-frame]").click()
    await expect(viewer.getByTestId("desktop-owner")).toHaveAttribute("data-owner", "user")
    await expect(viewer.getByTestId("desktop-more")).toBeInViewport({ ratio: 1 })
    const status = viewer.getByTestId("desktop-disposable")
    await expectTouchTarget(status, testInfo)
    await status.click()
    await expect(page.getByTestId("disposable-firewall")).toContainText(MODE_LABEL.restricted)
    await shot(page, "desktop-menu", testInfo)
    await page.getByTestId("disposable-change-firewall").click()
    await expect(sheet.getByTestId("firewall-state")).toHaveAttribute("data-state", "live")
  } finally {
    await removeLeftovers(page, profile, created)
  }
})
