import { test, expect, type Locator, type Page, type TestInfo } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { promisify } from "node:util"

import { APPLY_NOW, SAVE, SAVE_FOR_NEXT_START, changedElsewhereText, rolledBackText, yoursText } from "../client/src/computers/size"
import {
  ACTUAL_SIZE, CLIPBOARD_EMPTY, COPY_CLIPBOARD, CREATED_BY_AGENT, DESKTOP_LABEL, DESKTOP_YOURS, FIT, IDENTITY, MATCH_WINDOW_LABEL,
  PICTURE_CHOICES, resourcesText, screenText,
} from "../client/src/computers/text"
import { startSession } from "./actions"
import {
  COMPUTER_GREETING, COMPUTER_PROMPT, COMPUTER_SLOT, COMPUTER_TYPED, DESKTOP_CLICK_PROMPT, DESKTOP_CLICK_REPLY, DESKTOP_PROMPT,
  DESKTOP_REPLY, SLOTS_PATH,
} from "./model"
import { chooseTab, expectTabCount } from "./tabs"

const COMPUTERS_PAGE = "/hub/computers"
const PREDICT_KEY = "caudra-terminal-predict"
const NEVER_PREDICT = "never"
const TYPED = "hello from the computer"
const DEVICE_TOKEN = "caudra-device-token"
const CREATE_ASK = "computer.create("
const TERMINAL_ASK = "computer.terminal("
const SESSION_SETTINGS = "Session settings"
const PERMISSIONS_PICKER = "picker-permissions"
const ASK_MODE = "Ask"
const DESKTOP_TAB = "Desktop"
/** The first entry of the Keys menu: `KEY_COMBOS` in `src/computers/desktop-keys.tsx`. */
const TERMINAL_KEYS = "Terminal"
/** The refusal of the agent's input while the user holds the desktop: `DesktopError::UserHolds`. */
const USER_CONTROLS = "the user controls the desktop, so no input was sent"
/** Where Cargo puts a release build, whose server never runs the in-memory computers this spec needs. */
const RELEASE_BUILD = /[\\/]release[\\/]/
const KERNEL_DOWNLOADING = "Downloading the Linux kernel"
const LEFT = " left"
/** A catalog image the machine downloads on create, by the size its manifest gives. */
const DOWNLOAD_SIZE = /\d MB download$/
const CANCEL = "Cancel"
const OTHER_IMAGE = "Other image"
const LOAD_ARCHIVE = "Load from archive…"
/** The label an image's title is read from: `TITLE_LABEL` in `caudra-computer/src/catalog.rs`. */
const TITLE_LABEL = "ai.caudra.computer.title"
const ARCHIVE_FILE = "e2e-image.tar"
const ARCHIVE_TITLE = "Ubuntu with the e2e tools"
/** The size a computer gets from the default `[computers]` config: `caudra-config/src/computers.rs`. */
const CREATED_SIZE = { cpus: 2, memory_mib: 4096, disk_gib: 16 }
/** What the in-memory computers' machine has: `FAKE_MACHINE_*` in `caudra-computer/src/fake.rs`, which boots none with
 * more memory. */
const MACHINE_CPUS = 8
const MACHINE_MEMORY_GIB = 64
const MIB_PER_GIB = 1024
/** The bytes before a binary desktop frame's JSON header, which give its length. */
const HEADER_LENGTH_BYTES = 4
/** The ladder step Data saver pins: `DATA_SAVER_LEVEL` in `caudra-browser/src/ladder.rs`. */
const DATA_SAVER_LEVEL = 3
/** What a matched screen's sides are multiples of: `MATCH_STEP` in `client/src/computers/desktop.ts`. */
const MATCH_STEP = 8
const WIDE_SCREEN = { width: 1920, height: 1080 }
const FIRST_SCREEN = { width: 1280, height: 800 }

type FrameHeader = { level: number; still: boolean; codec: string; width: number; height: number }

interface Runtime {
  binary: string
  env: Record<string, string>
  project: string
  modelOrigin: string
}

const runtimeOf = async (): Promise<Runtime> => JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))

async function signIn(page: Page, runtime: Runtime) {
  const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
}

/** Removes computer `name`, stopping it first, so a failed run leaves nothing for the next project. */
async function removeComputer(page: Page, name: string) {
  await page.evaluate(async ([key, path]) => {
    await fetch(path, { method: "DELETE", headers: { Authorization: `Bearer ${localStorage.getItem(key)}` } })
  }, [DEVICE_TOKEN, `/api/n/self/computers/${name}?stop=true`] as const)
}

