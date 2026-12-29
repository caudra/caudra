import { expect, test, type CDPSession, type Locator, type Page } from "./test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { createServer } from "node:http"
import { join } from "node:path"
import { promisify } from "node:util"

import { finger } from "./finger"
import { openBrowserMenu, showScreencast } from "./grab-page"
import { chooseTab, closeTabList, expectTabCount, openNewTab, tabsOf } from "./tabs"
import { startSession } from "./actions"

/** `AGENT_PROTOCOL_VERSION` in caudra-browser/src/agent.rs. */
const AGENT_PROTOCOL_VERSION = 24
const UNSANDBOXED = "Running without Chromium's sandbox:"
const SELECT_PATH = "/select"
const SELECT_LINE = "alpha bravo charlie delta"
const FIRST_WORD = "alpha"
const SELECT_LINE_WIDTH = 400
const SELECT_LINE_HEIGHT = 30
/** Keeps presses clear of the panel divider left of the view, which takes a press beside it. */
const SELECT_LINE_INDENT = 40
/** Inside the first character of the line, so a press puts the caret before it. */
const LINE_START = SELECT_LINE_INDENT + 4
/** Past the line's text and inside its box, so a drag there selects to the end. */
const LINE_END = SELECT_LINE_INDENT + SELECT_LINE_WIDTH - 10
const DRAG_STEPS = 5
/** The desktop toolbar is one row, so the page starts this close below the toolbar's top edge. */
const TOOLBAR_HEIGHT_LIMIT = 56
/** `NO_PAGE` in src/browser/page.tsx. */
const NO_PAGE = "Open a page first."
const COOKIE_SET_PATH = "/cookie-set"
const COOKIE_PATH = "/cookie"
const COOKIE = "seen=1"
const COOKIE_SET = "Cookie set"
const COOKIE_TITLE = "Cookie: "
const NO_COOKIE = "none"
const DOWNLOAD_PATH = "/download"
const DOWNLOAD_NAME = "browser-test.txt"
const DOWNLOAD_BODY = "A browser download"
const CAPTURES_TITLE = "Captures fixture"
const SLOWER_CPU = 4
const ROUTED_URL = "*/blocked-by-the-agent"
/** Past one poll of the page's captures list, `CAPTURES_POLL_MS` in src/browser/captures.tsx. */
const CAPTURES_SHOWN_MS = 15_000
const SHARED_PROFILE = "e2e-shared"
/** `PROJECT_PROFILE` in src/browser/profile-picker.tsx. */
const PROJECT_PROFILE = "Project profile"
/** The session the agent's calls in the handoff test come from, which the server cannot name. */
const WAITER = "e2e-waiter"
/** `THE_AGENT` in client/src/browser/hold.ts. */
const THE_AGENT = "The agent"
/** `NOTE` in src/browser/hold.tsx. */
const NOTE_FIELD = "Tell the agent what you did, optional"
const NOTE = "Logged in, carry on"
const HANDOFF_TITLE = "Handoff fixture"
const HANDOFF_REASON = "log in to the shop"
const PEN_PATH = "/pen"
const PEN_TITLE = "Pen fixture"
const PEN_CLICK = "Click the page"
const HOVER_LABEL = "Hover here"
const PEN_BOX_WIDTH = 250
const PEN_BUTTON_HEIGHT = 44
const HOVER_TOP = 60
const HOVER_HEIGHT = 80
const HOVER_STEPS = 5
/** The pressure a mouse reported as a pen presses with. */
const PEN_PRESSURE = 0.5
const SCREENCAST_SOCKET = "/viewer/screencast/connect"
/** What Chromium's DevTools throws when its sandbox refuses it the page's cache storage. */
const DEVTOOLS_STORAGE_REFUSAL = /^SecurityError: Failed to read the 'caches' property/

interface Runtime {
  binary: string
  env: Record<string, string>
  project: string
  origin: string
}

