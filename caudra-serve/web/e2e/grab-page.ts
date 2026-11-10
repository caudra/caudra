import { expect, type Page } from "@playwright/test"
import { createServer } from "node:http"
import { join } from "node:path"

export const INFO = "w8a info line"
export const WARNING = "w8a warning line"
export const ERROR = "w8a uncaught boom"
export const LOG_BUTTON = { x: 141, y: 38 }
export const SAVE_BUTTON = { x: 141, y: 94 }
const FIXTURE = `<!doctype html><html><head><meta name="viewport" content="width=device-width,initial-scale=1"><title>Grab fixture</title><style>body{margin:0;padding:16px;font:16px system-ui;background:#fafafa;color:#222}button{display:block;box-sizing:border-box;width:250px;height:44px;margin:0 0 12px;font:16px system-ui}</style></head><body><button id="log" onclick="console.info('${INFO}');console.warn('${WARNING}');setTimeout(()=>{throw new Error('${ERROR}')})">Log messages</button><button id="save" class="save">Save changes</button></body></html>`

type Point = { x: number; y: number }

export async function shot(page: Page, name: string) {
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${name}.png`), animations: "disabled" })
}

/** Client coordinates of `at`, a point of the page in viewport CSS pixels. */
async function onCanvas(page: Page, at: Point) {
  const canvas = page.getByTestId("browser-canvas")
  const box = (await canvas.boundingBox())!
  const logical = await canvas.evaluate((element) => Number(element.style.aspectRatio.split("/")[0]))
  return { box, position: { x: (at.x * box.width) / logical, y: (at.y * box.width) / logical } }
}

export async function canvasClick(page: Page, at: Point, phone: boolean, shift = false) {
  const canvas = page.getByTestId("browser-canvas")
  const { position } = await onCanvas(page, at)
  if (phone) await canvas.tap({ position })
  else await canvas.click({ position, modifiers: shift ? ["Shift"] : [] })
}

export async function dragArea(page: Page, from: Point, to: Point) {
  await expect(page.getByTestId("browser-area-select")).toBeVisible()
  const start = await onCanvas(page, from)
  const end = await onCanvas(page, to)
  await page.mouse.move(start.box.x + start.position.x, start.box.y + start.position.y)
  await page.mouse.down()
  await page.mouse.move(end.box.x + end.position.x, end.box.y + end.position.y, { steps: 4 })
  await page.mouse.up()
}

/** Adds the screenshot the editor opened with, without marks. */
export async function addScreenshot(page: Page) {
  await expect(page.getByTestId("annotate-canvas")).toHaveAttribute("width", /\d+/)
  const editor = page.getByRole("dialog")
  await editor.getByRole("button", { name: "Add", exact: true }).click()
  await expect(editor).toHaveCount(0)
}

/** A page with a Log messages button and a Save changes button, served on loopback. */
export async function grabFixture() {
  const server = createServer((_, response) => {
    response.writeHead(200, { "Content-Type": "text/html" })
    response.end(FIXTURE)
  })
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve))
  return {
    url: `http://127.0.0.1:${(server.address() as { port: number }).port}/`,
    close: () => new Promise<void>((resolve) => { server.close(() => resolve()); server.closeAllConnections() }),
  }
}

/** Opens the browser tab's ⋮ menu and returns it. */
export async function openBrowserMenu(page: Page) {
  await page.getByRole("button", { name: "Browser menu", exact: true }).click()
  const menu = page.getByRole("menu", { name: "Browser menu" })
  await expect(menu).toBeVisible()
  return menu
}

/** Switches the browser tab from the default DOM view to the screencast and waits for a frame. */
export async function showScreencast(page: Page) {
  await (await openBrowserMenu(page)).getByRole("menuitemradio", { name: "Screencast", exact: true }).click()
  await expect(page.getByTestId("browser-canvas")).toHaveAttribute("data-frame", /\d+/)
}

/** Opens a browser tab beside the open session and loads `url` in it. */
export async function openBrowserTab(page: Page, url: string) {
  await page.getByRole("button", { name: "New tab", exact: true }).click()
  await page.getByTestId("new-browser-tab").click()
  const address = page.getByRole("textbox", { name: "Browser address" })
  await expect(address).toBeEnabled()
  await address.fill(url)
  await address.press("Enter")
  await expect(page.getByRole("tab", { name: /Grab fixture/, selected: true })).toBeVisible()
}