/** One server serves every project, so the kernel the first project downloads stays installed for the next, and each
 * project names its own computer. The server runs the in-memory computers `CAUDRA_COMPUTERS_FAKE` turns on, which
 * only a debug build has. */
test("a person downloads the kernel, creates a computer, types in its terminal, then stops and removes it", async ({ page }, testInfo) => {
  const runtime = await runtimeOf()
  test.skip(RELEASE_BUILD.test(runtime.binary), "a release build runs no in-memory computers")
  const name = `e2e-box-${testInfo.project.name}`
  const terminalTab = `[data-testid="terminal-tab"][data-computer="${name}"]`
  await page.addInitScript(([key, value]) => localStorage.setItem(key, value), [PREDICT_KEY, NEVER_PREDICT])
  await signIn(page, runtime)
  await startSession(page, runtime.project)
  try {
    await page.goto(COMPUTERS_PAGE)
    await createAndUse(page, name, terminalTab, testInfo)
  } finally {
    await removeComputer(page, name)
  }
})

test("an agent creates a computer, types in its terminal, and shows the terminal in front of the chat", async ({ page, request }, testInfo) => {
  const runtime = await runtimeOf()
  test.skip(RELEASE_BUILD.test(runtime.binary), "a release build runs no in-memory computers")
  const name = `e2e-agent-box-${testInfo.project.name}`
  const tabSelector = `[data-testid="terminal-tab"][data-computer="${name}"]`
  const terminalTab = page.locator(tabSelector).filter({ visible: true })
  const shown = terminalTab.and(page.locator('[aria-selected="true"]'))
  const card = page.getByTestId("permission-card")
  await page.addInitScript(([key, value]) => localStorage.setItem(key, value), [PREDICT_KEY, NEVER_PREDICT])
  await signIn(page, runtime)
  await expect(page.getByTestId("new-session-flow").filter({ visible: true })).toBeVisible()
  try {
    await page.goto(COMPUTERS_PAGE)
    await installKernel(page)
    await page.goto("/")
    await startSession(page, runtime.project)
    await askBeforeCalls(page)
    await request.post(`${runtime.modelOrigin}${SLOTS_PATH}`, { data: { [COMPUTER_SLOT]: name } })
    await page.getByTestId("prompt").fill(COMPUTER_PROMPT)
    await page.getByTestId("send").click()
    for (const asked of [CREATE_ASK, TERMINAL_ASK, COMPUTER_TYPED]) await allowOnce(card.filter({ hasText: asked }))
    await expect(shown).toBeVisible()
    await expect(card).toHaveCount(0)
    await expect(page.locator(".xterm-rows").filter({ visible: true })).toContainText(COMPUTER_GREETING)
    await page.getByTestId("terminal-screen").filter({ visible: true }).click()
    await page.keyboard.type("exit")
    await page.keyboard.press("Enter")
    await expectTabCount(page, (scope) => scope.locator(tabSelector), 0)

    await page.goto(COMPUTERS_PAGE)
    const row = page.locator(`[data-testid="computer-row"][data-computer="${name}"]`)
    await expect(row.getByTestId("computer-meta")).toContainText(CREATED_BY_AGENT)
  } finally {
    await request.post(`${runtime.modelOrigin}${SLOTS_PATH}`, { data: { [COMPUTER_SLOT]: null } })
    await removeComputer(page, name)
  }
})