async function signIn(page: Page, runtime: Runtime) {
  const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], {
    env: runtime.env,
    cwd: runtime.project
  })
  const fragment = stdout.match(/http:\/\/127\.0\.0\.1:\d+\/(#code=[A-Za-z0-9_-]+)/)![1]
  await page.goto(`/${fragment}`)
  await startSession(page, runtime.project)
}

/** Opens a new browser tab beside the chat, adding the session's directory
 * as a project when it is none yet. */
async function newBrowserTab(page: Page, phone: boolean) {
  if (phone)
    await page
      .getByRole("navigation", { name: "Workspace", exact: true })
      .getByRole("button", { name: "Tabs", exact: true })
      .click()
  await openNewTab(page, "new-browser-tab")
  await expect(page.getByRole("region", { name: "Built-in browser" })).toBeVisible()
}

/** The row of `port` in `scope`, after showing every row, since a busy machine lists more
 * servers than a section shows at first. */
async function portRow(scope: Locator, port: string) {
  await expect(scope.getByTestId("browser-port").first()).toBeVisible()
  for (const more of await scope.getByRole("button", { name: "Show all", exact: true }).all()) await more.click()
  return scope.locator(`[data-port="${port}"]`)
}

/** Shows the chat tab, which lets the browser tab's viewer go. */
async function showChat(page: Page) {
  await chooseTab(page, (scope) => scope.getByTestId("chat-tab"))
  await expect(page.getByRole("region", { name: "Built-in browser" })).toHaveCount(0)
}

async function fixture() {
  const state = { text: "", clicks: 0, scroll: 0, focused: false, choice: "one", nestedScroll: 0, selected: "", hovers: 0 }
  const server = createServer(async (request, response) => {
    if (request.url === "/event") {
      const chunks: Buffer[] = []
      for await (const chunk of request) chunks.push(Buffer.from(chunk))
      Object.assign(state, JSON.parse(Buffer.concat(chunks).toString()))
      response.end("ok")
    } else if (request.url === "/not-html") {
      response.writeHead(200, { "Content-Type": "text/plain" })
      response.end("This is a plain text document.")
    } else if (request.url === SELECT_PATH) {
      response.writeHead(200, { "Content-Type": "text/html" })
      response.end(`<!doctype html><title>Select fixture</title>
        <style>body{margin:0}p{margin:0 0 0 ${SELECT_LINE_INDENT}px;width:${SELECT_LINE_WIDTH}px;font:20px/${SELECT_LINE_HEIGHT}px monospace;white-space:nowrap}</style>
        <p>${SELECT_LINE}</p>
        <script>let pending=Promise.resolve();document.addEventListener('selectionchange',()=>{const selected=String(getSelection());pending=pending.then(()=>fetch('/event',{method:'POST',body:JSON.stringify({selected})}))})</script>`)
    } else if (request.url === PEN_PATH) {
      response.writeHead(200, { "Content-Type": "text/html" })
      response.end(`<!doctype html><title>${PEN_TITLE}</title>
        <style>body{margin:0;font:16px system-ui}button,div{box-sizing:border-box;display:block;margin:0 0 0 ${SELECT_LINE_INDENT}px;width:${PEN_BOX_WIDTH}px}button{height:${PEN_BUTTON_HEIGHT}px}#hover{margin-top:${HOVER_TOP - PEN_BUTTON_HEIGHT}px;height:${HOVER_HEIGHT}px;background:#afc9f0;cursor:pointer}</style>
        <button onclick="report({clicks:++clicks})">${PEN_CLICK}</button><div id="hover" onmouseenter="report({hovers:++hovers})">${HOVER_LABEL}</div>
        <script>let clicks=0,hovers=0,pending=Promise.resolve();function report(value){pending=pending.then(()=>fetch('/event',{method:'POST',body:JSON.stringify(value)}))}</script>`)
    } else if (request.url === COOKIE_SET_PATH) {
      response.writeHead(200, { "Content-Type": "text/html", "Set-Cookie": `${COOKIE}; Max-Age=3600` })
      response.end(`<!doctype html><title>${COOKIE_SET}</title>`)
    } else if (request.url === COOKIE_PATH) {
      response.writeHead(200, { "Content-Type": "text/html" })
      response.end(`<!doctype html><title>${COOKIE_TITLE}${request.headers.cookie ?? NO_COOKIE}</title>`)
    } else if (request.url === DOWNLOAD_PATH) {
      response.writeHead(200, {
        "Content-Disposition": `attachment; filename="${DOWNLOAD_NAME}"`,
        "Content-Type": "text/plain"
      })
      response.end(DOWNLOAD_BODY)
    } else {
      response.writeHead(200, { "Content-Type": "text/html" })
      response.end(`<!doctype html><html><head><meta name="viewport" content="width=device-width,initial-scale=1"><title>Browser fixture</title>
        <style>body{margin:0;padding:16px;font:16px system-ui;background:#fafafa;color:#222}h1{margin:0;height:42px;font-size:24px}input,button,a{box-sizing:border-box;display:block;width:250px;height:44px;margin-bottom:12px;font:16px system-ui}input{padding:8px}.space{height:1800px;background:linear-gradient(#fafafa,#afc9f0)}</style></head><body>
        <h1>Browser fixture</h1><input aria-label="Remote input" placeholder="Type here" onfocus="report({focused:true})" oninput="report({text:this.value})">
        <button onclick="report({clicks:++clicks});this.textContent='Clicked '+clicks">Click the page</button>
        <button onclick="alert('Hello from the remote page')">Show alert</button>
        <a href="/download">Download text</a>
        <label>Native choice <select onchange="report({choice:this.value})"><option value="one">One</option><option value="two">Two</option></select></label>
        <div id="scrollbox" style="height:96px;overflow:auto;border:1px solid #526476" onscroll="report({nestedScroll:this.scrollTop})"><div style="height:600px">Scroll this region</div></div>
        <canvas id="pixels" width="200" height="64" aria-label="Remote canvas"></canvas>
        <button popovertarget="popover">Open popover</button><div id="popover" popover>Popover detail</div>
        <button onclick="document.querySelector('#modal').showModal()">Open modal</button><dialog id="modal">Modal detail<button onclick="this.closest('dialog').close()">Close modal</button></dialog>
        <div class="space">Scroll the page</div>
        <script>let clicks=0,pending=Promise.resolve();function report(value){pending=pending.then(()=>fetch('/event',{method:'POST',body:JSON.stringify(value)}))}addEventListener('scroll',()=>report({scroll:scrollY}));report({scroll:scrollY});const pixels=document.querySelector('#pixels').getContext('2d');pixels.fillStyle='#165dba';pixels.fillRect(0,0,200,64);</script></body></html>`)
    }
  })
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve))
  const address = server.address() as { port: number }
  return {
    state,
    url: `http://127.0.0.1:${address.port}`,
    close: () =>
      new Promise<void>((resolve, reject) => {
        server.close((error) => (error ? reject(error) : resolve()))
        server.closeAllConnections()
      })
  }
}

/** Where page CSS pixel `x`, `y` shows on the canvas, relative to the canvas. */
async function canvasPosition(page: Page, x: number, y: number) {
  const canvas = page.getByTestId("browser-canvas")
  const box = (await canvas.boundingBox())!
  const logical = await canvas.evaluate((element) =>
    Number(element.style.aspectRatio.split("/")[0])
  )
  return { x: (x * box.width) / logical, y: (y * box.width) / logical }
}

async function canvasClick(page: Page, x: number, y: number, phone: boolean) {
  const canvas = page.getByTestId("browser-canvas")
  const position = await canvasPosition(page, x, y)
  if (phone) await canvas.tap({ position })
  else await canvas.click({ position })
}

type Point = { x: number; y: number }

/** Sends mouse event `type` at `at` in page client pixels as Brave on Linux reports its mouse: as a pen. */
async function pen(cdp: CDPSession, type: "mouseMoved" | "mousePressed" | "mouseReleased", at: Point) {
  const move = type === "mouseMoved"
  const pressed = type === "mousePressed"
  await cdp.send("Input.dispatchMouseEvent", {
    type,
    ...at,
    button: move ? "none" : "left",
    buttons: pressed ? 1 : 0,
    clickCount: move ? 0 : 1,
    force: pressed ? PEN_PRESSURE : 0,
    pointerType: "pen"
  })
}

/** Hovers the pen from `from` to `to` in steps, with no button held. */
async function penHover(cdp: CDPSession, from: Point, to: Point) {
  for (let step = 0; step <= HOVER_STEPS; step++)
    await pen(cdp, "mouseMoved", {
      x: from.x + ((to.x - from.x) * step) / HOVER_STEPS,
      y: from.y + ((to.y - from.y) * step) / HOVER_STEPS
    })
}

function centerOf(box: { x: number; y: number; width: number; height: number }) {
  return { x: box.x + box.width / 2, y: box.y + box.height / 2 }
}

