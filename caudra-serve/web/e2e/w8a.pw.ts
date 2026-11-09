import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { createServer } from "node:http"
import { join } from "node:path"
import { promisify } from "node:util"

import { CITE_FOLLOWUP, CITE_FOLLOWUP_REPLY } from "./model"

const exec = promisify(execFile)
const INFO = "w8a info line"
const WARNING = "w8a warning line"
const ERROR = "w8a uncaught boom"
const LOG_BUTTON = { x: 141, y: 38 }
const SAVE_BUTTON = { x: 141, y: 94 }
const SAVE_MARGIN = { x: 135, y: 28 }
const SELECTED = "Text selected in the built-in browser"
const COPIED_TEXT = "Copied the text"
const FIXTURE = `<!doctype html><html><head><meta name="viewport" content="width=device-width,initial-scale=1"><title>Grab fixture</title><style>body{margin:0;padding:16px;font:16px system-ui;background:#fafafa;color:#222}button{display:block;box-sizing:border-box;width:250px;height:44px;margin:0 0 12px;font:16px system-ui}</style></head><body><button id="log" onclick="console.info('${INFO}');console.warn('${WARNING}');setTimeout(()=>{throw new Error('${ERROR}')})">Log messages</button><button id="save" class="save">Save changes</button></body></html>`