test("a person watches the agent's desktop, takes it over so the agent's click is refused, then hands it back", async ({ page, context, request }, testInfo) => {
  const runtime = await runtimeOf()
  test.skip(RELEASE_BUILD.test(runtime.binary), "a release build runs no in-memory computers")
  const name = `e2e-desktop-${testInfo.project.name}`
  const slots = `${runtime.modelOrigin}${SLOTS_PATH}`
  await signIn(page, runtime)
  await expect(page.getByTestId("new-session-flow").filter({ visible: true })).toBeVisible()
  const watcher = await context.newPage()
  const frames = framesOf(watcher)
  try {
    await page.goto(COMPUTERS_PAGE)
    await installKernel(page)
    await page.goto("/")
    await startSession(page, runtime.project)
    await request.post(slots, { data: { [COMPUTER_SLOT]: name } })
    await send(page, DESKTOP_PROMPT)
    await expectTabCount(page, (scope) => scope.locator('[data-testid="computer-tab"]'), 1)
    await expectFrames(page)
    await chooseTab(page, (scope) => scope.locator('[data-testid="chat-tab"]'))
    await expect(page.getByText(DESKTOP_REPLY, { exact: true }).filter({ visible: true })).toBeVisible()

    await watcher.goto(`${COMPUTERS_PAGE}/self/${name}`)
    await watcher.getByRole("tab", { name: DESKTOP_TAB, exact: true }).click()
    await expectFrames(watcher)
    const owner = shown(watcher, "desktop-owner")
    const pointer = shown(watcher, "agent-pointer")

    await agentClicks(page, 1, "succeeded")
    await expect(pointer).toBeVisible()
    await expect(owner).toHaveAttribute("data-owner", "unclaimed")

    await desktopOf(watcher).click()
    await expect(owner).toHaveAttribute("data-owner", "user")
    await expect(shown(watcher, "desktop-strip")).toContainText(DESKTOP_YOURS)
    await expect(shown(watcher, "desktop-strip")).toHaveAttribute("data-state", "captured")
    await expect(shown(watcher, "desktop-keys")).toHaveAttribute("data-captured", "true")
    await expect(pointer).toBeHidden()
    await agentClicks(page, 2, "failed")
    await expect(page.getByTestId("tool-card").filter({ visible: true }).last()).toContainText(USER_CONTROLS)
    await expect(pointer).toBeHidden()

    await usesTheHeader(watcher)
    await choosesThePicture(watcher, frames, testInfo)
    await resizesTheDesktop(watcher, testInfo)

    await shown(watcher, "desktop-hand-back").first().click()
    await expect(owner).toHaveAttribute("data-owner", "unclaimed")
    await agentClicks(page, 3, "succeeded")
    await expect(pointer).toBeVisible()
  } finally {
    await request.post(slots, { data: { [COMPUTER_SLOT]: null } })
    await watcher.close()
    await removeComputer(page, name)
  }
})

const shown = (page: Page, testId: string) => page.getByTestId(testId).filter({ visible: true })

/** Opens Keys and leaves it with Escape, which lets the keyboard go and gives the focus back to Keys; copies the
 * desktop's clipboard, empty on the in-memory computer; and shows the desktop at 1:1, then fitted again. A phone's
 * narrow header keeps Clipboard and 1:1 in its ⋯ menu. */
async function usesTheHeader(page: Page) {
  const keys = shown(page, "desktop-keys")
  await keys.click()
  await expect(shown(page, "desktop-strip")).toHaveAttribute("data-state", "user")
  await expect(page.getByRole("menuitem", { name: TERMINAL_KEYS })).toBeVisible()
  await page.keyboard.press("Escape")
  await expect(keys).toBeFocused()

  const narrow = await shown(page, "desktop-clipboard").count() === 0
  await choose(page, narrow ? "desktop-more" : "desktop-clipboard", COPY_CLIPBOARD)
  await expect(page.getByText(CLIPBOARD_EMPTY, { exact: true })).toBeVisible()

  const viewport = page.locator(".desktop-viewport").filter({ visible: true })
  if (narrow) {
    await choose(page, "desktop-more", ACTUAL_SIZE)
    await expect(viewport).toHaveAttribute("data-scale", "actual")
    await choose(page, "desktop-more", FIT)
  } else {
    const actual = shown(page, "desktop-actual-size")
    await actual.click()
    await expect(actual).toHaveAttribute("aria-pressed", "true")
    await expect(viewport).toHaveAttribute("data-scale", "actual")
    await actual.click()
  }
  await expect(viewport).toHaveAttribute("data-scale", "fit")
}

/** Chooses `item` from the menu `trigger` opens, once the last menu finished closing: a closing menu still shows its
 * items, and a trigger clicked while it closes stays closed. */
async function choose(page: Page, trigger: string, item: string, role: "menuitem" | "menuitemradio" = "menuitem") {
  await expect(page.getByRole("menu")).toHaveCount(0)
  await shown(page, trigger).click()
  await page.getByRole(role, { name: item, exact: true }).click()
}

/** The headers of the desktop frames `page` receives from now on. */
function framesOf(page: Page): FrameHeader[] {
  const headers: FrameHeader[] = []
  page.on("websocket", (socket) =>
    socket.on("framereceived", ({ payload }) => {
      if (typeof payload === "string") return
      const length = payload.readUInt32BE(0)
      headers.push(JSON.parse(payload.subarray(HEADER_LENGTH_BYTES, HEADER_LENGTH_BYTES + length).toString()))
    }),
  )
  return headers
}