/** The server's reply to the agent's call `request`, as the agent of `session` when one is given. */
async function agentReply(runtime: Runtime, request: object, session?: string) {
  const path = join(runtime.env.XDG_STATE_HOME, runtime.env.CAUDRA_NAMESPACE, "serve.json")
  const record = JSON.parse(await readFile(path, "utf8"))
  const response = await fetch(`${record.url}/api/n/self/browser/agent`, {
    method: "POST",
    headers: { Authorization: `Bearer ${record.secret}`, "Content-Type": "application/json" },
    body: JSON.stringify({ version: AGENT_PROTOCOL_VERSION, directory: runtime.project, session, request })
  })
  expect(response.ok).toBe(true)
  return response.json()
}

/** Makes the agent's call `request`, as the agent of `session` when one is given. */
async function agent(runtime: Runtime, request: object, session?: string) {
  const reply = await agentReply(runtime, request, session)
  expect(reply.error).toBeUndefined()
  return reply.ok
}

/** The hold of `tab` that `session` waits for, which a call of its agent on the tab names. */
async function heldFor(runtime: Runtime, tab: string, session: string): Promise<string> {
  const reply = await agentReply(runtime, { action: "evaluate", tab, expression: "1" }, session)
  expect(reply.held?.tab).toBe(tab)
  return reply.held.hold
}

test.use({ expectedCrashes: DEVTOOLS_STORAGE_REFUSAL })

