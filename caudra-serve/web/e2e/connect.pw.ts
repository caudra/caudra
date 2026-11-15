import { expect, test, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { promisify } from "node:util"

import type { ConnectStatus } from "../src/connect/api"
import { openSettings } from "./settings"

const exec = promisify(execFile)
const HOST = "device.example.test"
const QR = { size: 21, path: "M0 0h7v1h-7z" }
const DIRECT_QR = { size: 21, path: "M1 1h5v1h-5z" }
const DIRECT = { interface: "eth0", address: "192.0.2.7:4610" }
const CONNECT = { interface: "caudra connect", address: `${HOST}:443` }
const WAITING = "caudra connect waits for its certificate. The other links work now."
const OFF: ConnectStatus = { state: "off", relay: null, host: null, certificate_valid_until: null, tunnel_error: null, certificate_error: null }

async function signIn(page: Page) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
}

test("Devices manages connect and offers certified sign-in links", async ({ page }) => {
  let status = OFF
  const changes: string[] = []
  await page.route("**/api/connect{,/disable}", async (route) => {
    const method = route.request().method()
    if (method !== "GET") changes.push(`${method} ${new URL(route.request().url()).pathname}`)
    if (method === "DELETE") status = OFF
    else if (route.request().url().endsWith("/disable")) status = { ...status, state: "off" }
    else if (method === "POST") status = { ...OFF, state: "online", host: HOST }
    await route.fulfill({ json: status })
  })
  await page.route("**/api/devices/invitations", async (route) => {
    const direct = { ...DIRECT, url: "http://192.0.2.7:4610/#code=one-use", qr: DIRECT_QR }
    const connect = { ...CONNECT, url: `https://${HOST}/#code=one-use`, qr: QR }
    await route.fulfill({ json: {
      links: status.certificate_valid_until ? [connect, direct] : [direct],
      expires_at: Date.now() + 300_000,
      ...(status.certificate_valid_until ? {} : { connect_waiting: WAITING }),
    } })
  })
  await signIn(page)
  await openSettings(page)
  await page.getByTestId("open-devices").click()
  const sheet = page.getByRole("dialog", { name: "Devices", exact: true })
  const connect = sheet.getByTestId("connect-section")
  await expect(connect.getByTestId("connect-status")).toHaveText("Off")
  await connect.getByRole("button", { name: "Enable", exact: true }).click()
  await expect(connect.getByTestId("connect-status")).toHaveText("Waiting for certificate")
  await expect(connect.getByTestId("connect-url")).toHaveText(`https://${HOST}`)

  await sheet.getByTestId("pair-device").click()
  const pair = page.getByRole("dialog", { name: "Pair a device", exact: true })
  await expect(pair.getByTestId("connect-waiting")).toHaveText(WAITING)
  await page.keyboard.press("Escape")
  status = { ...status, certificate_valid_until: Date.now() + 60_000 }
  await sheet.getByTestId("pair-device").click()
  await expect(pair.getByRole("combobox", { name: "Interface" })).toHaveValue("0")
  await expect(pair.locator("option").first()).toHaveText(`caudra connect · ${HOST}`)
  await expect(pair.getByTestId("pair-link").locator("figcaption")).toHaveText(`https://${HOST}`)
  await expect(pair.getByTestId("qr-code").locator("path")).toHaveAttribute("d", QR.path)
  await page.keyboard.press("Escape")
  await connect.getByRole("button", { name: "Disable", exact: true }).click()
  await expect(connect.getByTestId("connect-status")).toHaveText("Off")
  await connect.getByRole("button", { name: "Forget", exact: true }).click()
  expect(changes).not.toContain("DELETE /api/connect")
  await page.getByTestId("confirm-forget-connect").click()
  await expect(connect.getByTestId("connect-url")).toHaveCount(0)
  expect(changes).toEqual(["POST /api/connect", "POST /api/connect/disable", "DELETE /api/connect"])
})

test("Nodes pairs through connect and remembers a direct interface", async ({ page }) => {
  const direct = "ws://192.0.2.7:4610/api/link#v=1&id=a&secret=s&hub=h"
  const connect = `wss://${HOST}/api/link#v=1&id=a&secret=s&hub=h&via=connect`
  await page.route("**/api/nodes/invitations", (route) => route.fulfill({ json: {
    urls: [direct, connect], interfaces: [DIRECT], qr_codes: [DIRECT_QR, QR], expires_at: Date.now() + 300_000,
  } }))
  await signIn(page)
  await openSettings(page)
  await page.getByTestId("open-nodes").click()
  const sheet = page.getByRole("dialog", { name: "Nodes", exact: true })
  await sheet.getByTestId("pair-node").click()
  const pair = page.getByRole("dialog", { name: "Pair a node", exact: true })
  await expect(pair.getByTestId("link-command").locator("code")).toHaveText(`caudra link '${connect}'`)
  await expect(pair.getByTestId("qr-code").locator("path")).toHaveAttribute("d", QR.path)
  await pair.getByRole("combobox", { name: "Interface" }).selectOption("1")
  await expect(pair.getByTestId("link-command").locator("code")).toHaveText(`caudra link '${direct}'`)
  await expect(pair.getByTestId("qr-code").locator("path")).toHaveAttribute("d", DIRECT_QR.path)
  await page.keyboard.press("Escape")
  await sheet.getByTestId("pair-node").click()
  await expect(pair.getByRole("combobox", { name: "Interface" })).toHaveValue("1")
})