/** Opens ⋯ at the picture choices and saves it as `state`, then closes it. A phone's header must still show ⋯. */
async function shotMenu(page: Page, state: string, testInfo: TestInfo) {
  await expect(page.getByRole("menu")).toHaveCount(0)
  await shown(page, "desktop-more").click()
  await expect(page.getByRole("menuitemradio", { name: PICTURE_CHOICES.auto })).toBeVisible()
  await shot(page, state, testInfo)
  await page.keyboard.press("Escape")
}

/** Shows the desktop's settled screen lossless; then pins Data saver, which sends the whole screen again at its step and
 * keeps the stats badge quiet; tells the frames in the name's popover; and goes back to Auto. */
async function choosesThePicture(page: Page, frames: FrameHeader[], testInfo: TestInfo) {
  await expectMoreInHeader(page)
  await expect.poll(() => frames.some((frame) => frame.still && frame.codec === "png")).toBe(true)
  await shotMenu(page, "picture-menu", testInfo)
  const before = frames.length
  await choose(page, "desktop-more", PICTURE_CHOICES.dataSaver, "menuitemradio")
  await expect.poll(() => frames.slice(before).some((frame) => !frame.still && frame.level === DATA_SAVER_LEVEL)).toBe(true)
  await expect.poll(() => frames.slice(before).some((frame) => frame.still && frame.codec === "jpeg")).toBe(true)
  await shown(page, "desktop-more").click()
  await expect(page.getByRole("menuitemradio", { name: PICTURE_CHOICES.dataSaver })).toHaveAttribute("aria-checked", "true")
  await page.keyboard.press("Escape")
  await expect(page.getByRole("menu")).toHaveCount(0)

  await shown(page, "desktop-name").click()
  const facts = shown(page, "desktop-facts")
  await expect(facts).toContainText(IDENTITY.rate)
  await expect(facts).toContainText(IDENTITY.frames)
  await expectMoreInHeader(page)
  await shot(page, "picture-stats", testInfo)
  await page.keyboard.press("Escape")
  await choose(page, "desktop-more", PICTURE_CHOICES.auto, "menuitemradio")
}

/** Expects ⋯ within the desktop's header and the desktop unscrolled sideways, so a phone shows every header tool. */
async function expectMoreInHeader(page: Page) {
  const header = page.locator(".desktop-header").filter({ visible: true })
  await expect.poll(() => header.evaluate((element) => {
    const more = element.querySelector('[data-testid="desktop-more"]')!.getBoundingClientRect()
    const bounds = element.getBoundingClientRect()
    return more.left >= bounds.left && more.right <= bounds.right && element.closest(".desktop-view")!.scrollLeft === 0
  })).toBe(true)
}

/** The screen Match window asks for in a `width` by `height` viewport: `matchedSize` in
 * `client/src/computers/desktop.ts`, for a viewport within a desktop's bounds. */
const matched = (width: number, height: number) => screenText(Math.floor(width / MATCH_STEP) * MATCH_STEP, Math.floor(height / MATCH_STEP) * MATCH_STEP)

/** Gives the desktop a fixed size, then the viewport's, and puts back the size it started with. */
async function resizesTheDesktop(page: Page, testInfo: TestInfo) {
  const screen = shown(page, "desktop-name")
  await expect(screen).toContainText(screenText(FIRST_SCREEN.width, FIRST_SCREEN.height))
  await choose(page, "desktop-more", screenText(WIDE_SCREEN.width, WIDE_SCREEN.height), "menuitemradio")
  await expect(screen).toContainText(screenText(WIDE_SCREEN.width, WIDE_SCREEN.height))
  await expectFrames(page)
  await expectMoreInHeader(page)
  await shot(page, "resolution-wide", testInfo)

  await choose(page, "desktop-more", MATCH_WINDOW_LABEL, "menuitemradio")
  const viewport = page.locator(".desktop-viewport").filter({ visible: true })
  const fits = await viewport.evaluate((element) => [element.clientWidth, element.clientHeight] as const)
  await expect(screen).toContainText(matched(...fits))
  await shown(page, "desktop-more").click()
  await expect(page.getByRole("menuitemradio", { name: MATCH_WINDOW_LABEL })).toHaveAttribute("aria-checked", "true")
  await shot(page, "resolution-match", testInfo)
  await page.keyboard.press("Escape")

  await choose(page, "desktop-more", screenText(FIRST_SCREEN.width, FIRST_SCREEN.height), "menuitemradio")
  await expect(screen).toContainText(screenText(FIRST_SCREEN.width, FIRST_SCREEN.height))
}