test("browser navigates, forwards input, follows agent ownership, and restores tabs", async ({
  page
}, info) => {
  const runtime: Runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const phone = info.project.name === "phone"
  const app = await fixture()
  const errors: string[] = []
  const external: string[] = []
  const viewers: { closed: boolean; sent: string[] }[] = []
  page.on("console", (message) => {
    if (message.type() === "error" && message.text().includes("Content Security Policy"))
      errors.push(message.text())
  })
  page.on("request", (request) => {
    if (new URL(request.url()).origin !== runtime.origin) external.push(request.url())
  })
  page.on("websocket", (socket) => {
    if (!socket.url().includes("/viewer/")) return
    const record = { closed: false, sent: [] as string[] }
    viewers.push(record)
    socket.on("close", () => {
      record.closed = true
    })
    socket.on("framesent", (frame) => {
      if (typeof frame.payload === "string") record.sent.push(frame.payload)
    })
  })
  try {
    await signIn(page, runtime)
    await page.evaluate(() =>
      document.addEventListener("securitypolicyviolation", (event) => {
        console.error(
          `Content Security Policy violation in browser panel: ${event.violatedDirective}`
        )
      })
    )
    await newBrowserTab(page, phone)
    const address = page.getByRole("textbox", { name: "Browser address" })
    await expect(address).toBeEnabled()
    const home = page.getByTestId("browser-home")
    const fixtureRow = await portRow(home, new URL(app.url).port)
    await expect(fixtureRow).toContainText("Browser fixture")
    const grab = page.getByRole("button", { name: "Grab", exact: true })
    await expect(grab).toHaveAttribute("aria-disabled", "true")
    await expect(grab).toHaveAttribute("title", NO_PAGE)
    await fixtureRow.getByRole("button").click()
    await expect(page.getByRole("tab", { name: /Browser fixture/ })).toBeVisible()
    await expect(home).toHaveCount(0)
    if (!phone) {
      const panel = page.getByRole("region", { name: "Built-in browser" })
      const top = (await panel.locator(".browser-toolbar").boundingBox())!.y
      const stage = (await panel.locator(".browser-viewport").boundingBox())!.y
      expect(stage - top).toBeLessThanOrEqual(TOOLBAR_HEIGHT_LIMIT)
    }
    await showScreencast(page)
    const canvas = page.getByTestId("browser-canvas")
    await canvasClick(page, 40, 80, phone)
    await expect.poll(() => app.state.focused).toBe(true)
    const keyboard = page.getByRole("textbox", { name: "Type into browser page" })
    if (phone) await page.getByRole("button", { name: "Keyboard", exact: true }).click()
    await expect(keyboard).toBeFocused()
    await page.keyboard.type("remote input")
    await expect.poll(() => app.state.text).toBe("remote input")
    await page.screenshot({
      path: join(process.env.E2E_ARTIFACTS!, `browser-${info.project.name}-keyboard.png`),
      animations: "disabled"
    })
    await keyboard.evaluate((element) => {
      element.dispatchEvent(new CompositionEvent("compositionstart", { data: "", bubbles: true }))
      element.dispatchEvent(
        new CompositionEvent("compositionupdate", { data: "語", bubbles: true })
      )
      element.dispatchEvent(new CompositionEvent("compositionend", { data: "語", bubbles: true }))
    })
    await expect.poll(() => app.state.text).toBe("remote input語")
    await page.keyboard.press("Escape")
    await page.keyboard.press("Escape")
    await expect(canvas).not.toBeFocused()
    await expect(keyboard).not.toBeFocused()
    await canvasClick(page, 40, 132, phone)
    await expect.poll(() => app.state.clicks).toBe(1)
    await canvasClick(page, 40, 190, phone)
    await expect(page.getByRole("dialog", { name: "Page alert" })).toContainText(
      "Hello from the remote page"
    )
    await page.screenshot({
      path: join(process.env.E2E_ARTIFACTS!, `browser-${info.project.name}-dialog.png`),
      animations: "disabled"
    })
    await page.getByRole("button", { name: "OK", exact: true }).click()
    await expect(page.getByRole("dialog", { name: "Page alert" })).toHaveCount(0)
    if (!phone) {
      await canvasClick(page, 300, 150, false)
      await page.mouse.wheel(0, 280)
      await expect.poll(() => app.state.scroll).toBeGreaterThan(0)
      await page.mouse.wheel(0, -1000)
      await expect.poll(() => app.state.scroll).toBe(0)
    } else {
      const touch = await page.context().newCDPSession(page)
      const box = (await canvas.boundingBox())!
      try {
        await touch.send("Input.dispatchTouchEvent", {
          type: "touchStart",
          touchPoints: [{ x: box.x + 180, y: box.y + 280, id: 1 }]
        })
        for (const y of [250, 220, 190, 160, 130])
          await touch.send("Input.dispatchTouchEvent", {
            type: "touchMove",
            touchPoints: [{ x: box.x + 180, y: box.y + y, id: 1 }]
          })
        await touch.send("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] })
        await expect.poll(() => app.state.scroll).toBeGreaterThan(0)
      } finally {
        await touch.detach()
      }
      await expect(page.getByRole("button", { name: "Screenshot", exact: true })).toBeHidden()
      await expect(page.getByRole("button", { name: /^Console,/ })).toBeHidden()
      const menu = await openBrowserMenu(page)
      await menu.getByRole("menuitem", { name: "Select area", exact: true }).click()
      await expect(page.getByTestId("browser-area-select")).toBeVisible()
      await page.keyboard.press("Escape")
      await expect(page.getByRole("button", { name: "Browser menu", exact: true })).toBeFocused()
      await (await openBrowserMenu(page)).getByRole("menuitem", { name: /^Console,/ }).click()
      const consoleSheet = page.getByRole("dialog", { name: "Console", exact: true })
      await expect(consoleSheet).toBeVisible()
      const header = (await page.getByTestId("console-sheet-header").boundingBox())!
      const down = await finger(page)
      const x = header.x + header.width / 2
      await down.hold(...[0, 12, 80, 160, 260].map(y => [x, header.y + header.height / 2 + y] as const))
      await down.lift()
      await down.detach()
      await expect(consoleSheet).toHaveCount(0)
    }
    await (await openBrowserMenu(page)).getByRole("menuitem", { name: "Local ports…", exact: true }).click()
    await expect(await portRow(page.getByRole("dialog", { name: "Open a local dev server" }), new URL(app.url).port)).toContainText(
      `:${new URL(app.url).port}/`
    )
    await page.getByRole("button", { name: "Close", exact: true }).click()
    await (await openBrowserMenu(page)).getByRole("menuitem", { name: "Hand back to agent" }).click()
    const opened = await agent(runtime, { action: "open", url: `${app.url}/agent` })
    const agentTab = (scope: Page | Locator) => scope.getByRole("tab", { name: /Browser fixture.*Agent/ })
    await chooseTab(page, agentTab)
    await expect(agentTab(page)).toHaveAttribute("aria-selected", "true")
    const owner = page.getByTestId("browser-owner")
    await expect(owner).toHaveText("Agent")
    await expect(owner).toHaveAttribute("title", "The agent is using this tab. Click to take over.")
    await expect(address).toBeEnabled()
    await owner.click()
    await expect(address).toBeEnabled()
    await expect(owner).toHaveText("You")
    await expect(owner).toHaveAttribute("title", "You control this tab. Click to let the agent use it.")
    await owner.click()
    await expect(owner).toHaveText("Free")
    await agent(runtime, {
      action: "evaluate",
      tab: opened.tab,
      expression: "document.title='Agent changed title'"
    })
    await expect(page.getByRole("tab", { name: /Agent changed title.*Agent/ })).toBeVisible()
    await page.screenshot({
      path: join(process.env.E2E_ARTIFACTS!, `browser-${info.project.name}-agent.png`),
      animations: "disabled"
    })
    const deepLink = page.url()
    await page.reload()
    await expect(
      page.getByRole("tab", { name: /Agent changed title/, selected: true })
    ).toBeVisible()
    await expect(canvas).toHaveAttribute("data-frame", /\d+/)
    await expect(page).toHaveURL(deepLink)
    const activeViewer = viewers.at(-1)!
    const changedTab = (scope: Page | Locator) => scope.getByRole("tab", { name: /Agent changed title/ })
    await showChat(page)
    await expect.poll(() => activeViewer.closed).toBe(true)
    await chooseTab(page, changedTab)
    await expect(canvas).toHaveAttribute("data-frame", /\d+/)
    await expect
      .poll(() => viewers.at(-1)!.sent.some((value) => JSON.parse(value).type === "ack"))
      .toBe(true)
    expect(external).toEqual([])
    expect(errors).toEqual([])
    await page.screenshot({
      path: join(process.env.E2E_ARTIFACTS!, `browser-${info.project.name}.png`),
      animations: "disabled"
    })
    await page.route("**/api/n/self/browser/*/status", async (route) => {
      const response = await route.fetch()
      const status = await response.json()
      await route.fulfill({
        json: {
          ...status,
          devtools: false,
          executable: { ...status.executable, flavor: "headlessShell" }
        }
      })
    })
    await showChat(page)
    await chooseTab(page, changedTab)
    const devtools = (await openBrowserMenu(page)).getByRole("menuitem", { name: "DevTools", exact: true })
    await expect(devtools).toHaveAttribute("aria-disabled", "true")
    await expect(devtools).toHaveAccessibleDescription(/DevTools is unavailable with headless shell/)
    await devtools.click({ force: true })
    await expect(
      page.locator("[data-sonner-toast]").filter({ hasText: "DevTools is unavailable with headless shell" })
    ).toBeVisible()
    await expect(page.getByTitle("Browser DevTools")).toHaveCount(0)
    await page.mouse.move(0, 0)
    await expect(page.locator("[data-sonner-toast]")).toHaveCount(0)
    await page.getByRole("button", { name: "Close Agent changed title", exact: true }).click()
    const closeFixture = (await tabsOf(page)).getByRole("button", { name: "Close Browser fixture", exact: true })
    for (let count = await closeFixture.count(); count > 0; count--) {
      await closeFixture.first().click()
      await expect(closeFixture).toHaveCount(count - 1)
    }
    await closeTabList(page)
  } finally {
    await app.close()
  }
})

test("input on an agent tab takes it over, and the user hands it back with a note or stops the agent", async ({
  page
}, info) => {
  const runtime: Runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const phone = info.project.name === "phone"
  const app = await fixture()
  const sent: { type: string }[] = []
  page.on("websocket", (socket) => {
    if (!socket.url().includes("/viewer/")) return
    socket.on("framesent", (frame) => {
      if (typeof frame.payload === "string") sent.push(JSON.parse(frame.payload))
    })
  })
  try {
    await signIn(page, runtime)
    await newBrowserTab(page, phone)
    const opened = await agent(runtime, { action: "open", url: `${app.url}/handoff` }, WAITER)
    await agent(runtime, { action: "evaluate", tab: opened.tab, expression: `document.title='${HANDOFF_TITLE}'` }, WAITER)
    await chooseTab(page, (scope) => scope.getByRole("tab", { name: new RegExp(HANDOFF_TITLE) }))
    const owner = page.getByTestId("browser-owner")
    await expect(owner).toHaveText("Agent")
    await showScreencast(page)
    if (phone) await canvasClick(page, 40, 80, true)
    else {
      await page.getByRole("textbox", { name: "Type into browser page" }).focus()
      await page.keyboard.type("a")
    }
    const asking = page.getByTestId("browser-take-over")
    await expect(asking).toBeVisible()
    await expect(owner).toHaveText("Agent")
    await asking.getByRole("button", { name: "Take over", exact: true }).click()
    await expect(asking).toBeHidden()
    const banner = page.getByTestId("browser-hold")
    await expect(owner).toHaveText("You")
    await expect(banner.getByRole("status")).toHaveText(`You're driving. ${THE_AGENT} is waiting for this tab.`)
    await expectTabCount(page, (scope) => scope.getByRole("tab", { name: new RegExp(HANDOFF_TITLE) }), 1)
    await page.screenshot({
      path: join(process.env.E2E_ARTIFACTS!, `browser-${info.project.name}-hold.png`),
      animations: "disabled"
    })

    const taken = await heldFor(runtime, opened.tab, WAITER)
    await banner.getByRole("textbox", { name: NOTE_FIELD }).fill(NOTE)
    await banner.getByRole("button", { name: "Hand back", exact: true }).click()

    await expect(banner).toHaveCount(0)
    await expect(owner).toHaveText("Agent")
    expect(sent).toContainEqual({ type: "handBack", note: NOTE })
    expect(await agent(runtime, { action: "await_hand_back", tab: opened.tab, hold: taken }, WAITER)).toMatchObject({
      state: "handed_back",
      note: NOTE
    })

    const asked = await agent(runtime, { action: "handoff", tab: opened.tab, reason: HANDOFF_REASON }, WAITER)
    expect(asked).toMatchObject({ state: "waiting", hold: expect.any(String) })
    await expect(banner.getByRole("status")).toHaveText(`${THE_AGENT} asks: ${HANDOFF_REASON}`)
    await banner.getByRole("button", { name: "Stop the agent here", exact: true }).click()

    await expect(banner).toHaveCount(0)
    await expect(owner).toHaveText("You")
    expect(sent).toContainEqual({ type: "stopWaiting" })
    expect(await agent(runtime, { action: "await_hand_back", tab: opened.tab, hold: asked.hold }, WAITER)).toMatchObject({
      state: "stopped"
    })
    const closeBrowser = (await tabsOf(page)).getByTestId("browser-tab").locator("..").getByTestId("close-tab")
    for (let count = await closeBrowser.count(); count > 0; count--) {
      await closeBrowser.first().click()
      await expect(closeBrowser).toHaveCount(count - 1)
    }
    await closeTabList(page)
  } finally {
    await app.close()
  }
})

test("the screencast selects page text with the mouse and copies it", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "selecting text needs a fine pointer")
  const runtime: Runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const app = await fixture()
  try {
    await signIn(page, runtime)
    await newBrowserTab(page, false)
    const address = page.getByRole("textbox", { name: "Browser address" })
    await expect(address).toBeEnabled()
    await address.fill(`${app.url}${SELECT_PATH}`)
    await address.press("Enter")
    await expect(page.getByRole("tab", { name: /Select fixture/ })).toBeVisible()
    await showScreencast(page)
    const canvas = page.getByTestId("browser-canvas")
    const box = (await canvas.boundingBox())!
    const onLine = async (x: number) => {
      const position = await canvasPosition(page, x, SELECT_LINE_HEIGHT / 2)
      return [box.x + position.x, box.y + position.y] as const
    }
    await page.mouse.move(...(await onLine(LINE_START)))
    await page.mouse.down()
    await page.mouse.move(...(await onLine(LINE_END)), { steps: DRAG_STEPS })
    await page.mouse.up()
    await expect.poll(() => app.state.selected).toBe(SELECT_LINE)
    await page.mouse.dblclick(...(await onLine(LINE_START)))
    await expect.poll(() => app.state.selected).toBe(FIRST_WORD)
    await page.context().grantPermissions(["clipboard-read", "clipboard-write"])
    await expect
      .poll(async () => {
        await page.keyboard.press("ControlOrMeta+C")
        return page.evaluate(() => navigator.clipboard.readText())
      })
      .toBe(FIRST_WORD)
  } finally {
    await app.close()
  }
})

