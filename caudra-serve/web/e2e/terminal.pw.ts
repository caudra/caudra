import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { promisify } from "node:util"

import { FONT_SIZE_KEY } from "../client/src/store/terminals"
import { COPY, PASTE, PASTE_FIELD, SELECT_ALL, TOUCH_PASTE_HINT, pasteKeys } from "../src/terminal/clipboard"
import { DEFAULT_FONT_SIZE } from "../client/src/terminal/font-size"
import { finger, pinch } from "./finger"
import { expectTabCount, openNewTab } from "./tabs"
import { startSession } from "./actions"

const TITLE = "osc title"
const KEY_PASTED = "pasted with keys"
const MENU_PASTED = "pasted from the menu"
const SELECTED = "select-me"
const LOCAL_ECHO = "Local echo"
const FIRST_CELL = { x: 4, y: 4 }
const TRACKING = "tracking"
const TRACKING_COMMAND = "track''ing"
const MOUSE_READ = "mouse read"
const MOUSE_COMMAND = "'mouse 'read"
/** A press and a release, each `ESC [ M` and three bytes. */
const MOUSE_REPORT_BYTES = 12
/** The Paste item, named with the key beside it. */
const PASTE_ITEM = `${PASTE} ${pasteKeys(false)}`
const COPIED = "copied by a program"
const COPIED_LIVE = "copied after the reload"
const KEPT = "copied by the person"
const DONE = "replayed"
const COLOURED = "truecolour"
const RED = [255, 0, 0]
const BLUE = [0, 0, 255]
const LAST_LINE = 300
/** How many rows a finger drags the scrollback down. */
const DRAGGED_ROWS = 10
/** The X10 report of a wheel turned up, `ESC [ M` then its button byte. */
const WHEEL_UP = 96
const WHEEL_READ = "wheel"
const WHEEL_REPORT_BYTES = 6
const PINCH_FROM_PX = 80
const PINCH_TO_PX = 200
/** A phone GPU's name, which the page draws on with WebGL. */
const PHONE_GPU = "Adreno (TM) 740"
/** The full-size canvas xterm's WebGL renderer keeps over the screen for links. */
const LINK_LAYER = "xterm-link-layer"
const ASK_SCHEME = String.raw`printf '\033[?996n'; read -rs -d n r; printf '%q\n' "$r"`
const WORD = "word42"
const SHOWN = "word shown"
const BAR_PASTED = "pasted from the bar"
/** Longer than the page's long press, which selects the word under the finger. */
const HELD_MS = 700
const SELECTION_BAR = "Selection"
const DRAG_READ = "drag read"
/** What a program that asked for SGR drag reports reads, up to the release's final `m` and without the escapes:
 * the left button pressed on the first cell, dragged two rows down, and released. */
const DRAG_REPORTS = "[<0;1;1M[<32;1;3M[<0;1;3"
const DRAG_COMMAND = `clear; printf '\\033[?1002h\\033[?1006h'; echo ${TRACKING_COMMAND}; read -rs -d m m; printf '\\033[?1002l\\033[?1006l'; printf 'drag'' read %s\\n' "\${m//$'\\e'/}"`

async function e2eRuntime() {
  return JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
}