const desktopOf = (page: Page) => page.locator(`canvas[aria-label="${DESKTOP_LABEL}"]`).filter({ visible: true })

/** Expects the desktop on `page` to have drawn a frame. */
async function expectFrames(page: Page) {
  await expect(desktopOf(page)).toHaveAttribute("data-frame", /^\d+$/)
}

async function send(page: Page, prompt: string) {
  await page.getByTestId("prompt").filter({ visible: true }).fill(prompt)
  await page.getByTestId("send").filter({ visible: true }).click()
}

/** Asks the agent for its `count`th click, and expects its call to end `status`. */
async function agentClicks(page: Page, count: number, status: "succeeded" | "failed") {
  await send(page, DESKTOP_CLICK_PROMPT)
  await expect(page.getByText(DESKTOP_CLICK_REPLY, { exact: true }).filter({ visible: true })).toHaveCount(count)
  await expect(page.getByTestId("tool-card").filter({ visible: true }).last()).toHaveAttribute("data-status", status)
}

/** Sets the session to ask before calls that need approval, since the e2e server runs with `--yolo`. A phone keeps
 * the pickers in the session settings dialog. */
async function askBeforeCalls(page: Page) {
  const settings = page.getByRole("button", { name: SESSION_SETTINGS, exact: true }).filter({ visible: true })
  const phone = await settings.isVisible()
  if (phone) await settings.click()
  const picker = page.getByTestId(PERMISSIONS_PICKER).filter({ visible: true })
  await picker.click()
  await page.getByRole("option", { name: ASK_MODE, exact: true }).click()
  await expect(picker).toHaveText(ASK_MODE)
  if (phone) await page.keyboard.press("Escape")
}

/** Allows the one ask `card` shows, which must be the only one on the page. */
async function allowOnce(card: Locator) {
  await expect(card).toBeVisible()
  await expect(card.page().getByTestId("permission-card")).toHaveCount(1)
  await card.locator('[data-kind="allow_once"]').click()
  await expect(card).toBeHidden()
}

/** Saves what `page` shows now as `state`, for a person to look at. */
async function shot(page: Page, state: string, testInfo: TestInfo) {
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS ?? tmpdir(), `${testInfo.project.name}-computers-${state}.png`), animations: "disabled" })
}

/** Downloads the kernel when it is missing, showing how the download goes, as the first project to get here does. */
async function installKernel(page: Page, testInfo?: TestInfo) {
  const runtimeCard = page.getByTestId("computers-runtime")
  const create = page.getByTestId("computer-new")
  await expect(runtimeCard.or(page.locator('[data-testid="computer-new"]:enabled'))).toBeVisible()
  if (await runtimeCard.isVisible()) {
    await expect(create).toBeDisabled()
    await page.getByTestId("computers-download-kernel").click()
    const progress = page.getByTestId("computers-kernel-progress")
    await expect(progress.getByTestId("transfer-title")).toHaveText(KERNEL_DOWNLOADING)
    await expect(progress.getByRole("progressbar")).toHaveAttribute("aria-valuenow", /\d/)
    if (testInfo) await shot(page, "kernel", testInfo)
    await expect(runtimeCard).toBeHidden()
  }
  await expect(create).toBeEnabled()
}

/** Writes a `docker save` archive of an image without layers, named `reference` and titled `title`. */
async function writeArchive(directory: string, reference: string, title: string): Promise<string> {
  await writeFile(join(directory, "manifest.json"), JSON.stringify([{ Config: "config.json", RepoTags: [reference], Layers: [] }]))
  await writeFile(join(directory, "config.json"), JSON.stringify({ config: { Labels: { [TITLE_LABEL]: title } } }))
  const archive = join(directory, ARCHIVE_FILE)
  await promisify(execFile)("tar", ["-cf", archive, "-C", directory, "manifest.json", "config.json"])
  return archive
}

/** Opens the New computer dialog and picks the image choice named `choice`. */
async function chooseImage(page: Page, choice: string | RegExp) {
  await page.getByTestId("computer-new").click()
  await page.getByTestId("computer-create-image").click()
  await page.getByRole("option", { name: choice }).click()
}