test("a mouse the browser reports as a pen hovers and clicks in the screencast and the DOM view", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "only a desktop browser reports its mouse as a pen")
  const runtime: Runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const app = await fixture()
  const moves: { button: string; buttons: number }[] = []
  page.on("websocket", (socket) => {
    if (!new URL(socket.url()).pathname.endsWith(SCREENCAST_SOCKET)) return
    socket.on("framesent", (frame) => {
      if (typeof frame.payload !== "string") return
      const message = JSON.parse(frame.payload)
      if (message.type === "mouse" && message.event === "mouseMoved") moves.push(message)
    })
  })
  const cdp = await page.context().newCDPSession(page)
  try {
    await signIn(page, runtime)
    await newBrowserTab(page, false)
    const address = page.getByRole("textbox", { name: "Browser address" })
    await expect(address).toBeEnabled()
    await address.fill(`${app.url}${PEN_PATH}`)
    await address.press("Enter")
    await expect(page.getByRole("tab", { name: new RegExp(PEN_TITLE), selected: true })).toBeVisible()

    await showScreencast(page)
    const box = (await page.getByTestId("browser-canvas").boundingBox())!
    const onCanvas = async (x: number, y: number) => {
      const position = await canvasPosition(page, x, y)
      return { x: box.x + position.x, y: box.y + position.y }
    }
    const boxCenter = SELECT_LINE_INDENT + PEN_BOX_WIDTH / 2
    const offTarget = await onCanvas(boxCenter, PEN_BUTTON_HEIGHT / 2)
    await penHover(cdp, offTarget, await onCanvas(boxCenter, HOVER_TOP + HOVER_HEIGHT / 2))
    await expect.poll(() => app.state.hovers).toBeGreaterThan(0)
    await expect(page.getByTestId("browser-canvas")).toHaveCSS("cursor", "pointer")
    expect(moves).not.toHaveLength(0)
    for (const move of moves) expect(move).toMatchObject({ button: "none", buttons: 0 })

    await (await openBrowserMenu(page)).getByRole("menuitemradio", { name: "DOM view", exact: true }).click()
    const copy = page.frameLocator('iframe[title="DOM browser page"]')
    const button = copy.getByRole("button", { name: PEN_CLICK, exact: true })
    await expect(button).toBeVisible()
    const clickAt = centerOf((await button.boundingBox())!)
    await pen(cdp, "mouseMoved", clickAt)
    await pen(cdp, "mousePressed", clickAt)
    await pen(cdp, "mouseReleased", clickAt)
    await expect.poll(() => app.state.clicks).toBe(1)
    const hovers = app.state.hovers
    await penHover(cdp, clickAt, centerOf((await copy.getByText(HOVER_LABEL, { exact: true }).boundingBox())!))
    await expect.poll(() => app.state.hovers).toBeGreaterThan(hovers)
  } finally {
    await cdp.detach()
    await app.close()
  }
})

