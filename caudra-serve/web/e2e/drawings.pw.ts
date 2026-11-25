import { expect, test, type BrowserContext, type Locator, type Page, type TestInfo } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { OTHER_BINDINGS, UNKNOWN_TYPES } from "../client/src/drawing/scene"
import { readOnlyText, shownAsText, STORED_VERSION } from "../src/media/drawing-words"
import { startSession } from "./actions"
import { DRAWING_FILE, DRAWING_PROMPT, DRAWING_REPLY } from "./model"
import { latestDrawing, shoot } from "./timeline"

const exec = promisify(execFile)
const SHOTS = "drawings"
const OK = 200
const CSP_VIOLATION = "CSP violation"
/** Where the page serves the fonts Excalidraw draws text in. */
const FONT_PATH = /^\/assets\/excalidraw-[0-9a-f]+\/fonts\//
const PICTURE_NAME = `${DRAWING_FILE}.png`
const BOUND_FILE = "bound.excalidraw"
const UNKNOWN_FILE = "unknown.excalidraw"
const UNKNOWN_TYPE = "hexagon"
const BOX = { id: "box", type: "rectangle", x: 0, y: 0, width: 200, height: 100 }
/** An arrow bound to `BOX` with the binding fields Excalidraw 0.18.1 writes. */
const OLDER_ARROW = { id: "link", type: "arrow", x: 200, y: 50, width: 120, height: 0, points: [[0, 0], [120, 0]], startBinding: { elementId: BOX.id, focus: 0, gap: 4 }, endBinding: null }

function drawingFile(elements: unknown[]): string {
  return JSON.stringify({ type: "excalidraw", version: 2, source: "e2e", elements, appState: {}, files: {} })
}

/** Signs in with every request to another origin refused, runs the drawing scenario in a new
 * repository named for `name`, and answers the repository, the page errors and policy violations,
 * the refused requests, and the status of each font file the page fetched. */
async function drawFlow(page: Page, context: BrowserContext, info: TestInfo, name: string) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, `${name}-${info.project.name}-${info.repeatEachIndex}`)
  await mkdir(root)
  await exec("git", ["init", "-b", name], { cwd: root, env: runtime.env })
  const errors: string[] = []
  const external: string[] = []
  const fonts: { path: string; status: number }[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  page.on("console", (message) => {
    if (message.text().startsWith(CSP_VIOLATION) || /Content Security Policy|violates.*directive/i.test(message.text())) errors.push(message.text())
  })
  page.on("response", (response) => {
    const { pathname } = new URL(response.url())
    if (FONT_PATH.test(pathname)) fonts.push({ path: pathname, status: response.status() })
  })
  await context.route("**/*", async (route) => {
    const url = route.request().url()
    if (new URL(url).origin === runtime.origin) return route.continue()
    external.push(url)
    await route.abort()
  })
  await page.addInitScript((prefix) => {
    document.addEventListener("securitypolicyviolation", (event) => console.error(`${prefix} ${event.violatedDirective} ${event.blockedURI}`))
  }, CSP_VIOLATION)
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, root)
  await page.getByTestId("prompt").fill(DRAWING_PROMPT)
  await page.getByTestId("send").click()
  await expect(page.getByText(DRAWING_REPLY, { exact: true })).toBeVisible()
  await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
  return { root, errors, external, fonts }
}

/** Expects `picture` to show an image the page decoded. */
async function expectDrawn(picture: Locator) {
  await expect(picture).toBeVisible()
  await expect.poll(() => picture.evaluate((image: HTMLImageElement) => image.complete && image.naturalWidth > 0)).toBe(true)
}

/** Loads the open session's page with `path` in a Files tab, and answers its drawing viewer. */
async function openInFiles(page: Page, path: string): Promise<Locator> {
  await page.goto(`${new URL(page.url()).pathname}?file=${path}`)
  return page.getByTestId("center-pane").getByTestId("drawing-viewer")
}