async function createFrom(page: Page, reference: string, name: string): Promise<Locator> {
  await chooseImage(page, OTHER_IMAGE)
  await page.getByTestId("computer-create-reference").fill(reference)
  await page.getByTestId("computer-create-name").fill(name)
  await page.getByTestId("computer-create-submit").click()
  await expect(page.getByTestId("computer-create-dialog")).toBeHidden()
  return page.locator(`[data-testid="computer-row"][data-computer="${name}"]`)
}

test("a person follows a create in the list, cancels one, sees one fail, and creates one from an archive", async ({ page }, testInfo) => {
  const runtime = await runtimeOf()
  test.skip(RELEASE_BUILD.test(runtime.binary), "a release build runs no in-memory computers")
  const project = testInfo.project.name
  const [paced, refused, loaded] = ["e2e-paced", "e2e-refused", "e2e-archive"].map((prefix) => `${prefix}-${project}`) as [string, string, string]
  /** Neither its name nor its title is a catalog image's, so the catalog's downloads stay downloads for the next
   * project. */
  const archived = `caudra/${loaded}:local`
  const directory = await mkdtemp(join(tmpdir(), "caudra-e2e-archive-"))
  await signIn(page, runtime)
  await expect(page.getByTestId("new-session-flow").filter({ visible: true })).toBeVisible()
  try {
    await page.goto(COMPUTERS_PAGE)
    await installKernel(page, testInfo)

    await page.getByTestId("computer-new").click()
    const hint = page.getByTestId("computer-create-unavailable")
    await page.getByTestId("computer-create-name").fill(paced)
    await expect(page.getByTestId("computer-create-submit")).toBeEnabled()
    await expect(hint).toBeHidden()
    await page.getByTestId("computer-create-image").click()
    await shot(page, "dialog-images", testInfo)
    const download = page.locator('[data-testid="computer-create-image-option"][data-availability="download"]').first()
    await expect(download).toContainText(DOWNLOAD_SIZE)
    await download.click()
    await expect(hint).toBeHidden()
    await expect(page.getByTestId("computer-create-submit")).toBeEnabled()
    await shot(page, "dialog", testInfo)
    await page.getByRole("button", { name: CANCEL, exact: true }).click()

    const downloading = await createFrom(page, `docker.io/library/${paced}:latest`, paced)
    await expect(downloading.getByTestId("computer-state")).toHaveAttribute("data-state", "creating")
    await expect(downloading.getByTestId("transfer-title")).toHaveText(new RegExp(`^Downloading docker.io/library/${paced}`))
    await expect(downloading.getByTestId("transfer-line")).toContainText(LEFT)
    await shot(page, "creating", testInfo)
    await downloading.getByTestId("computer-cancel").click()
    await expect(downloading).toBeHidden()

    const failing = await createFrom(page, `e2e.invalid/${refused}:latest`, refused)
    await expect(failing.getByTestId("computer-create-failed").locator("code")).toContainText(refused)
    await expect(failing.getByTestId("computer-retry")).toBeVisible()
    await expect(failing.getByTestId("computer-create-resumes")).toBeHidden()
    await shot(page, "failed", testInfo)
    await failing.getByTestId("computer-remove").click()
    await expect(failing).toBeHidden()

    await chooseImage(page, LOAD_ARCHIVE)
    const path = page.getByTestId("computer-create-archive")
    await path.fill(join(directory, "missing.tar"))
    await path.blur()
    await expect(page.getByTestId("computer-create-dialog")).toContainText(`No file at ${join(directory, "missing.tar")}`)
    await shot(page, "dialog-archive-missing", testInfo)
    await path.fill(await writeArchive(directory, archived, ARCHIVE_TITLE))
    await path.blur()
    await expect(page.getByTestId("computer-create-dialog")).toContainText(`${ARCHIVE_FILE} · `)
    await expect(page.getByTestId("computer-create-dialog")).toContainText(ARCHIVE_TITLE)
    await shot(page, "dialog-archive", testInfo)
    await page.getByTestId("computer-create-name").fill(loaded)
    await page.getByTestId("computer-create-submit").click()
    await expect(page.getByTestId("computer-create-dialog")).toBeHidden()
    const created = page.locator(`[data-testid="computer-row"][data-computer="${loaded}"]`)
    await expect(created.getByTestId("computer-state")).toHaveAttribute("data-state", "running")
    await expect(created.getByTestId("computer-meta")).toContainText(archived)
  } finally {
    await Promise.all([paced, refused, loaded].map((name) => removeComputer(page, name)))
    await rm(directory, { recursive: true, force: true })
  }
})