test("an incognito tab and another profile keep their own cookies", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "the profile picker and incognito tabs draw alike on every viewport")
  const runtime: Runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const app = await fixture()
  const address = page.getByRole("textbox", { name: "Browser address" })
  const picker = page.getByTestId("browser-profile")
  const cookieTitle = (cookie: string) => `${COOKIE_TITLE}${cookie}`
  const visit = async (path: string, title: string) => {
    await expect(address).toBeEnabled()
    await address.fill(`${app.url}${path}`)
    await address.press("Enter")
    await expect(page.getByRole("tab", { name: title, selected: true })).toBeVisible()
  }
  try {
    await signIn(page, runtime)
    await newBrowserTab(page, false)
    await expect(picker).toContainText(PROJECT_PROFILE)
    await visit(COOKIE_SET_PATH, COOKIE_SET)
    await visit(COOKIE_PATH, cookieTitle(COOKIE))

    await (await openBrowserMenu(page)).getByRole("menuitem", { name: "New incognito tab", exact: true }).click()
    await expect(page.getByTestId("browser-incognito")).toHaveText("Incognito")
    await visit(COOKIE_PATH, cookieTitle(NO_COOKIE))
    await expect(page.getByRole("tab", { name: cookieTitle(NO_COOKIE) }).getByRole("img", { name: "Incognito" })).toBeVisible()

    await picker.click()
    await page.getByRole("menuitem", { name: "New profile…", exact: true }).click()
    await page.getByRole("textbox", { name: "Profile name", exact: true }).fill(SHARED_PROFILE)
    await page.getByRole("button", { name: "Create and use", exact: true }).click()
    await expect(picker).toContainText(SHARED_PROFILE)
    await expect(page.getByRole("tab", { name: COOKIE_TITLE })).toHaveCount(0)
    expect((await agent(runtime, { action: "status" })).profiles).toContain(SHARED_PROFILE)
    await visit(COOKIE_PATH, cookieTitle(NO_COOKIE))

    await picker.click()
    await page.getByRole("menuitemradio", { name: PROJECT_PROFILE, exact: true }).click()
    await expect(picker).toContainText(PROJECT_PROFILE)
    await visit(COOKIE_PATH, cookieTitle(COOKIE))

    await page.getByRole("button", { name: `Close ${cookieTitle(COOKIE)}`, exact: true }).click()
    await expect(page.getByRole("tab", { name: COOKIE_TITLE })).toHaveCount(0)
  } finally {
    await app.close()
  }
})

test("the user lists and stops running browsers from the browser menu and the command line", async ({ page }, info) => {
  const runtime: Runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const phone = info.project.name !== "desktop"
  const caudra = async (...args: string[]) =>
    (await promisify(execFile)(runtime.binary, ["browser", ...args], { env: runtime.env, cwd: runtime.project })).stdout
  const running = async (): Promise<{ profile: string; projects: { tabs: number }[] }[]> =>
    (await caudra("list", "--json")).split("\n").filter(Boolean).map((line) => JSON.parse(line))
  const app = await fixture()
  try {
    await signIn(page, runtime)
    await caudra("stop", "--all")
    await newBrowserTab(page, phone)
    await agent(runtime, { action: "open", url: `${app.url}/` })
    await expect.poll(async () => (await running()).map((browser) => browser.projects.map((project) => project.tabs))).toEqual([[2]])

    await (await openBrowserMenu(page)).getByRole("menuitem", { name: "Running browsers…", exact: true }).click()
    const dialog = page.getByTestId("running-browsers")
    await expect(dialog.getByRole("listitem")).toContainText("Project profile · 2 tabs")
    await page.screenshot({ path: info.outputPath("running-browsers.png") })
    await dialog.getByRole("button", { name: /^Stop / }).click()
    await expect(page.getByRole("alertdialog")).toContainText("This closes 2 tabs")
    await page.screenshot({ path: info.outputPath("stop-browser.png") })
    await page.getByRole("button", { name: "Stop browser", exact: true }).click()

    await expect(page.getByRole("region", { name: "Built-in browser" })).toHaveCount(0)
    await expectTabCount(page, (scope) => scope.getByTestId("browser-tab"), 0)
    expect(await caudra("list")).toBe("No running browsers\n")

    await agent(runtime, { action: "open", url: `${app.url}/` })
    const [again] = await running()
    expect(await caudra("list")).toContain(again!.profile)
    expect(await caudra("stop", again!.profile)).toContain(again!.profile)
    expect(await running()).toEqual([])
  } finally {
    await app.close()
  }
})

test("a finished download shows a notice and a toolbar count, saves into the project, and opens in its viewer", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "the downloads list draws alike on every viewport")
  const runtime: Runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const app = await fixture()
  const address = page.getByRole("textbox", { name: "Browser address" })
  try {
    await signIn(page, runtime)
    await newBrowserTab(page, false)
    await expect(address).toBeEnabled()
    await address.fill(`${app.url}${DOWNLOAD_PATH}`)
    await address.press("Enter")

    const notice = page.getByTestId("browser-download-notice")
    await expect(notice).toContainText(`Downloaded ${DOWNLOAD_NAME}`)
    await expect(page.getByRole("button", { name: "1 download", exact: true })).toBeVisible()
    await notice.getByRole("button", { name: "Dismiss", exact: true }).click()
    await expect(notice).toHaveCount(0)

    await page.getByRole("button", { name: "1 download", exact: true }).click()
    const list = page.getByTestId("browser-downloads-list")
    await expect(list.getByTestId("browser-download")).toContainText(DOWNLOAD_NAME)
    const fetched = page.waitForEvent("download")
    await list.getByRole("button", { name: "Download", exact: true }).click()
    expect((await fetched).suggestedFilename()).toBe(DOWNLOAD_NAME)

    await list.getByRole("button", { name: "Save to project", exact: true }).click()
    const dialog = page.getByTestId("save-as")
    await expect(dialog.getByRole("textbox", { name: "File name" })).toHaveValue(DOWNLOAD_NAME)
    await dialog.getByRole("button", { name: "Save", exact: true }).click()
    await expect(dialog).toHaveCount(0)
    expect(await readFile(join(runtime.project, DOWNLOAD_NAME), "utf8")).toBe(DOWNLOAD_BODY)

    await page.getByRole("button", { name: "1 download", exact: true }).click()
    await list.getByRole("button", { name: "Open", exact: true }).click()
    const editor = page.getByRole("textbox", { name: /^Editor for [\w-]+\.txt$/ })
    await expect(editor).toContainText(DOWNLOAD_BODY)
    await expect(editor).toHaveAttribute("aria-readonly", "true")
    await expect(page.getByTestId("download-banner").filter({ visible: true })).toBeVisible()
  } finally {
    await app.close()
  }
})

