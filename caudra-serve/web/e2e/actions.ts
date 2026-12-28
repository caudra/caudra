import { expect, type Locator, type Page } from "@playwright/test"

import { ACTION_LOG_GLOBAL, type ActionEntry, type ActionLogView, type Summary } from "../client/src/lib/action-log"

const SESSION_PATH = /\/sessions\/[^/?]+/
const PICK_STEP_MS = 5_000
const ADD_TO_SESSION = "Add to session"
const TOAST = "[data-sonner-toast]"
const MORE_ACTIONS = "More actions"
const SAVE_TO_PROJECT = "Save to project"
const SESSION_SETTINGS = "Session settings"
const PERMISSIONS_PICKER = "picker-permissions"
const ASK_MODE = "Ask"

/** Starts a session in `root` from the session starter the page shows,
 * sending `prompt` as its first message when given, and answers the new
 * session's path once its chat shows. */
export function startSession(page: Page, root: string, prompt?: string): Promise<string> {
  return startSessionIn(page, page, root, prompt)
}

/** The button in `scope` that adds its source, or the `what` of it, to the session the button
 * names in one click. */
export function addToSession(scope: Page | Locator, what?: string): Locator {
  const controls = scope.getByRole("group", { name: ADD_TO_SESSION, exact: true }).filter({ visible: true })
  return (what === undefined ? controls : controls.filter({ hasText: `Add ${what} to ` })).getByRole("button").first()
}

/** Asks to save what the Artifacts `panel` shows to the project. */
export async function saveToProject(panel: Locator) {
  await panel.getByRole("button", { name: MORE_ACTIONS, exact: true }).click()
  await panel.page().getByRole("menuitem", { name: SAVE_TO_PROJECT, exact: true }).click()
}

/** The toast that says `label` went to a session. */
export function addedToast(page: Page, label: string): Locator {
  return page.locator(TOAST).filter({ hasText: `Added ${label} to ` })
}

/** Like `startSession`, with the starter found inside `scope`. */
export async function startSessionIn(page: Page, scope: Page | Locator, root: string, prompt?: string): Promise<string> {
  const before = new URL(page.url()).pathname
  const flow = await choosePlace(scope, root)
  if (prompt !== undefined) await flow.getByTestId("starter-prompt").fill(prompt)
  await flow.getByTestId("new-session").click()
  const path = await sessionAfter(page, before)
  await expect(page.getByTestId("prompt").filter({ visible: true }).first()).toBeVisible()
  return path
}

/** Sets the session to ask before calls that need approval, since the e2e server runs with `--yolo`. A phone keeps
 * the pickers in the session settings dialog. */
export async function askBeforeCalls(page: Page) {
  const settings = page.getByRole("button", { name: SESSION_SETTINGS, exact: true }).filter({ visible: true })
  const phone = await settings.isVisible()
  if (phone) await settings.click()
  const picker = page.getByTestId(PERMISSIONS_PICKER).filter({ visible: true })
  await picker.click()
  await page.getByRole("option", { name: ASK_MODE, exact: true }).click()
  await expect(picker).toHaveText(ASK_MODE)
  if (phone) await page.keyboard.press("Escape")
}

/** Waits for the page to route to a session other than the one at path
 * `before`, and answers its path. */
export async function sessionAfter(page: Page, before: string): Promise<string> {
  await page.waitForURL((url) => SESSION_PATH.test(url.pathname) && url.pathname !== before)
  return new URL(page.url()).pathname
}

/** Points the session starter shown inside `scope` at the directory `root`
 * through its place picker, and answers the starter. */
export async function choosePlace(scope: Page | Locator, root: string): Promise<Locator> {
  const flow = scope.getByTestId("new-session-flow").filter({ visible: true })
  await expect(flow).toBeVisible()
  const chip = flow.getByTestId("place-chip")
  const picker = await openPlacePicker(chip)
  await picker.getByRole("button", { name: "Browse folders…" }).first().click()
  const folders = flow.page().getByTestId("folder-picker")
  await expect(folders.getByTestId("folder-pick")).toBeEnabled()
  await folders.getByTestId("folder-path").fill(root)
  await folders.getByTestId("folder-pick").click()
  await expect(chip).toHaveAttribute("title", root, { timeout: PICK_STEP_MS })
  await expect(chip).toHaveAttribute("aria-expanded", "false")
  return flow
}

/** Opens the place picker of the session starter whose place chip is `chip`, unless it is open,
 * once the starter knows its places: until then the picker may still open itself. */
export async function openPlacePicker(chip: Locator): Promise<Locator> {
  await expect(chip).toHaveAttribute("aria-busy", "false")
  if ((await chip.getAttribute("aria-expanded")) !== "true") await chip.click()
  return chip.page().getByTestId("place-picker").filter({ visible: true })
}

export async function showProjectList(scope: Page | Locator): Promise<Locator> {
  const switcher = scope.getByTestId("scope-switcher")
  if (await switcher.getAttribute("aria-expanded") !== "true") await switcher.click()
  await expect(switcher).toHaveAttribute("aria-expanded", "true")
  await expect(switcher).toHaveAccessibleName(/^Back to sessions/)
  await expect(scope.getByTestId("session-search")).toBeHidden()
  const tree = scope.getByTestId("scope-projects")
  await expect(tree).toBeVisible()
  return tree
}

export async function unfold(item: Locator): Promise<void> {
  const chevron = item.getByTestId("fold-project")
  if ((await chevron.getAttribute("aria-expanded")) !== "true") await chevron.click()
  await expect(chevron).toHaveAttribute("aria-expanded", "true")
}

export async function expectSessionList(scope: Page | Locator): Promise<void> {
  await expect(scope.getByTestId("scope-switcher")).toHaveAttribute("aria-expanded", "false")
  await expect(scope.getByTestId("scope-switcher")).toHaveAccessibleName(/^Switch project or worktree/)
  await expect(scope.getByTestId("scope-projects")).toBeHidden()
  await expect(scope.getByTestId("session-search")).toBeVisible()
}

/** Pastes `text` into `input` through a clipboard event, as a paste from the system clipboard arrives. */
export async function pasteText(input: Locator, text: string) {
  await input.evaluate((element, text) => {
    const data = new DataTransfer()
    data.setData("text/plain", text)
    element.dispatchEvent(new ClipboardEvent("paste", { clipboardData: data, bubbles: true, cancelable: true }))
  }, text)
}

/** The effects of `type` the page's chat ran so far, as its action log summarized them. */
export function loggedEffects(page: Page, type: string): Promise<Summary[]> {
  return page.evaluate(
    ({ global, type }) =>
      ((window as unknown as Record<string, ActionLogView | undefined>)[global]?.entries() ?? []).flatMap((entry) =>
        entry.effects.filter((effect) => effect.type === type)
      ),
    { global: ACTION_LOG_GLOBAL, type }
  )
}

/** What the page's chat logged after the entry numbered `seq`; every entry for 0. */
export function loggedSince(page: Page, seq: number): Promise<ActionEntry[]> {
  return page.evaluate(
    ({ global, seq }) => (window as unknown as Record<string, ActionLogView | undefined>)[global]?.since(seq) ?? [],
    { global: ACTION_LOG_GLOBAL, seq }
  )
}

/** The number of the last entry the page's chat logged, or 0. */
export async function lastLogged(page: Page): Promise<number> {
  return (await loggedSince(page, 0)).at(-1)?.seq ?? 0
}