async function shot(page: Page, name: string) {
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${name}.png`), animations: "disabled" })
}

async function canvasClick(page: Page, at: { x: number; y: number }, phone: boolean, shift = false) {
  const canvas = page.getByTestId("browser-canvas")
  const box = (await canvas.boundingBox())!
  const logical = await canvas.evaluate((element) => Number(element.style.aspectRatio.split("/")[0]))
  const position = { x: (at.x * box.width) / logical, y: (at.y * box.width) / logical }
  if (phone) await canvas.tap({ position })
  else await canvas.click({ position, modifiers: shift ? ["Shift"] : [] })
}

async function dragArea(page: Page, from: { x: number; y: number }, to: { x: number; y: number }) {
  const box = (await page.getByTestId("browser-canvas").boundingBox())!
  const logical = await page.getByTestId("browser-canvas").evaluate((element) => Number(element.style.aspectRatio.split("/")[0]))
  const client = (at: { x: number; y: number }) => [box.x + (at.x * box.width) / logical, box.y + (at.y * box.width) / logical] as const
  await expect(page.getByTestId("browser-area-select")).toBeVisible()
  await page.mouse.move(...client(from))
  await page.mouse.down()
  await page.mouse.move(...client(to), { steps: 4 })
  await page.mouse.up()
}

async function fixture() {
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

test("browser grabs an element into the composer and shows the page console", async ({ page }, info) => {
  test.setTimeout(120_000)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const project = join(runtime.project, `w8a-${info.project.name}`)
  const phone = info.project.name !== "desktop"
  await mkdir(project, { recursive: true })
  await exec("git", ["init", "-b", "w8a-test"], { cwd: project, env: runtime.env })
  await writeFile(join(project, "fixture.txt"), "w8a\n")
  const app = await fixture()
  const prompts: { prompt: { type: string; text?: string; resource?: { uri: string; text?: string } }[] }[] = []
  const errors: string[] = []
  const grabbed: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  const shots: { kind: string; match?: string; selectors: string[] }[] = []
  page.on("websocket", (socket) => socket.on("framereceived", ({ payload }) => {
    if (typeof payload !== "string") return
    if (payload.startsWith('{"type":"screenshot"')) {
      const { area, context } = JSON.parse(payload)
      shots.push({ kind: area.kind, match: context?.match?.selector, selectors: context?.elements.map((element: { selector: string }) => element.selector) ?? [] })
    }
    if (!payload.startsWith('{"type":"grab"')) return
    const message = JSON.parse(payload)
    grabbed.push(message.payload?.selector ?? `error: ${message.error}`)
  }))
  page.on("console", (message) => { if (message.type() === "error" && /Content Security Policy|violates.*directive/i.test(message.text())) errors.push(message.text()) })
  page.on("websocket", (socket) => socket.on("framesent", ({ payload }) => {
    if (typeof payload !== "string" || !payload.includes("session/prompt")) return
    const frame = JSON.parse(payload)
    if (frame.method === "session/prompt") prompts.push(frame.params)
  }))
  try {
    const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
    await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
    await page.evaluate(() => document.addEventListener("securitypolicyviolation", (event) => console.error(`CSP violation: ${event.violatedDirective}`)))
    await expect(page.getByTestId("new-session-flow")).toBeVisible()
    if (!await page.getByTestId("cwd").isVisible()) await page.getByText("Advanced directory", { exact: true }).click()
    await page.getByTestId("cwd").fill(project)
    await page.getByTestId("new-session").click()
    const input = page.getByTestId("prompt")
    await expect(input).toBeVisible()

    await page.getByRole("button", { name: "New tab", exact: true }).click()
    await page.getByTestId("new-browser-tab").click()
    const grab = page.getByRole("button", { name: "Grab", exact: true })
    const address = page.getByRole("textbox", { name: "Browser address" })
    await expect(address).toBeEnabled()
    await address.fill(app.url)
    await address.press("Enter")
    await expect(page.getByTestId("browser-canvas")).toHaveAttribute("data-frame", /\d+/)
    await expect(page.getByRole("tab", { name: /Grab fixture/, selected: true })).toBeVisible()

    await page.getByRole("tab", { name: "DOM (experimental)", exact: true }).click()
    const copy = page.frameLocator('iframe[title="DOM browser page"]')
    await expect(copy.locator("#save")).toBeVisible()
    await grab.click()
    await expect(grab).toHaveAttribute("aria-pressed", "true")
    if (!phone) {
      await copy.locator("#save").hover()
      await expect(page.getByTestId("browser-dom-highlight")).toContainText("button#save.save")
      await shot(page, `${info.project.name}-w8a-dom-grabbing`)
      await copy.locator("#log").click({ modifiers: ["Shift"] })
      await expect.poll(() => grabbed).toEqual(["#log"])
      await expect(grab).toHaveAttribute("aria-pressed", "true")
    }
    if (phone) await copy.locator("#save").tap()
    else await copy.locator("#save").click()
    await expect.poll(() => grabbed.at(-1)).toBe("#save")
    await expect(grab).toHaveAttribute("aria-pressed", "false")
    await expect(page.getByTestId("browser-dom-highlight")).toHaveCount(0)
    if (!phone) {
      await page.context().grantPermissions(["clipboard-read", "clipboard-write"])
      await copy.locator("#save").evaluate((element) => getSelection()!.selectAllChildren(element))
      await copy.locator("#save").click({ button: "right" })
      await page.getByRole("menuitem", { name: "Add selection to chat" }).click()
      await expect(page.locator("[data-sonner-toast]").filter({ hasText: "Added Selection: Save changes" })).toBeVisible()
      await copy.locator("#save").click({ button: "right" })
      await expect(page.getByRole("menuitem", { name: "Copy link address" })).toHaveCount(0)
      await page.getByRole("menuitem", { name: "Copy text" }).click()
      await expect(page.locator("[data-sonner-toast]").filter({ hasText: COPIED_TEXT })).toBeVisible()
      expect(await page.evaluate(() => navigator.clipboard.readText())).toBe("Save changes")
    }
    const domGrabs = grabbed.length
    await page.getByRole("tab", { name: "Screencast", exact: true }).click()
    await expect(page.getByRole("tab", { name: "Screencast", exact: true })).toHaveAttribute("aria-selected", "true")
    await expect(page.getByTestId("browser-canvas")).toHaveAttribute("data-frame", /\d+/)

    await canvasClick(page, LOG_BUTTON, phone)
    const toggle = page.getByRole("button", { name: /^Console, 1 error, 1 warning$/ })
    await expect(toggle).toBeVisible()
    await expect(page.getByTestId("console-badge")).toHaveText("2")
    await toggle.click()
    const messages = page.getByRole("list", { name: "Console messages" })
    await expect(messages.locator('li[data-level="info"]')).toContainText(INFO)
    await expect(messages.locator('li[data-level="warning"]')).toContainText(WARNING)
    await expect(messages.locator('li[data-level="error"]')).toContainText(ERROR)
    await page.getByRole("group", { name: "Console level" }).getByRole("button", { name: "Errors", exact: true }).click()
    await expect(messages.locator("li")).toHaveCount(1)
    await shot(page, `${info.project.name}-w8a-console`)
    await page.emulateMedia({ colorScheme: "dark" })
    await shot(page, `${info.project.name}-w8a-console-dark`)
    await page.emulateMedia({ colorScheme: "light" })
    await messages.getByRole("button", { name: "Cite error in the composer" }).click()
    await expect(page.locator("[data-sonner-toast]").filter({ hasText: "Added Console error" })).toBeVisible()
    if (phone) await page.keyboard.press("Escape")
    else await toggle.click()
    await expect(messages).toHaveCount(0)

    await grab.click()
    await expect(grab).toHaveAttribute("aria-pressed", "true")
    await page.keyboard.press("Escape")
    await expect(grab).toHaveAttribute("aria-pressed", "false")
    await grab.click()
    await expect(page.getByRole("status").filter({ hasText: "add it to the composer" })).toBeVisible()
    await shot(page, `${info.project.name}-w8a-grabbing`)
    if (!phone) {
      await canvasClick(page, LOG_BUTTON, phone, true)
      await expect.poll(() => grabbed.slice(domGrabs)).toEqual(["#log"])
      await expect(grab).toHaveAttribute("aria-pressed", "true")
    }
    await canvasClick(page, SAVE_BUTTON, phone)
    await expect.poll(() => grabbed.at(-1)).toBe("#save")
    const added = page.locator("[data-sonner-toast]").filter({ hasText: /Added .*save.* to the composer/ }).last()
    await expect(added).toBeVisible()
    await expect(grab).toHaveAttribute("aria-pressed", "false")
    await page.emulateMedia({ colorScheme: "dark" })
    await shot(page, `${info.project.name}-w8a-grabbed-dark`)
    await page.emulateMedia({ colorScheme: "light" })

    const screenshot = page.getByRole("button", { name: "Screenshot", exact: true })
    await screenshot.click()
    await page.getByRole("menuitem", { name: "Visible page" }).click()
    await expect(page.locator("[data-sonner-toast]").filter({ hasText: "visible page with its elements" })).toBeVisible()
    await expect.poll(() => shots.map((taken) => taken.kind)).toEqual(["visible"])
    expect(shots[0].selectors).toContain("#save")
    await screenshot.click()
    await page.getByRole("menuitem", { name: "Select area" }).click()
    const selecting = page.getByRole("status").filter({ hasText: "Drag over the page" })
    await expect(selecting).toBeVisible()
    await page.keyboard.press("Escape")
    await expect(selecting).toHaveCount(0)
    await screenshot.click()
    await page.getByRole("menuitem", { name: "Select area" }).click()
    await dragArea(page, { x: SAVE_BUTTON.x - SAVE_MARGIN.x, y: SAVE_BUTTON.y - SAVE_MARGIN.y }, { x: SAVE_BUTTON.x + SAVE_MARGIN.x, y: SAVE_BUTTON.y + SAVE_MARGIN.y })
    const area = page.locator("[data-sonner-toast]").filter({ hasText: "selected area with its elements" })
    await expect(area).toBeVisible()
    await expect.poll(() => shots.map((taken) => taken.kind)).toEqual(["visible", "region"])
    expect(shots[1].match).toBe("#save")
    await shot(page, `${info.project.name}-w8a-screenshot`)
    await area.getByRole("button", { name: "Open chat" }).click()

    const chips = page.getByTestId("context-chip")
    await expect(chips.filter({ hasText: "Console error" })).toHaveCount(1)
    await expect(chips.filter({ hasText: "Screenshot elements" })).toHaveCount(2)
    await expect(page.getByTestId("attachment-chip").filter({ hasText: "Screenshot of" })).toHaveCount(2)
    await expect(chips.filter({ hasText: "Selection:" })).toHaveCount(phone ? 0 : 1)
    await expect(chips.filter({ hasText: /#log/ }).first()).toHaveCount(phone ? 0 : 1)
    await expect(chips.filter({ hasText: /save/ }).first()).toContainText(app.url)
    await shot(page, `${info.project.name}-w8a-chips`)
    await input.fill(CITE_FOLLOWUP)
    await input.press("Enter")
    await expect(page.getByText(CITE_FOLLOWUP_REPLY, { exact: true })).toBeVisible()
    const resources = prompts.find((entry) => entry.prompt.some((block) => block.text === CITE_FOLLOWUP))!.prompt.flatMap((block) => block.resource ? [block.resource] : [])
    const elements = resources.filter((resource) => resource.text?.startsWith("Element picked"))
    expect(elements.map((element) => element.uri)).toEqual(elements.map(() => app.url))
    const selector = elements.map((element) => element.text!.match(/^Selector: (.+)$/m)![1]).find((picked) => picked.includes("save"))!
    expect(resources.some((resource) => resource.text?.startsWith(SELECTED))).toBe(!phone)
    const sentSelector = JSON.stringify(selector).slice(1, -1)
    await expect
      .poll(async () =>
        (await readFile(join(process.env.E2E_ARTIFACTS!, "model.jsonl"), "utf8"))
          .split("\n")
          .filter(Boolean)
          .map((line) => JSON.stringify(JSON.parse(line).userMessages ?? []))
          .some((messages) => messages.includes(CITE_FOLLOWUP) && messages.includes(sentSelector) && messages.includes(ERROR))
      )
      .toBe(true)
    expect(errors).toEqual([])
  } finally {
    await app.close()
  }
})