test("the user lists and downloads the agent's captures and clears its emulation and routes on a tab", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "the toolbar badges draw alike on every viewport")
  const runtime: Runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const app = await fixture()
  try {
    await signIn(page, runtime)
    await newBrowserTab(page, false)
    const opened = await agent(runtime, { action: "open", url: `${app.url}${COOKIE_PATH}` }, WAITER)
    await agent(runtime, { action: "evaluate", tab: opened.tab, expression: `document.title='${CAPTURES_TITLE}'` }, WAITER)
    await agent(runtime, { action: "emulate", tab: opened.tab, cpu: SLOWER_CPU }, WAITER)
    await agent(runtime, { action: "route", tab: opened.tab, url: ROUTED_URL, block: true }, WAITER)
    const { capture } = await agent(runtime, { action: "har", tab: opened.tab }, WAITER)
    await chooseTab(page, (scope) => scope.getByRole("tab", { name: new RegExp(CAPTURES_TITLE) }))

    const captures = page.getByRole("button", { name: "1 capture", exact: true })
    await expect(captures).toBeVisible({ timeout: CAPTURES_SHOWN_MS })
    await captures.click()
    const list = page.getByTestId("browser-captures-list")
    await expect(list.getByTestId("browser-capture")).toContainText("HAR")
    const fetched = page.waitForEvent("download")
    await list.getByRole("button", { name: "Download", exact: true }).click()
    expect((await fetched).suggestedFilename()).toBe(`${capture}.har`)
    await page.keyboard.press("Escape")

    const emulating = page.getByTestId("browser-emulating")
    await emulating.click()
    await page.getByTestId("browser-clear-emulation").click()
    await expect(emulating).toHaveCount(0)
    const routes = page.getByTestId("browser-routes")
    await routes.click()
    await expect(page.getByTestId("browser-route")).toContainText(ROUTED_URL)
    await page.getByTestId("browser-clear-routes").click()
    await expect(routes).toHaveCount(0)
    await expect(page.getByTestId("browser-owner")).toHaveText("Agent")
  } finally {
    await app.close()
  }
})

test("full browser DevTools loads inside its opaque sandbox", async ({ page }, info) => {
  const runtime: Runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  await signIn(page, runtime)
  await newBrowserTab(page, info.project.name === "phone")
  const address = page.getByRole("textbox", { name: "Browser address" })
  await expect(address).toBeEnabled()
  await address.fill("data:text/html,<title>DevTools fixture</title>")
  await address.press("Enter")
  await expect(page.getByRole("tab", { name: /DevTools fixture/, selected: true })).toBeVisible()
  const devtools = (await openBrowserMenu(page)).getByRole("menuitem", { name: "DevTools", exact: true })
  await expect(devtools).not.toHaveAttribute("aria-disabled", "true")
  await devtools.click()
  const iframe = page.getByTitle("Browser DevTools")
  await expect(iframe).toBeVisible()
  await expect(iframe).toHaveAttribute(
    "sandbox",
    "allow-scripts allow-popups allow-modals allow-downloads"
  )
  const frame = page.frameLocator('iframe[title="Browser DevTools"]')
  const module = await frame.locator('script[type="module"]').first().getAttribute("src")
  const url = new URL(module!, new URL((await iframe.getAttribute("src"))!, page.url()))
  const response = await page.request.get(url.href)
  expect(response.ok()).toBe(true)
  test.skip(
    !["*", "null"].includes(response.headers()["access-control-allow-origin"]),
    "Pending R8: DevTools module assets lack Access-Control-Allow-Origin for the opaque sandbox"
  )
  await expect(frame.locator("body")).toBeVisible()
  await expect(iframe, "DevTools takes focus once its UI starts, so a key pressed before then goes to it").toBeFocused()
  const before = (await iframe.boundingBox())!.height
  const handle = page.getByRole("separator", { name: "Resize DevTools" })
  await handle.focus()
  await handle.press("ArrowUp")
  await expect.poll(async () => (await iframe.boundingBox())!.height).toBeGreaterThan(before)
  await page.screenshot({
    path: join(process.env.E2E_ARTIFACTS!, `browser-devtools-${info.project.name}.png`),
    animations: "disabled"
  })
  await (await openBrowserMenu(page)).getByRole("menuitem", { name: "Close DevTools", exact: true }).click()
})

test("a browser running without Chromium's sandbox keeps a warning in the panel", async ({
  page
}, info) => {
  const runtime: Runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  await signIn(page, runtime)
  const status = page.waitForResponse((response) =>
    /^\/api\/n\/self\/browser\/[^/]+\/status$/.test(new URL(response.url()).pathname)
  )
  await newBrowserTab(page, info.project.name === "phone")
  const { unsandboxed } = await (await status).json()
  test.skip(!unsandboxed, "Chromium's sandbox runs on this host")
  const panel = page.getByRole("region", { name: "Built-in browser" })
  await expect(panel.getByRole("status").filter({ hasText: UNSANDBOXED })).toHaveText(
    `${UNSANDBOXED} ${unsandboxed}`
  )
  await expect(page.getByRole("textbox", { name: "Browser address" })).toBeEnabled()
})