/** Expects the page to have drawn text in fonts it serves itself, each fetched whole. */
function expectFontsServed(fonts: { path: string; status: number }[]) {
  expect(fonts.length, "a label draws in a font the page serves").toBeGreaterThan(0)
  expect(fonts.filter(({ status }) => status !== OK)).toEqual([])
}

test("a drawing the agent draws shows on its chat card, and its stored versions open read-only in Artifacts and attach as a picture", async ({ page, context }, info) => {
  const { errors, external, fonts } = await drawFlow(page, context, info, "drawings")

  const card = await latestDrawing(page)
  await expectDrawn(card.getByTestId("drawing-thumbnail").getByRole("img", { name: DRAWING_FILE, exact: true }))
  await expect(card.getByText(DRAWING_FILE, { exact: true })).toBeVisible()
  await shoot(page, info, SHOTS, "card", card)

  await card.getByRole("button", { name: "Open in Artifacts", exact: true }).click()
  const panel = page.getByTestId("media-panel")
  const viewer = panel.getByTestId("drawing-viewer")
  await expect(viewer.getByRole("status"), "a chat card opens the version it shows").toHaveText(readOnlyText([STORED_VERSION]))
  await expectDrawn(viewer.getByRole("img", { name: DRAWING_FILE, exact: true }))
  const version = panel.getByRole("combobox", { name: "Version" })
  await expect(version, "create and add each left a version").toHaveValue("1")
  await shoot(page, info, SHOTS, "artifacts")

  await version.selectOption({ label: "Version 1" })
  await expect(viewer.getByRole("status")).toHaveText(readOnlyText([STORED_VERSION]))
  await expectDrawn(viewer.getByRole("img", { name: DRAWING_FILE, exact: true }))

  await panel.getByRole("button", { name: "Attach to chat", exact: true }).click()
  const added = page.locator("[data-sonner-toast]").filter({ hasText: `Added ${PICTURE_NAME} to the chat` })
  await added.getByRole("button", { name: "Open chat", exact: true }).click()
  await expect(page.getByTestId("attachment-chip").filter({ visible: true }).filter({ hasText: PICTURE_NAME })).toHaveCount(1)
  expectFontsServed(fonts)
  expect(errors).toEqual([])
  expect(external).toEqual([])
})

test("a drawing in the project draws in a Files tab, read-only where another version wrote it, and as text with why when it cannot draw", async ({ page, context }, info) => {
  const { root, errors, external, fonts } = await drawFlow(page, context, info, "drawing-files")
  await writeFile(join(root, BOUND_FILE), drawingFile([BOX, OLDER_ARROW]))
  await writeFile(join(root, UNKNOWN_FILE), drawingFile([BOX, { ...BOX, id: "shape", type: UNKNOWN_TYPE }]))
  const pane = page.getByTestId("center-pane")

  const viewer = await openInFiles(page, DRAWING_FILE)
  await expectDrawn(viewer.getByRole("img"))
  await expect(viewer.getByRole("status"), "the file the agent wrote opens with nothing to say").toHaveText("")
  await shoot(page, info, SHOTS, "files")
  await pane.getByRole("button", { name: "Source", exact: true }).click()
  await expect(viewer).toHaveCount(0)
  await pane.getByRole("button", { name: "Preview", exact: true }).click()
  await expectDrawn(viewer.getByRole("img"))

  await openInFiles(page, BOUND_FILE)
  await expect(viewer.getByRole("status")).toHaveText(readOnlyText([OTHER_BINDINGS]))
  await expectDrawn(viewer.getByRole("img"))

  await openInFiles(page, UNKNOWN_FILE)
  await expect(viewer.getByRole("status")).toHaveText(shownAsText(`${UNKNOWN_TYPES}: "${UNKNOWN_TYPE}"`))
  await expect(viewer.getByTestId("drawing-text")).toContainText(`"type":"${UNKNOWN_TYPE}"`)
  await expect(viewer.getByRole("img"), "a drawing that cannot draw whole never draws in part").toHaveCount(0)
  await shoot(page, info, SHOTS, "as-text")
  expectFontsServed(fonts)
  expect(errors).toEqual([])
  expect(external).toEqual([])
})
