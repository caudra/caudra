import { expect, test, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { createServer } from "node:http"
import { join } from "node:path"
import { promisify } from "node:util"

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
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  if (!(await page.getByTestId("cwd").isVisible()))
    await page.getByText("Advanced directory", { exact: true }).click()
  await page.getByTestId("cwd").fill(runtime.project)
  await page.getByTestId("new-session").click()
  await expect(page.getByTestId("prompt")).toBeVisible()
}

async function browserPanel(page: Page, phone: boolean) {
  if (phone)
    await page
      .getByRole("navigation", { name: "Workspace", exact: true })
      .getByRole("button", { name: "Browser", exact: true })
      .click()
  else {
    if (!(await page.getByRole("navigation", { name: "Right panel", exact: true }).isVisible()))
      await page.getByRole("button", { name: "Open right panel" }).click()
    await page
      .getByRole("navigation", { name: "Right panel", exact: true })
      .getByRole("button", { name: "Browser", exact: true })
      .click()
  }
  await expect(page.getByRole("region", { name: "Built-in browser" })).toBeVisible()
  if (await page.getByRole("button", { name: "Use current directory" }).isVisible()) {
    await page.getByRole("button", { name: "Use current directory" }).click()
  }
}

async function fixture() {
  const state = { text: "", clicks: 0, scroll: 0, focused: false }
  const server = createServer(async (request, response) => {
    if (request.url === "/event") {
      const chunks: Buffer[] = []
      for await (const chunk of request) chunks.push(Buffer.from(chunk))
      Object.assign(state, JSON.parse(Buffer.concat(chunks).toString()))
      response.end("ok")
    } else if (request.url === "/download") {
      response.writeHead(200, {
        "Content-Disposition": 'attachment; filename="browser-test.txt"',
        "Content-Type": "text/plain"
      })
      response.end("A browser download")
    } else {
      response.writeHead(200, { "Content-Type": "text/html" })
      response.end(`<!doctype html><html><head><meta name="viewport" content="width=device-width,initial-scale=1"><title>Browser fixture</title>
        <style>body{margin:0;padding:16px;font:16px system-ui;background:#fafafa;color:#222}h1{margin:0;height:42px;font-size:24px}input,button,a{box-sizing:border-box;display:block;width:250px;height:44px;margin-bottom:12px;font:16px system-ui}input{padding:8px}.space{height:1800px;background:linear-gradient(#fafafa,#afc9f0)}</style></head><body>
        <h1>Browser fixture</h1><input aria-label="Remote input" placeholder="Type here" onfocus="report({focused:true})" oninput="report({text:this.value})">
        <button onclick="report({clicks:++clicks});this.textContent='Clicked '+clicks">Click the page</button>
        <button onclick="alert('Hello from the remote page')">Show alert</button>
        <a href="/download">Download text</a><div class="space">Scroll the page</div>
        <script>let clicks=0;function report(value){fetch('/event',{method:'POST',body:JSON.stringify(value)})}addEventListener('scroll',()=>report({scroll:scrollY}));report({scroll:scrollY});</script></body></html>`)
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

async function canvasClick(page: Page, x: number, y: number, phone: boolean) {
  const canvas = page.getByTestId("browser-canvas")
  const box = (await canvas.boundingBox())!
  const logical = await canvas.evaluate((element) =>
    Number(element.style.aspectRatio.split("/")[0])
  )
  const position = { x: (x * box.width) / logical, y: (y * box.width) / logical }
  if (phone) await canvas.tap({ position })
  else await canvas.click({ position })
}

async function agent(runtime: Runtime, request: object) {
  const path = join(runtime.env.XDG_STATE_HOME, runtime.env.CAUDRA_NAMESPACE, "serve.json")
  const record = JSON.parse(await readFile(path, "utf8"))
  const response = await fetch(`${record.url}/api/browser/agent`, {
    method: "POST",
    headers: { Authorization: `Bearer ${record.secret}`, "Content-Type": "application/json" },
    body: JSON.stringify({ version: 1, directory: runtime.project, request })
  })
  expect(response.ok).toBe(true)
  const reply = await response.json()
  expect(reply.error).toBeUndefined()
  return reply.ok
}

test("browser navigates, forwards input, follows agent ownership, and restores tabs", async ({
  page
}, info) => {
  const runtime: Runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const phone = info.project.name === "phone"
  const app = await fixture()
  const errors: string[] = []
  const external: string[] = []
  const viewers: { closed: boolean; sent: string[] }[] = []
  page.on("pageerror", (error) => errors.push(error.message))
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
    await browserPanel(page, phone)
    const address = page.getByRole("textbox", { name: "Browser address" })
    await expect(address).toBeEnabled()
    await address.fill(app.url)
    await address.press("Enter")
    const canvas = page.getByTestId("browser-canvas")
    await expect(canvas).toHaveAttribute("data-frame", /\d+/)
    await expect(page.getByRole("tab", { name: /Browser fixture/ })).toBeVisible()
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
    }
    await page.getByRole("button", { name: "Local ports", exact: true }).click()
    await expect(page.getByRole("dialog", { name: "Open a local dev server" })).toContainText(
      `:${new URL(app.url).port}/`
    )
    await page.getByRole("button", { name: "Close", exact: true }).click()
    await page.getByRole("button", { name: "Hand back to agent" }).click()
    const opened = await agent(runtime, { action: "open", url: `${app.url}/agent` })
    const agentTab = page.getByRole("tab", { name: /Browser fixture.*Agent/ })
    await expect(agentTab).toBeVisible()
    await agentTab.click()
    await expect(page).toHaveURL(new RegExp(`tab=${opened.tab}`))
    await expect(page.getByText("Agent is using this tab", { exact: true })).toBeVisible()
    await expect(address).toBeDisabled()
    await page.getByRole("button", { name: "Take over", exact: true }).click()
    await expect(address).toBeEnabled()
    await expect(page.getByText("You control this tab", { exact: true })).toBeVisible()
    await page.getByRole("button", { name: "Hand back to agent" }).click()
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
    await page.getByRole("button", { name: "Close panel", exact: true }).click()
    await expect.poll(() => activeViewer.closed).toBe(true)
    if (phone) {
      const nav = (await page
        .getByRole("navigation", { name: "Workspace", exact: true })
        .boundingBox())!
      await expect
        .poll(async () => {
          const toast = await page.locator("[data-sonner-toast]").boundingBox()
          return toast ? toast.y + toast.height : Number.POSITIVE_INFINITY
        })
        .toBeLessThanOrEqual(nav.y)
    }
    await browserPanel(page, phone)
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
    await page.route("**/api/browser/*/status", async (route) => {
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
    await page.getByRole("button", { name: "Close panel", exact: true }).click()
    await browserPanel(page, phone)
    await expect(page.getByRole("button", { name: "DevTools", exact: true })).toBeEnabled()
    await page.getByRole("button", { name: "DevTools", exact: true }).click()
    await expect(page.getByRole("alert")).toContainText(
      "DevTools is unavailable with headless shell"
    )
    await expect(page.getByTitle("Browser DevTools")).toHaveCount(0)
    await page.getByRole("button", { name: "Close Agent changed title", exact: true }).click()
    const closeFixture = page.getByRole("button", { name: "Close Browser fixture", exact: true })
    for (let count = await closeFixture.count(); count > 0; count--) {
      await closeFixture.first().click()
      await expect(closeFixture).toHaveCount(count - 1)
    }
  } finally {
    await app.close()
  }
})

test("full browser DevTools loads inside its opaque sandbox", async ({ page }, info) => {
  const runtime: Runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  await signIn(page, runtime)
  await browserPanel(page, info.project.name === "phone")
  const address = page.getByRole("textbox", { name: "Browser address" })
  await expect(address).toBeEnabled()
  await address.fill("data:text/html,<title>DevTools fixture</title>")
  await address.press("Enter")
  await expect(page.getByRole("tab", { name: /DevTools fixture/, selected: true })).toBeVisible()
  await expect(page.getByRole("button", { name: "DevTools", exact: true })).toBeEnabled()
  await page.getByRole("button", { name: "DevTools", exact: true }).click()
  const iframe = page.getByTitle("Browser DevTools")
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
  await page.screenshot({
    path: join(process.env.E2E_ARTIFACTS!, `browser-devtools-${info.project.name}.png`),
    animations: "disabled"
  })
  await page.getByRole("button", { name: "Close DevTools", exact: true }).click()
})

test("browser download asks for consent and shows progress without downloading", async ({
  page
}, info) => {
  const runtime: Runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  let consent: unknown = null
  let installed = false
  await page.route("**/api/browser/*/status", (route) =>
    route.fulfill({
      json: {
        executable: null,
        missing: "No Chromium executable found",
        running: false,
        devtools: false,
        tabs: [],
        install: installed
          ? { state: "downloading", version: "test", received: 10485760, total: 104857600 }
          : { state: "idle" }
      }
    })
  )
  await page.route("**/api/browser/install", (route) => {
    consent = route.request().postDataJSON()
    installed = true
    return route.fulfill({ status: 202, json: { state: "resolving" } })
  })
  await signIn(page, runtime)
  await browserPanel(page, info.project.name === "phone")
  await expect(page.getByRole("heading", { name: "No browser found" })).toBeVisible()
  expect(consent).toBeNull()
  await page.getByRole("radio", { name: "Full Chrome, includes DevTools" }).check()
  await page.getByRole("button", { name: "Download browser", exact: true }).click()
  await expect(page.getByRole("progressbar", { name: "Browser download" })).toHaveAttribute(
    "value",
    "10485760"
  )
  expect(consent).toEqual({ flavor: "full", consent: true })
  await expect(page.getByRole("button", { name: "Installing browser…" })).toBeDisabled()
  await page.screenshot({
    path: join(process.env.E2E_ARTIFACTS!, `browser-install-${info.project.name}.png`),
    animations: "disabled"
  })
})