/** Sizes are in the in-memory machine's terms: more CPUs than it has wait for a restart, and more memory than it has fails
 * to boot. */
test("a person changes a computer's size while it is stopped, while it runs, through a restart that goes back, and after someone else did", async ({ page }, testInfo) => {
  const runtime = await runtimeOf()
  test.skip(RELEASE_BUILD.test(runtime.binary), "a release build runs no in-memory computers")
  const name = `e2e-size-${testInfo.project.name}`
  const dialog = page.getByTestId("computer-size-dialog")
  const save = page.getByTestId("computer-size-save")
  const diff = page.getByTestId("computer-size-diff")
  await signIn(page, runtime)
  await expect(page.getByTestId("new-session-flow").filter({ visible: true })).toBeVisible()
  try {
    await page.goto(COMPUTERS_PAGE)
    await installKernel(page)
    await page.getByTestId("computer-new").click()
    await page.getByTestId("computer-create-name").fill(name)
    await page.getByTestId("computer-create-submit").click()
    const row = page.locator(`[data-testid="computer-row"][data-computer="${name}"]`)
    await expect(row.getByTestId("computer-state")).toHaveAttribute("data-state", "running")
    await row.getByTestId("computer-stop").click()
    await expect(row.getByTestId("computer-start")).toBeVisible()

    const stopped = { ...CREATED_SIZE, cpus: CREATED_SIZE.cpus + 2, disk_gib: CREATED_SIZE.disk_gib * 2 }
    await row.getByTestId("computer-menu").click()
    await page.getByTestId("computer-change-size").click()
    await expect(dialog).toBeVisible()
    await page.getByTestId("computer-size-cpus-more").click()
    await page.getByTestId("computer-size-cpus-more").click()
    await page.getByTestId("computer-size-disk-double").click()
    await expect(page.getByTestId("computer-size-disk-final")).toBeVisible()
    await expect(diff).toContainText(`CPUs ${CREATED_SIZE.cpus} → ${stopped.cpus}`)
    await expect(diff).toContainText(`Disk ${CREATED_SIZE.disk_gib} GiB → ${stopped.disk_gib} GiB`)
    await expect(save).toHaveText(SAVE)
    await shot(page, "size-stopped", testInfo)
    await save.click()
    await expect(dialog).toBeHidden()
    await expect(row.getByTestId("computer-meta")).toContainText(resourcesText(stopped))
    await row.getByTestId("computer-start").click()
    await expect(row.getByTestId("computer-state")).toHaveAttribute("data-state", "running")

    await page.goto(`${COMPUTERS_PAGE}/self/${name}`)
    const size = page.getByTestId("computer-size")
    const changeSize = size.getByTestId("computer-change-size")
    const pending = page.getByTestId("computer-next-start")
    const waiting = { ...stopped, cpus: MACHINE_CPUS + 4 }
    await changeSize.click()
    await page.getByTestId("computer-size-cpus").fill(String(waiting.cpus))
    await expect(diff).toContainText(`CPUs ${stopped.cpus} → ${waiting.cpus} · after a restart`)
    await expect(page.getByTestId("computer-size-machine")).toContainText(`has ${MACHINE_CPUS} CPUs`)
    await expect(save).toHaveText(SAVE_FOR_NEXT_START)
    await expect(page.getByTestId("computer-size-restart")).toBeEnabled()
    await shot(page, "size-running", testInfo)
    await save.click()
    await expect(dialog).toBeHidden()
    await expect(pending).toHaveText(`Next start: ${waiting.cpus} CPUs`)
    await expect(size).toContainText(resourcesText(stopped))
    await shot(page, "size-next-start", testInfo)

    const unbootable = MACHINE_MEMORY_GIB + 32
    await changeSize.click()
    await expect(page.getByTestId("computer-size-cpus")).toHaveValue(String(waiting.cpus))
    await page.getByTestId("computer-size-memory_mib").fill(String(unbootable))
    await expect(diff).toContainText(`Memory ${CREATED_SIZE.memory_mib / MIB_PER_GIB} GiB → ${unbootable} GiB · after a restart`)
    await expect(page.getByTestId("computer-size-machine").filter({ hasText: `has ${MACHINE_MEMORY_GIB} GiB` })).toBeVisible()
    await page.getByTestId("computer-size-restart").click()
    const restart = page.getByTestId("computer-size-restart-confirm")
    await expect(restart).toBeVisible()
    await shot(page, "size-restart-confirm", testInfo)
    await restart.click()
    await expect(page.getByTestId("computer-size-rolled-back")).toContainText(rolledBackText(waiting, false))
    await expect(pending).toBeHidden()
    await expect(size).toContainText(resourcesText(waiting))
    await shot(page, "size-rolled-back", testInfo)

    const theirs = { ...waiting, cpus: CREATED_SIZE.cpus }
    const mine = { cpus: MACHINE_CPUS - 2 }
    const resized = await page.evaluate(async ([key, path, named, cpus]) => {
      const headers = { Authorization: `Bearer ${localStorage.getItem(key)}`, "Content-Type": "application/json" }
      const listed: { id: string; name: string; revision: number }[] = await (await fetch(path, { headers })).json()
      const computer = listed.find((each) => each.name === named)!
      const body = JSON.stringify({ id: computer.id, revision: computer.revision, cpus, policy: "now" })
      return (await fetch(`${path}/${named}/size`, { method: "POST", headers, body })).status
    }, [DEVICE_TOKEN, "/api/n/self/computers", name, theirs.cpus] as const)
    expect(resized).toBe(200)
    await expect(size).toContainText(resourcesText(theirs))
    await page.getByTestId("computer-size-memory_mib").fill(String(CREATED_SIZE.memory_mib / MIB_PER_GIB))
    await page.getByTestId("computer-size-cpus").fill(String(mine.cpus))
    const changed = page.getByTestId("computer-size-changed")
    await expect(changed).toContainText(changedElsewhereText(waiting, theirs))
    await expect(changed).toContainText(yoursText(waiting, mine))
    await expect(save).toBeDisabled()
    await shot(page, "size-changed", testInfo)
    await page.getByTestId("computer-size-review").click()
    await expect(changed).toBeHidden()
    await expect(diff).toContainText(`CPUs ${theirs.cpus} → ${mine.cpus} · now`)
    await expect(save).toHaveText(APPLY_NOW)
    await save.click()
    await expect(dialog).toBeHidden()
    await expect(size).toContainText(resourcesText({ ...theirs, ...mine }))
  } finally {
    await removeComputer(page, name)
  }
})

