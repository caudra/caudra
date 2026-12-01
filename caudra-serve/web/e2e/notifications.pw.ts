import { execFile } from "node:child_process"
import { once } from "node:events"
import { mkdir, readFile, rm, writeFile } from "node:fs/promises"
import { createServer } from "node:http"
import type { AddressInfo } from "node:net"
import { join } from "node:path"
import { promisify } from "node:util"
import { chromium, expect, test, type Page, type Worker } from "@playwright/test"
import { NOTIFICATIONS_BLOCKED, NOTIFICATIONS_ON, TURN_OFF as OFF, TURN_ON as ON } from "../src/push/notification-text"
import { openServerPage } from "./settings"

const exec = promisify(execFile)
const KEY = "test-vapid-key"
const SUB = { endpoint: "https://push.example.test/fixture", keys: { auth: "auth", p256dh: "key" } }
const ALERT = { id: "session", title: "Session title", body: "Needs permission", url: "caudra://n/self/s/session" }
const toggle = (page: Page, name: string) => page.getByRole("main").getByRole("button", { name, exact: true }).click()

async function settings(page: Page, permission: NotificationPermission) {
  const methods: string[] = []
  await page.route("**/api/push/vapid", (route) => route.fulfill({ json: { public_key: KEY } }))
  await page.route("**/api/devices/self/push", async (route) => {
    const request = route.request()
    expect(await request.headerValue("authorization")).toMatch(/^Bearer /)
    if (request.method() === "PUT") expect(request.postDataJSON()).toEqual({ endpoint: SUB.endpoint, ...SUB.keys, kind: "unifiedpush", browser: true })
    methods.push(request.method())
    await route.fulfill({ status: 204 })
  })
  await page.addInitScript(({ permission, key, data }) => {
    let subscribed = false
    let decision: NotificationPermission = "default"
    const sub = { toJSON: () => data, unsubscribe: async () => { subscribed = false; return true } }
    Object.defineProperty(Notification, "permission", { get: () => decision })
    Notification.requestPermission = async () => {
      if (!navigator.userActivation.isActive) throw new Error("No user gesture")
      return decision = permission
    }
    Object.defineProperties(PushManager.prototype, {
      getSubscription: { value: async () => subscribed ? sub : null },
      subscribe: { value: async (options: PushSubscriptionOptionsInit) => {
        if (!options.userVisibleOnly || options.applicationServerKey !== key) throw new Error("Unexpected subscription options")
        subscribed = true
        return sub
      } },
    })
  }, { permission, key: KEY, data: SUB })
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  const main = await openServerPage(page, "push")
  await expect(main.getByRole("heading", { level: 1, name: "Notifications", exact: true })).toBeVisible()
  await toggle(page, ON)
  return methods
}

test("permission denied on Notifications leaves the browser unsubscribed", async ({ page }) => {
  const methods = await settings(page, "denied")
  await expect(page.getByText("Allow notifications in your browser settings to receive session alerts.")).toBeVisible()
  await expect(page.getByRole("main").getByRole("status")).toHaveText(NOTIFICATIONS_BLOCKED)
  await expect(page.getByRole("main").getByRole("button", { name: ON, exact: true })).toHaveCount(0)
  expect(methods).toEqual([])
  expect(await page.evaluate(() => navigator.serviceWorker.getRegistration("/").then(Boolean))).toBe(false)
})

test("Notifications and device sign-out both remove the subscription", async ({ page }) => {
  const methods = await settings(page, "granted")
  await expect.poll(() => [...methods]).toEqual(["PUT"])
  await expect(page.getByRole("main").getByRole("status")).toHaveText(NOTIFICATIONS_ON)
  await toggle(page, OFF)
  await expect.poll(() => [...methods]).toEqual(["PUT", "DELETE"])
  await toggle(page, ON)
  await expect.poll(() => [...methods]).toEqual(["PUT", "DELETE", "PUT"])
  await page.getByTestId("fleet-page-devices").click()
  const current = page.getByTestId("device-row").filter({ has: page.getByTestId("this-device") })
  await current.getByRole("button", { name: /^Actions for / }).click()
  await page.getByTestId("sign-out-device").click()
  await expect.poll(() => page.evaluate(() => localStorage.getItem("caudra-device-token"))).toBeNull()
  expect(methods).toEqual(["PUT", "DELETE", "PUT", "DELETE"])
  expect(await page.evaluate(async () => (await navigator.serviceWorker.ready).pushManager.getSubscription())).toBeNull()
})