/** Signs in on the page served from `origin`, the test's own by default. */
async function signIn(page: Page, origin = "") {
  const runtime = await e2eRuntime()
  const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`${origin}/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, runtime.project)
}

async function openTerminal(page: Page) {
  await openNewTab(page, "new-terminal")
  await expect(page.locator(".xterm-helper-textarea")).toBeFocused()
}

/** A shell command that names its terminal's tab `title`. */
function titleCommand(title: string): string {
  return `printf '\\033]2;%s\\007' '${title}'`
}

/** Runs `command` in the focused terminal. */
async function run(page: Page, command: string) {
  await page.keyboard.type(command)
  await page.keyboard.press("Enter")
}

test("a program names its tab, reports progress, copies, and rings a hidden tab", async ({ page, context }, info) => {
  test.skip(info.project.name !== "desktop", "one viewport covers what the page does with OSC")
  await context.grantPermissions(["clipboard-read", "clipboard-write"])
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  await signIn(page)
  await openTerminal(page)
  const tab = page.getByTestId("terminal-tab")

  await run(page, `printf '\\033]2;${TITLE}\\007\\033]9;4;1;42\\007'`)
  await expect(tab).toContainText(TITLE)
  await expect(page.getByTestId("terminal-progress")).toHaveText("42%")

  await run(page, `printf '\\033]52;c;%s\\007' "$(printf '${COPIED}' | base64)"`)
  await expect.poll(() => page.evaluate(() => navigator.clipboard.readText())).toBe(COPIED)
  await expect(page.locator("[data-sonner-toast]").filter({ hasText: `The terminal copied ${COPIED.length} characters` })).toBeVisible()
  await expect(page.locator("[data-sonner-toast]").filter({ hasText: COPIED })).toHaveCount(0)

  await run(page, "printf '\\033]9;4;0\\007'; sleep 2; printf '\\007'")
  await expect(page.getByTestId("terminal-progress")).toHaveCount(0)
  await page.getByTestId("chat-tab").click()
  await expect(page.getByTestId("terminal-attention")).toBeVisible()
  await tab.click()
  await expect(page.getByTestId("terminal-attention")).toHaveCount(0)
  await page.getByTestId("close-terminal").click()
  await expect(tab).toHaveCount(0)
  expect(errors).toEqual([])
})

test("Ctrl+D in a shell closes its tab on every page", async ({ page, context }, info) => {
  test.skip(info.project.name !== "desktop", "one viewport covers a shell that exits")
  await signIn(page)
  await openTerminal(page)
  await run(page, `echo ${DONE}`)
  await expect(page.locator(".xterm-rows")).toContainText(DONE)
  const other = await context.newPage()
  await other.goto("/")
  await expect(other.getByTestId("terminal-tab")).toHaveCount(1)

  await page.keyboard.press("Control+D")

  await expect(page.getByTestId("terminal-tab")).toHaveCount(0)
  await expect(other.getByTestId("terminal-tab")).toHaveCount(0)
  await other.close()
})

test("a reload shows the terminal again without copying what it copied before", async ({ page, context }, info) => {
  test.skip(info.project.name !== "desktop", "one viewport covers the replay")
  await context.grantPermissions(["clipboard-read", "clipboard-write"])
  await signIn(page)
  await openTerminal(page)
  const clipboard = () => page.evaluate(() => navigator.clipboard.readText())
  const copy = (text: string) => run(page, `printf '\\033]52;c;%s\\007' "$(printf '${text}' | base64)"; echo ${DONE}`)
  await copy(COPIED)
  await expect.poll(clipboard).toBe(COPIED)
  await page.evaluate((text) => navigator.clipboard.writeText(text), KEPT)

  await page.reload()
  await page.getByTestId("terminal-tab").click()
  await expect(page.locator(".xterm-rows")).toContainText(DONE)
  const afterReplay = await clipboard()
  await page.locator(".xterm-helper-textarea").focus()
  await copy(COPIED_LIVE)

  expect(afterReplay).toBe(KEPT)
  await expect.poll(clipboard).toBe(COPIED_LIVE)
  // The copy's notice can cover the tab's close button.
  await page.getByTestId("close-terminal").dispatchEvent("click")
  await expect(page.getByTestId("terminal-tab")).toHaveCount(0)
})

test("an open terminal answers with the page theme after a system change", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "one viewport covers scheme reports")
  await page.emulateMedia({ colorScheme: "light" })
  await signIn(page)
  await openTerminal(page)
  try {
    const rows = page.locator(".xterm-rows")
    await run(page, ASK_SCHEME)
    await expect(rows).toContainText("[?997;2")
    await page.emulateMedia({ colorScheme: "dark" })
    await expect(page.locator("html")).toHaveClass(/\bdark\b/)
    await run(page, ASK_SCHEME)
    await expect(rows).toContainText("[?997;1")
  } finally {
    await page.getByTestId("close-terminal").dispatchEvent("click")
    await expect(page.getByTestId("terminal-tab")).toHaveCount(0)
  }
})

test("Ctrl+V pastes, a selection copies, and the right-click menu copies and pastes", async ({ page, context }, info) => {
  test.skip(info.project.name !== "desktop", "one viewport covers the clipboard")
  await context.grantPermissions(["clipboard-read", "clipboard-write"])
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  await signIn(page)
  await openTerminal(page)
  const tab = page.getByTestId("terminal-tab")
  const clipboard = () => page.evaluate(() => navigator.clipboard.readText())
  const setClipboard = (text: string) => page.evaluate((text) => navigator.clipboard.writeText(text), text)
  const rows = page.locator(".xterm-rows > div")
  const screen = (await page.getByTestId("terminal-screen").locator(".xterm-screen").boundingBox())!
  const firstCell = { x: screen.x + FIRST_CELL.x, y: screen.y + FIRST_CELL.y }

  await setClipboard(titleCommand(KEY_PASTED))
  await page.keyboard.press("Control+V")
  await page.keyboard.press("Enter")
  await expect(tab).toContainText(KEY_PASTED)

  await run(page, `clear; printf '${SELECTED}\\n'`)
  await expect(rows.first()).toHaveText(SELECTED)
  await page.mouse.dblclick(firstCell.x, firstCell.y)
  await expect.poll(clipboard).toBe(SELECTED)

  await setClipboard(titleCommand(MENU_PASTED))
  await page.mouse.click(firstCell.x, firstCell.y, { button: "right" })
  const menu = page.getByRole("menu")
  for (const item of [COPY, PASTE_ITEM, SELECT_ALL, LOCAL_ECHO]) await expect(menu.getByRole("menuitem", { name: item, exact: true })).toBeVisible()
  await menu.getByRole("menuitem", { name: PASTE_ITEM, exact: true }).click()
  await expect(menu).toHaveCount(0)
  await expect(page.locator(".xterm-helper-textarea")).toBeFocused()
  await page.keyboard.press("Enter")
  await expect(tab).toContainText(MENU_PASTED)

  await run(page, `clear; printf '\\033[?1000h'; echo ${TRACKING_COMMAND}; read -rsn${MOUSE_REPORT_BYTES} m; printf '\\033[?1000l'; echo ${MOUSE_COMMAND}`)
  await expect(rows.filter({ hasText: new RegExp(`^${TRACKING}$`) })).toHaveCount(1)
  await page.keyboard.down("Shift")
  await page.mouse.click(firstCell.x, firstCell.y, { button: "right" })
  await page.keyboard.up("Shift")
  await expect(menu).toBeVisible()
  await page.keyboard.press("Escape")
  await expect(menu).toHaveCount(0)
  await page.mouse.click(firstCell.x, firstCell.y, { button: "right" })
  await expect(rows.filter({ hasText: new RegExp(`^${MOUSE_READ}$`) })).toHaveCount(1)
  await expect(menu).toHaveCount(0)

  await page.getByTestId("close-terminal").click()
  await expect(tab).toHaveCount(0)
  expect(errors).toEqual([])
})

test("the DOM renderer draws 24-bit colours within the page's policy", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "one viewport covers the renderer")
  await page.emulateMedia({ colorScheme: "dark" })
  await page.addInitScript(() => {
    const violations: string[] = []
    ;(window as unknown as { violations: string[] }).violations = violations
    document.addEventListener("securitypolicyviolation", (event) => violations.push(event.violatedDirective))
    const getContext = HTMLCanvasElement.prototype.getContext
    HTMLCanvasElement.prototype.getContext = function (this: HTMLCanvasElement, kind: string, ...rest: unknown[]) {
      return kind === "webgl2" ? null : getContext.call(this, kind, ...rest)
    } as typeof getContext
  })
  await signIn(page)
  await openTerminal(page)

  try {
    await run(page, `printf '\\033[38;2;${RED.join(";")};48;2;${BLUE.join(";")}m${COLOURED}\\033[m\\n'`)
    const cell = page.locator(".xterm-rows span", { hasText: new RegExp(`^${COLOURED}$`) })
    const foreground = `rgb(${RED.join(", ")})`
    const background = `rgb(${BLUE.join(", ")})`
    await expect(cell).toHaveCSS("color", foreground)
    await expect(cell).toHaveCSS("background-color", background)
    await page.emulateMedia({ colorScheme: "light" })
    await expect(cell).not.toHaveCSS("color", foreground)
    await expect(cell).toHaveCSS("background-color", background)
    expect(await page.evaluate(() => (window as unknown as { violations: string[] }).violations)).toEqual([])
  } finally {
    await page.getByTestId("close-terminal").dispatchEvent("click")
    await expect(page.getByTestId("terminal-tab")).toHaveCount(0)
  }
})

test("a finger scrolls the scrollback or turns a program's wheel, and a pinch sizes the text", async ({ page }, info) => {
  test.skip(info.project.name !== "phone", "the phone covers touch")
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  const columns: number[] = []
  page.on("request", (request) => {
    if (request.method() === "PUT" && /\/api\/n\/self\/terminals\/\d+$/.test(request.url())) columns.push(request.postDataJSON().cols)
  })
  await signIn(page)
  await openNewTab(page, "new-terminal")
  const field = page.locator(".xterm-helper-textarea")
  const screen = page.getByTestId("terminal-screen").locator(".xterm-screen")
  const rows = page.locator(".xterm-rows > div")
  const box = (await screen.boundingBox())!
  const middle = [box.x + box.width / 2, box.y + box.height / 2] as const
  await page.touchscreen.tap(...middle)
  await expect(field).toBeFocused()
  const line = (text: string | number) => rows.filter({ hasText: new RegExp(`^${text}$`) })

  await run(page, `clear; seq 1 ${LAST_LINE}`)
  await expect(line(LAST_LINE)).toHaveCount(1)
  const rowHeight = (await rows.first().boundingBox())!.height
  const touch = await finger(page)
  await touch.hold(middle, [middle[0], middle[1] + (DRAGGED_ROWS * rowHeight) / 2], [middle[0], middle[1] + DRAGGED_ROWS * rowHeight])
  await touch.lift()
  await expect(line(LAST_LINE)).toHaveCount(0)
  await expect(line(LAST_LINE - DRAGGED_ROWS)).toHaveCount(1)

  await run(page, `clear; printf '\\033[?1000h'; echo ${TRACKING_COMMAND}; read -rsn${WHEEL_REPORT_BYTES} m; printf '\\033[?1000l'; printf '${WHEEL_READ} %d\\n' "'\${m:3:1}"`)
  await expect(line(TRACKING)).toHaveCount(1)
  await touch.hold(middle, [middle[0], middle[1] + 1.5 * rowHeight])
  await touch.lift()
  await expect(line(`${WHEEL_READ} ${WHEEL_UP}`)).toHaveCount(1)
  await touch.detach()

  const before = columns.at(-1)!
  await pinch(page, middle, PINCH_FROM_PX, PINCH_TO_PX)
  await expect.poll(() => columns.at(-1)).toBeLessThan(before)
  const kept = Number(await page.evaluate((key) => localStorage.getItem(key), FONT_SIZE_KEY))
  expect(kept).toBeGreaterThan(DEFAULT_FONT_SIZE)
  await page.reload()
  await expect(page.locator(".xterm-rows")).toHaveCSS("font-size", `${kept}px`)

  await page.getByTestId("close-terminal").filter({ visible: true }).click()
  await expectTabCount(page, (scope) => scope.getByTestId("terminal-tab"), 0)
  expect(errors).toEqual([])
})

/** Has the page draw its terminals with WebGL, as on a phone. Headless Chromium draws WebGL with SwiftShader, which
 * the page leaves to the DOM renderer, so it reads a phone's GPU. */
async function drawWithWebGl(page: Page) {
  await page.addInitScript((gpu) => {
    const RENDERER = 0x1f01
    const UNMASKED_RENDERER = 0x9246
    for (const kind of [WebGLRenderingContext, WebGL2RenderingContext]) {
      const getParameter = kind.prototype.getParameter
      kind.prototype.getParameter = function (this: WebGLRenderingContext, name: number) {
        return name === RENDERER || name === UNMASKED_RENDERER ? gpu : getParameter.call(this, name)
      }
    }
    const getContext = HTMLCanvasElement.prototype.getContext
    HTMLCanvasElement.prototype.getContext = function (this: HTMLCanvasElement, kind: string, attributes?: WebGLContextAttributes) {
      return getContext.call(this, kind, attributes && { ...attributes, failIfMajorPerformanceCaveat: false })
    } as typeof getContext
  }, PHONE_GPU)
}

test("what the page draws over a WebGL screen takes the finger, not xterm's layers", async ({ page }, info) => {
  test.skip(info.project.name !== "phone", "the phone covers touch")
  await drawWithWebGl(page)
  await signIn(page)
  await openNewTab(page, "new-terminal")
  await expect(page.locator(`canvas.${LINK_LAYER}`)).toHaveCount(1)

  const hit = await page.getByTestId("terminal-screen").evaluate((screen) => {
    const cover = screen.appendChild(document.createElement("div"))
    cover.style.cssText = "position: absolute; inset: 0"
    const box = cover.getBoundingClientRect()
    const found = document.elementFromPoint(box.x + box.width / 2, box.y + box.height / 2)
    cover.remove()
    return found === cover ? null : `${found?.tagName}.${found?.className}`
  })
  expect(hit).toBeNull()

  await page.getByTestId("close-terminal").filter({ visible: true }).click()
  await expectTabCount(page, (scope) => scope.getByTestId("terminal-tab"), 0)
})

/** Opens a terminal that shows `WORD` on its first row, and gives a long press on it. */
async function showWord(page: Page) {
  await openNewTab(page, "new-terminal")
  const screen = (await page.getByTestId("terminal-screen").locator(".xterm-screen").boundingBox())!
  await page.touchscreen.tap(screen.x + screen.width / 2, screen.y + screen.height / 2)
  await expect(page.locator(".xterm-helper-textarea")).toBeFocused()
  await run(page, `clear; printf '${WORD}\\n'; ${titleCommand(SHOWN)}`)
  await expect(page).toHaveTitle(new RegExp(SHOWN))
  const touch = await finger(page)
  return async () => {
    await touch.hold([screen.x + FIRST_CELL.x, screen.y + FIRST_CELL.y])
    await page.waitForTimeout(HELD_MS)
    await touch.lift()
  }
}

function selectionBar(page: Page, label: string) {
  return page.getByRole("group", { name: SELECTION_BAR }).getByRole("button", { name: label, exact: true })
}

test("a long press on a WebGL screen selects a word, whose bar copies it and pastes", async ({ page, context }, info) => {
  test.skip(info.project.name !== "phone", "the phone covers touch")
  await context.grantPermissions(["clipboard-read", "clipboard-write"])
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  await drawWithWebGl(page)
  await signIn(page)
  const longPress = await showWord(page)
  await expect(page.locator(`canvas.${LINK_LAYER}`)).toHaveCount(1)
  const clipboard = () => page.evaluate(() => navigator.clipboard.readText())

  await longPress()
  await expect(page.getByRole("menu")).toHaveCount(0)
  await selectionBar(page, COPY).tap()
  await expect.poll(clipboard).toBe(WORD)
  await expect(page.locator("[data-sonner-toast]").filter({ hasText: `Copied ${WORD.length} characters` })).toBeVisible()
  await expect(selectionBar(page, COPY)).toHaveCount(0)

  // The page reads the clipboard after the tap, so the pasted command ends its own line rather than wait for Enter.
  await run(page, "bind 'set enable-bracketed-paste off'")
  await page.evaluate((text) => navigator.clipboard.writeText(`${text}\n`), titleCommand(BAR_PASTED))
  await longPress()
  await selectionBar(page, PASTE).tap()
  await expect(page).toHaveTitle(new RegExp(BAR_PASTED))
  await expect(page.locator(".xterm-helper-textarea")).toBeFocused()

  await page.getByTestId("close-terminal").filter({ visible: true }).click()
  await expectTabCount(page, (scope) => scope.getByTestId("terminal-tab"), 0)
  expect(errors).toEqual([])
})

test("over plain HTTP, the bar copies a word and its Paste opens a field the browser pastes into", async ({ page }, info) => {
  test.skip(info.project.name !== "phone", "the phone covers touch")
  const runtime = await e2eRuntime()
  test.skip(!runtime.insecureOrigin, "This machine has no IPv4 address other than loopback to serve the page on.")
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  await signIn(page, runtime.insecureOrigin)
  expect(await page.evaluate(() => [isSecureContext, typeof navigator.clipboard])).toEqual([false, "undefined"])
  const longPress = await showWord(page)

  await longPress()
  await selectionBar(page, COPY).tap()
  await expect(page.locator("[data-sonner-toast]").filter({ hasText: `Copied ${WORD.length} characters` })).toBeVisible()

  await page.keyboard.type(titleCommand(""))
  await longPress()
  await selectionBar(page, PASTE).tap()
  const field = page.getByRole("textbox", { name: PASTE_FIELD })
  await expect(field).toHaveAttribute("placeholder", TOUCH_PASTE_HINT)
  await field.focus()
  await page.keyboard.press("ControlOrMeta+V")
  await expect(field).toHaveCount(0)
  await expect(page.locator(".xterm-helper-textarea")).toBeFocused()
  await page.keyboard.press("Enter")
  await expect(page).toHaveTitle(new RegExp(WORD))

  await page.getByTestId("close-terminal").filter({ visible: true }).click()
  await expectTabCount(page, (scope) => scope.getByTestId("terminal-tab"), 0)
  expect(errors).toEqual([])
})

test("a long press and drag in a program that takes the mouse press, drag and release its button, with no bar", async ({ page }, info) => {
  test.skip(info.project.name !== "phone", "the phone covers touch")
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  await signIn(page)
  await openNewTab(page, "new-terminal")
  const screen = (await page.getByTestId("terminal-screen").locator(".xterm-screen").boundingBox())!
  await page.touchscreen.tap(screen.x + screen.width / 2, screen.y + screen.height / 2)
  await expect(page.locator(".xterm-helper-textarea")).toBeFocused()
  const rows = page.locator(".xterm-rows > div")

  await run(page, DRAG_COMMAND)
  await expect(rows.filter({ hasText: new RegExp(`^${TRACKING}$`) })).toHaveCount(1)
  const rowHeight = (await rows.first().boundingBox())!.height
  const cell = (row: number) => [screen.x + FIRST_CELL.x, screen.y + FIRST_CELL.y + row * rowHeight] as const
  const touch = await finger(page)
  await touch.hold(cell(0))
  await page.waitForTimeout(HELD_MS)
  await touch.move(cell(2))
  await touch.lift()
  await touch.detach()
  await expect(rows.filter({ hasText: `${DRAG_READ} ${DRAG_REPORTS}` })).toHaveCount(1)
  await expect(selectionBar(page, COPY)).toHaveCount(0)

  await page.getByTestId("close-terminal").filter({ visible: true }).click()
  await expectTabCount(page, (scope) => scope.getByTestId("terminal-tab"), 0)
  expect(errors).toEqual([])
})