test("DOM view renders, forwards input and touch, reconnects, and falls back without relaxing CSP", async ({ page }, info) => {
  const runtime: Runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const phone = info.project.name === "phone"
  const app = await fixture()
  const errors: string[] = []
  const inputs: { kind: string; event?: string }[] = []
  await page.addInitScript(() => {
    document.addEventListener("securitypolicyviolation", (event) => console.error("CSP violation", event.effectiveDirective, event.blockedURI))
  })
  page.on("console", (message) => {
    if (message.type() === "error" && /Content Security Policy|violates.*directive|CSP violation/i.test(message.text())) errors.push(message.text())
  })
  page.on("websocket", (socket) => {
    if (!new URL(socket.url()).pathname.endsWith("/viewer/dom/connect")) return
    socket.on("framesent", (frame) => {
      if (typeof frame.payload !== "string") return
      const message = JSON.parse(frame.payload)
      if (message.type === "domInput") inputs.push(message.input)
    })
  })
  try {
    await signIn(page, runtime)
    await newBrowserTab(page, phone)
    const address = page.getByRole("textbox", { name: "Browser address" })
    await expect(address).toBeEnabled()
    await address.fill(app.url)
    await address.press("Enter")
    const fixtureTab = page.getByRole("tab", { name: /Browser fixture/, selected: true })
    await expect(fixtureTab).toBeVisible()
    const fixtureId = await fixtureTab.locator("..").getAttribute("data-tab-id")
    const iframe = page.getByTitle("DOM browser page")
    await expect(iframe).toHaveAttribute("sandbox", "allow-scripts")
    const copy = page.frameLocator('iframe[title="DOM browser page"]')
    await expect(copy.getByRole("heading", { name: "Browser fixture" })).toBeVisible()
    const input = copy.getByRole("textbox", { name: "Remote input" })
    if (phone) await input.tap()
    else await input.click()
    await expect(input).toBeFocused()
    await expect.poll(() => app.state.focused).toBe(true)
    await page.keyboard.type("DOM input")
    await expect.poll(() => app.state.text).toBe("DOM input")
    await expect(input).toHaveValue("DOM input")
    await input.evaluate((element) => {
      element.dispatchEvent(new CompositionEvent("compositionstart", { data: "", bubbles: true }))
      element.dispatchEvent(new CompositionEvent("compositionupdate", { data: "語", bubbles: true }))
      element.dispatchEvent(new CompositionEvent("compositionend", { data: "語", bubbles: true }))
    })
    await expect.poll(() => app.state.text).toBe("DOM input語")
    const button = copy.getByRole("button", { name: "Click the page", exact: true })
    if (phone) await button.tap()
    else await button.click()
    await expect.poll(() => app.state.clicks).toBe(1)
    await expect(copy.getByRole("button", { name: "Clicked 1", exact: true })).toBeVisible()
    expect(inputs.some((message) => message.kind === (phone ? "touch" : "mouse"))).toBe(true)
    await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `browser-dom-${info.project.name}.png`), animations: "disabled" })
    await copy.getByLabel("Native choice").selectOption("two")
    await expect.poll(() => app.state.choice).toBe("two")
    await copy.locator("#scrollbox").evaluate((element) => { element.scrollTop = 120 })
    await expect.poll(() => app.state.nestedScroll).toBe(120)
    await copy.getByLabel("Remote canvas").scrollIntoViewIfNeeded()
    await expect.poll(async () => copy.getByLabel("Remote canvas").evaluate((element) => {
      const [red, , blue] = (element as HTMLCanvasElement).getContext("2d")!.getImageData(10, 10, 1, 1).data
      return red < 100 && blue > 100
    })).toBe(true)
    await copy.getByRole("button", { name: "Open popover", exact: true }).click()
    await expect(copy.getByText("Popover detail", { exact: true })).toBeVisible()
    await copy.getByRole("button", { name: "Open popover", exact: true }).click()
    await expect(copy.getByText("Popover detail", { exact: true })).toBeHidden()
    await copy.getByRole("button", { name: "Open modal", exact: true }).click()
    await expect(copy.getByRole("dialog")).toBeVisible()
    await copy.getByRole("button", { name: "Close modal", exact: true }).click()
    await expect(copy.getByRole("dialog")).toBeHidden()
    await showChat(page)
    await chooseTab(page, (scope) => scope.locator(`[data-tab-id="${fixtureId}"] [role="tab"]`))
    await expect(copy.getByRole("button", { name: "Clicked 1", exact: true })).toBeVisible()
    const viewChecked = async (name: string) => {
      await expect((await openBrowserMenu(page)).getByRole("menuitemradio", { name, exact: true })).toBeChecked()
      await page.keyboard.press("Escape")
      await expect(page.getByRole("menu", { name: "Browser menu" })).toBeHidden()
    }
    await viewChecked("DOM view")
    await address.fill(`${app.url}/not-html`)
    await address.press("Enter")
    await expect(page.getByText("This page is not an HTML document.", { exact: false })).toBeVisible()
    await expect(page.getByTestId("browser-canvas")).toHaveAttribute("data-frame", /\d+/)
    await viewChecked("Screencast")
    expect(errors).toEqual([])
    await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `browser-dom-fallback-${info.project.name}.png`), animations: "disabled" })
  } finally { await app.close() }
})

test("a browser tab with no browser downloads full Chrome and shows progress", async ({
  page
}, info) => {
  const runtime: Runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  let consent: unknown = null
  let installed = false
  await page.route("**/api/n/self/browser/*/status", (route) =>
    route.fulfill({
      json: {
        executable: null,
        missing: "No Chromium executable found",
        refused: null,
        unsandboxed: null,
        running: false,
        devtools: false,
        profile: null,
        filterLists: [],
        extensions: [],
        tabs: [],
        install: installed
          ? { state: "downloading", version: "test", received: 10485760, total: 104857600 }
          : { state: "idle" }
      }
    })
  )
  await page.route("**/api/n/self/browser/install", (route) => {
    consent = route.request().postDataJSON()
    installed = true
    return route.fulfill({ status: 202, json: { state: "resolving" } })
  })
  await signIn(page, runtime)
  await newBrowserTab(page, info.project.name === "phone")
  await expect(page.getByRole("heading", { name: "No browser found" })).toBeVisible()
  await expect.poll(() => consent).toEqual({ flavor: "full", consent: true })
  const install = page.getByTestId("browser-install-progress")
  await expect(install.getByRole("progressbar", { name: "Downloading Chrome for Testing" })).toHaveAttribute(
    "aria-valuenow",
    /^10(\.\d+)?$/
  )
  await expect(install.getByTestId("transfer-line")).toContainText("10 MB of 100 MB")
  await expect(page.getByRole("button", { name: "Installing browser…" })).toBeDisabled()
  await page.screenshot({
    path: join(process.env.E2E_ARTIFACTS!, `browser-install-${info.project.name}.png`),
    animations: "disabled"
  })
})