async function createAndUse(page: Page, name: string, terminalTab: string, testInfo: TestInfo) {
  await installKernel(page, testInfo)
  const create = page.getByTestId("computer-new")
  await create.click()
  await page.getByTestId("computer-create-name").fill(name)
  const dialog = page.getByTestId("computer-create-dialog")
  await dialog.getByTestId("disposable-network").click()
  await dialog.getByTestId("firewall-preset-web").click()
  await expect(dialog.getByTestId("computer-create-submit")).toBeDisabled()
  await dialog.getByTestId("disposable-network-consent").click()
  await page.getByTestId("computer-create-submit").click()
  await expect(page.getByTestId("computer-create-dialog")).toBeHidden()
  const row = page.locator(`[data-testid="computer-row"][data-computer="${name}"]`)
  await expect(row.getByTestId("computer-state")).toHaveAttribute("data-state", "running")

  await expect(row.getByTestId("computer-firewall")).toContainText("Restricted · 2")
  await row.getByTestId("computer-open-terminal").click()
  const tab = page.locator(terminalTab).filter({ visible: true })
  await expect(tab).toBeVisible()
  await page.getByTestId("terminal-screen").click()
  await expect(page.locator(".xterm-helper-textarea")).toBeFocused()
  await page.keyboard.type(TYPED)
  await page.keyboard.press("Enter")
  await expect(page.locator(".xterm-rows")).toContainText(TYPED)
  await page.keyboard.type("exit")
  await page.keyboard.press("Enter")
  await expectTabCount(page, (scope) => scope.locator(terminalTab), 0)

  await page.goto(COMPUTERS_PAGE)
  await row.getByTestId("computer-stop").click()
  await expect(row.getByTestId("computer-start")).toBeVisible()
  await row.getByTestId("computer-menu").click()
  await page.getByTestId("computer-remove").click()
  await page.getByTestId("computer-remove-confirm").click()
  await expect(row).toBeHidden()
}
