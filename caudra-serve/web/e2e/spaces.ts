import { expect, type Locator, type Page, type TestInfo } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, writeFile } from "node:fs/promises"
import { basename, join } from "node:path"
import { promisify } from "node:util"

import { ALL_SPACES, GENERAL, SPACES_PATH, type NewSpace, type SpaceId, type SpacesView } from "../client/src/spaces/api"
import type { Part } from "../client/src/spaces/model"
import type { SpacePageId } from "../src/spaces/space-pages"
import { startSession } from "./actions"
import { asOwner, type runtime } from "./linked-machine"
import { appAction } from "./menus"
import { hideSidebarSheet, isPhone, openSettings, sidebar } from "./settings"

export type Hub = Awaited<ReturnType<typeof runtime>>

const exec = promisify(execFile)
const TOAST = "[data-sonner-toast]"
export const EVERY_SPACE = "All spaces"
export const NEW_SESSION = "New session"

export const reply = (page: Page, text: string) => page.getByTestId("agent-message").getByText(text).filter({ visible: true }).last()
export const sessionRow = (scope: Page | Locator, path: string) => scope.locator(`[data-testid="session-row"][data-session-id="${basename(path)}"]`)

/** Starts a chat in `root`, with `prompt` when given, and answers its path. */
export async function chat(page: Page, root: string, prompt?: string) {
  await hideSidebarSheet(page)
  await appAction(page, NEW_SESSION)
  return startSession(page, root, prompt)
}

export async function send(page: Page, prompt: string) {
  await page.getByTestId("prompt").filter({ visible: true }).fill(prompt)
  await page.getByTestId("send").filter({ visible: true }).click()
}

/** Makes a repository for each name. Its file names its folder, so no two share their first commit. */
export async function repositories(hub: Hub, info: TestInfo, ...names: string[]): Promise<string[]> {
  const roots = names.map((name) => join(hub.project, `${name}-${info.project.name}`))
  for (const root of roots) {
    const git = (...args: string[]) => exec("git", args, { cwd: root, env: hub.env })
    await mkdir(root)
    await writeFile(join(root, "fixture.txt"), `${root}\n`)
    await git("init", "-b", "main")
    await git("config", "user.name", "Spaces test")
    await git("config", "user.email", "spaces@example.invalid")
    await git("config", "commit.gpgsign", "false")
    await git("add", ".")
    await git("commit", "-m", "test: space fixture")
  }
  return roots
}

export const newSpace = async (page: Page, space: NewSpace) => (await asOwner<{ space: SpaceId }>(page, "POST", SPACES_PATH, space)).space

/** Deletes every space, whose things then go to General. */
export async function deleteSpaces(page: Page) {
  const { spaces } = await asOwner<SpacesView>(page, "GET", SPACES_PATH)
  for (const { id } of spaces) if (id !== ALL_SPACES && id !== GENERAL) await asOwner(page, "DELETE", `${SPACES_PATH}/${id}?into=${GENERAL}`)
}

/** Picks the space at `path`, such as "Release / Nightly", in the list that `switcher` opens. */
async function choose(page: Page, switcher: Locator, path: string) {
  await switcher.click()
  const search = page.getByTestId("space-search")
  await search.fill(path)
  await search.press("Enter")
  await expect(search).toHaveCount(0)
  await expect(switcher).toHaveText(path)
}

/** Picks the space at `path` for the sidebar, and answers the sidebar, which then lists what is in it. */
export async function pickSpace(page: Page, path: string): Promise<Page | Locator> {
  const bar = await sidebar(page)
  await choose(page, bar.getByTestId("space-switcher"), path)
  return bar
}

/** Shows the open page for the space at `path`. A phone has the switcher above the page. */
export const switchPage = (page: Page, path: string) => choose(page, page.getByTestId(isPhone(page) ? "page-space-switcher" : "space-switcher"), path)

/** Opens the page `id` of the picked space from the sidebar, and answers what it shows. */
export async function openSpacePage(page: Page, id: SpacePageId): Promise<Locator> {
  const bar = await sidebar(page)
  const fold = bar.getByTestId("space-pages-fold")
  if (await fold.getAttribute("aria-expanded") !== "true") await fold.click()
  await bar.getByTestId(`space-page-${id}`).click()
  const shown = page.getByTestId("space-page")
  await expect(shown).toBeVisible()
  return shown
}

/** Opens the overview of the spaces from the settings menu. */
export async function openOverview(page: Page) {
  await openSettings(page)
  await page.getByTestId("open-spaces").click()
  await expect(page.getByTestId("spaces")).toBeVisible()
}

export const spaceRow = (page: Page, name: string) => page.getByTestId("space-row").filter({ has: page.getByRole("link", { name, exact: true }) })

/** Opens the limits of the space `name` from the overview. */
export async function openLimits(page: Page, name: string) {
  await openOverview(page)
  await spaceRow(page, name).getByRole("link", { name, exact: true }).click()
  await expect(page.getByTestId("limits-page")).toBeVisible()
}

export const limitRow = (page: Page, part: Part) => page.locator(`[data-testid="space-limit-row"][data-part="${part}"]`)
export const toast = (page: Page, said: string) => page.locator(TOAST).filter({ hasText: said }).first()

/** Fails when the page scrolls sideways, as it would on a phone when something overflows. */
export async function expectNoOverflow(page: Page) {
  expect(await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth)).toBeLessThanOrEqual(0)
}

/** Saves the open dialog and waits for the toast that says `said`. */
export async function save(page: Page, dialog: string, said: string) {
  await expectNoOverflow(page)
  await page.getByTestId(dialog).getByTestId("space-edit-save").click()
  await expect(page.getByTestId(dialog)).toHaveCount(0)
  await expect(toast(page, said)).toBeVisible()
}

/** Keeps what the page throws. */
export function pageErrors(page: Page): string[] {
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  return errors
}