async function deliver(worker: Worker, data = JSON.stringify(ALERT)) {
  return worker.evaluate(async (data) => {
    const event = new PushEvent("push", { data })
    const { registration } = self as unknown as ServiceWorkerGlobalScope
    const show = registration.showNotification
    const shown: NotificationOptions[] = []
    registration.showNotification = async (title, options) => {
      await show.call(registration, title, options)
      shown.push(options ?? {})
    }
    let done: Promise<unknown> | undefined
    Object.defineProperty(event, "waitUntil", { value: (task: Promise<unknown>) => { done = task } })
    try {
      self.dispatchEvent(event)
      await done
      const visible = (await registration.getNotifications()).map(({ title, body, data }) => ({ title, body, data }))
      return { shown, visible }
    } finally {
      registration.showNotification = show
    }
  }, data)
}

test("the updated worker suppresses focused alerts and routes a click with no tab open", async ({}, info) => {
  let old = true
  const script = await readFile("dist/sw.js", "utf8")
  const profile = info.outputPath("profile")
  await mkdir(join(profile, "Default"), { recursive: true })
  await writeFile(join(profile, "Default/Preferences"), JSON.stringify({ profile: { default_content_setting_values: { notifications: 1 } } }))
  const context = await chromium.launchPersistentContext(profile, { channel: "chromium" })
  const page = context.pages()[0]!
  // A private preview origin lets the browser fetch two revisions at the same script URL.
  const server = createServer((request, response) => {
    if (request.url === "/sw.js") {
      const body = old
        ? 'self.addEventListener("activate", event => event.waitUntil(self.clients.claim()))'
        : script
      response.writeHead(200, { "Content-Type": "text/javascript", "Cache-Control": "no-cache" }).end(body)
    } else response.writeHead(200, { "Content-Type": "text/html" }).end("<title>Notification test</title>")
  }).listen(0, "127.0.0.1")
  await once(server, "listening")
  try {
    const origin = `http://127.0.0.1:${(server.address() as AddressInfo).port}`
    await page.goto(origin)
    await page.evaluate(async () => {
      await navigator.serviceWorker.register("/sw.js")
      await navigator.serviceWorker.ready
    })
    await expect.poll(() => page.evaluate(() => !!navigator.serviceWorker.controller)).toBe(true)
    old = false
    const next = context.waitForEvent("serviceworker")
    await page.evaluate(async () => {
      const changed = new Promise<void>((resolve) => navigator.serviceWorker.addEventListener("controllerchange", () => resolve(), { once: true }))
      await (await navigator.serviceWorker.ready).update()
      await changed
    })
    const worker = await next
    expect(worker.url()).toBe(`${origin}/sw.js`)
    await page.bringToFront()
    const quiet = [expect.objectContaining({ silent: true, tag: "/quiet" })]
    expect(await deliver(worker)).toEqual({ shown: quiet, visible: [] })
    await page.close()
    const alert = [{ title: ALERT.title, body: ALERT.body, data: ALERT.url }]
    expect((await deliver(worker)).visible).toEqual(alert)
    for (const invalid of ["{", "null", JSON.stringify({ ...ALERT, id: "other" })]) {
      expect(await deliver(worker, invalid)).toEqual({ shown: quiet, visible: alert })
    }
    const opened = await worker.evaluate(async () => {
      const scope = self as unknown as ServiceWorkerGlobalScope
      const [notification] = await scope.registration.getNotifications()
      const event = new NotificationEvent("notificationclick", { notification: notification! })
      // A synthetic click has no OS user activation. Record the native openWindow call instead.
      let path: string | URL | null = null
      scope.clients.openWindow = async (url) => { path = url; return null }
      let done: Promise<unknown> | undefined
      Object.defineProperty(event, "waitUntil", { value: (task: Promise<unknown>) => { done = task } })
      scope.dispatchEvent(event)
      await done
      return path
    })
    expect(opened).toBe("/sessions/session")
  } finally {
    await context.close()
    server.closeAllConnections()
    server.close()
    await rm(profile, { recursive: true, force: true })
  }
})
