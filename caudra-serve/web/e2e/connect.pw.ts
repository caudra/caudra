import { expect, test, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { promisify } from "node:util"

import { APPEAL, CAP_NOTICE, CONTACT_LABEL, FLOODED_LOG, FOREIGN_CERTIFICATE, KNOWN_NETWORKS, MORE_FOREIGN, MOVED_REFUSAL, ROTATE_CONNECT, ROTATE_HERE, ROTATE_LABEL, SUSPENDED_CONNECT, SUSPENDED_LABEL, TRANSPARENCY_CHECKED, TRANSPARENCY_UNKNOWN, TRUST_MODEL_URL, type ConnectStatus } from "../client/src/connect/api"
import { openSettings } from "./settings"

const exec = promisify(execFile)
const HOST = "k7q2mz4xnv5r3tbw6hjd2cpgea.device.eu.d.example.test"
const ROTATED_HOST = "q3v7xk2mnd4rw5tbj6hc2pegaa.device.eu.d.example.test"
const QR = { size: 21, path: "M0 0h7v1h-7z" }
const DIRECT_QR = { size: 21, path: "M1 1h5v1h-5z" }
const DIRECT = { interface: "eth0", address: "192.0.2.7:4610" }
const CONNECT = { interface: "caudra connect", address: `${HOST}:443` }
const WAITING = "caudra connect waits for its certificate. The other links work now."
const OFF: ConnectStatus = { state: "off", hosted: true, device_id: null, device_location: null, move_required: false, relay: null, location: null, location_auto: true, host: null, device_host: null, certificate_valid_until: null, tunnel_error: null, certificate_error: null, suspended: null, client_networks_capped_until: null, label_pending: false, rotation_pending: null, rotation_refused: null, tunnel_transport: null, http3: null, direct: false, direct_candidates: [], direct_missing: [], peers: null, transparency: { checked_at: null, error: null, overflow: null, foreign: [], omitted: 0 }, kept: [] }
const CONTACT = "abuse@caudra.ai"
const SUSPENSION_MESSAGE = "This device was reported for phishing."
const BANNED = "This client network is banned from registering devices. Contact abuse@caudra.ai to appeal. Registration will retry later."
const CLOSED = "This relay location is closed to new devices. Existing devices keep working. Registration will retry later."
const CAP_DURATION = 60_000
const SEARCH_FAILED = "the certificate transparency search answered HTTP 502"
const FOREIGN = { serial: "03a1b2c3", issuer: "C=US, O=Let's Encrypt, CN=R11", not_before: Date.now(), not_after: Date.now() + CAP_DURATION, link: "https://crt.sh/?id=42" }
const FLOODED_COUNT = 9000
const OMITTED_COUNT = 3

async function openDetails(page: Page) {
  await page.getByTestId("connect-section").getByRole("button", { name: "Details", exact: true }).click()
  const details = page.getByTestId("connect-details")
  await expect(details).toBeVisible()
  return details
}

async function signIn(page: Page) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
}

test("a suspended device stays off until forgotten", async ({ page }) => {
  let status: ConnectStatus = { ...OFF, suspended: { reason: "phishing", reason_label: "phishing", contact: CONTACT, message: "", time: Date.now() } }
  const changes: string[] = []
  await page.route("**/api/connect", async (route) => {
    const method = route.request().method()
    if (method !== "GET") changes.push(method)
    if (method === "DELETE") status = OFF
    if (method === "POST") status = { ...OFF, state: "registering" }
    await route.fulfill({ json: status })
  })
  await signIn(page)
  await openSettings(page)
  await page.getByTestId("open-devices").click()
  const section = page.getByTestId("connect-section")
  await expect(section.getByTestId("connect-status")).toHaveText(SUSPENDED_LABEL)
  await expect(section.getByTestId("connect-url")).toHaveCount(0)
  await expect(section.getByTestId("connect-suspension")).toHaveText(`${SUSPENDED_LABEL} (phishing). ${CONTACT_LABEL} ${CONTACT} ${APPEAL}. ${SUSPENDED_CONNECT}`)
  await expect(section.getByRole("button", { name: "Enable", exact: true })).toHaveCount(0)
  await expect(section.getByRole("button", { name: "Details", exact: true })).toHaveCount(0)
  await section.getByRole("button", { name: "Forget", exact: true }).click()
  await page.getByTestId("confirm-forget-connect").click()
  await expect(section.getByTestId("connect-status")).toHaveText("Off")
  await section.getByRole("button", { name: "Enable", exact: true }).click()
  await expect(section.getByTestId("connect-status")).toHaveText("Registering")
  expect(changes).toEqual(["DELETE", "POST"])
})

test("a suspension discovered by enable is not a location move", async ({ page }) => {
  let status = OFF
  await page.route("**/api/connect", async (route) => {
    if (route.request().method() === "POST") {
      status = { ...OFF, host: HOST, suspended: { reason: "phishing", reason_label: "phishing", contact: CONTACT, message: SUSPENSION_MESSAGE, time: Date.now() } }
      await route.fulfill({ status: 409, json: { error: SUSPENSION_MESSAGE, reason: "suspended" } })
      return
    }
    await route.fulfill({ json: status })
  })
  await signIn(page)
  await openSettings(page)
  await page.getByTestId("open-devices").click()
  const section = page.getByTestId("connect-section")
  await section.getByRole("button", { name: "Enable", exact: true }).click()
  await expect(section.getByTestId("connect-status")).toHaveText(SUSPENDED_LABEL)
  await expect(section.getByTestId("connect-suspension")).toContainText(SUSPENSION_MESSAGE)
  await expect(section.getByTestId("connect-url")).toHaveCount(0)
  await expect(section.getByRole("button", { name: "Enable", exact: true })).toHaveCount(0)
  await expect(page.getByTestId("confirm-move-connect")).toHaveCount(0)
})

test("a capped device keeps working for known client networks", async ({ page }) => {
  const status: ConnectStatus = { ...OFF, state: "online", host: HOST, certificate_valid_until: Date.now() + CAP_DURATION, client_networks_capped_until: Date.now() + CAP_DURATION }
  await page.route("**/api/connect", (route) => route.fulfill({ json: status }))
  await signIn(page)
  await openSettings(page)
  await page.getByTestId("open-devices").click()
  const section = page.getByTestId("connect-section")
  await expect(section.getByTestId("connect-status")).toHaveText("Online")
  const details = await openDetails(page)
  await expect(details.getByTestId("connect-cap")).toContainText(CAP_NOTICE)
  await expect(details.getByTestId("connect-cap")).toContainText(KNOWN_NETWORKS)
})

test("a foreign certificate warning stays through a failed check, which reads unknown, and a flooded log warns", async ({ page }) => {
  let status: ConnectStatus = { ...OFF, state: "online", host: HOST, certificate_valid_until: Date.now() + CAP_DURATION, transparency: { checked_at: Date.now(), error: null, overflow: null, foreign: [FOREIGN], omitted: OMITTED_COUNT } }
  await page.route("**/api/connect", (route) => route.fulfill({ json: status }))
  await signIn(page)
  await openSettings(page)
  await page.getByTestId("open-devices").click()
  const section = page.getByTestId("connect-section")
  const warning = section.getByTestId("connect-foreign-certificate")
  await expect(warning).toContainText(FOREIGN_CERTIFICATE)
  await expect(warning).toContainText(`Serial ${FOREIGN.serial}, issued by ${FOREIGN.issuer}`)
  await expect(warning.getByRole("link", { name: "Log entry" })).toHaveAttribute("href", FOREIGN.link)
  await expect(warning.getByRole("link", { name: "What this means" })).toHaveAttribute("href", TRUST_MODEL_URL)
  await expect(section.getByTestId("connect-omitted-foreign")).toHaveText(`${OMITTED_COUNT} ${MORE_FOREIGN}`)
  await expect(section.getByTestId("connect-url")).toHaveText(`https://${HOST}`)
  await expect(section.locator('a:has([data-testid="connect-url"])')).toHaveCount(0)
  await expect(section.getByTestId("copy-connect-url")).toHaveCount(0)
  const details = await openDetails(page)
  await expect(details.getByTestId("connect-transparency")).toContainText(TRANSPARENCY_CHECKED)
  status = { ...status, transparency: { ...status.transparency, error: SEARCH_FAILED } }
  await expect(details.getByTestId("connect-transparency")).toContainText(`${TRANSPARENCY_UNKNOWN} ${SEARCH_FAILED}.`)
  await page.keyboard.press("Escape")
  await expect(warning).toBeVisible()
  status = { ...status, transparency: { ...status.transparency, error: null, overflow: FLOODED_COUNT } }
  const flooded = section.getByTestId("connect-flooded-log")
  await expect(flooded).toContainText(`${FLOODED_LOG} It lists ${FLOODED_COUNT} certificates`)
  await expect(flooded.getByRole("link", { name: "What this means" })).toHaveAttribute("href", TRUST_MODEL_URL)
  await expect(warning).toBeVisible()
})

for (const [name, message] of [["banned", BANNED], ["closed", CLOSED]]) {
  test(`registration explains a ${name} relay refusal`, async ({ page }) => {
    await page.route("**/api/connect", (route) => route.fulfill({ json: { ...OFF, state: "registering", tunnel_error: message } }))
    await signIn(page)
    await openSettings(page)
    await page.getByTestId("open-devices").click()
    const section = page.getByTestId("connect-section")
    await expect(section.getByTestId("connect-status")).toHaveText("Error")
    await expect(section.getByRole("alert")).toContainText(message)
  })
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
  await expect(connect.getByTestId("connect-progress").locator('[data-step="certificate"]')).toHaveAttribute("data-state", "active")
  await expect(connect.locator('a:has([data-testid="connect-url"])')).toHaveCount(0)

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
  const link = connect.locator('a:has([data-testid="connect-url"])')
  await expect(link).toHaveAttribute("href", `https://${HOST}`)
  await expect(link).toHaveAttribute("target", "_blank")
  await expect(connect.getByTestId("connect-status")).toHaveText("Online")
  await expect(connect.getByTestId("connect-progress")).toHaveCount(0)
  await page.context().grantPermissions(["clipboard-read", "clipboard-write"])
  await connect.getByTestId("copy-connect-url").click()
  await expect.poll(() => page.evaluate(() => navigator.clipboard.readText())).toBe(`https://${HOST}`)
  const details = await openDetails(page)
  await expect(details.getByTestId("connect-steps").locator('[data-state="done"]')).toHaveCount(5)
  await details.getByRole("button", { name: "Disable", exact: true }).click()
  await expect(details.getByRole("button", { name: "Enable", exact: true })).toBeVisible()
  await details.getByRole("button", { name: "Forget", exact: true }).click()
  await expect(page.getByRole("alertdialog")).toBeVisible()
  expect(changes).not.toContain("DELETE /api/connect")
  await page.getByTestId("confirm-forget-connect").click()
  await expect(details.getByRole("button", { name: "Forget", exact: true })).toHaveCount(0)
  await details.getByRole("button", { name: "Close", exact: true }).click()
  await expect(connect.getByTestId("connect-status")).toHaveText("Off")
  await expect(connect.getByTestId("connect-url")).toHaveCount(0)
  await expect.poll(() => changes).toEqual(["POST /api/connect", "POST /api/connect/disable", "DELETE /api/connect"])
})

test("Connect selects a location and confirms an address change", async ({ page }) => {
  const europe = { id: "eu", name: "Europe (Falkenstein, Germany)" }
  const unitedStates = { id: "us", name: "United States (Ashburn, Virginia)" }
  let status: ConnectStatus = { ...OFF, state: "online", host: HOST, location: europe, device_location: europe.id }
  const changes: unknown[] = []
  await page.route("**/api/connect", async (route) => {
    if (route.request().method() === "POST") {
      const change = route.request().postDataJSON()
      changes.push(change)
      status = { ...status, location: change.location === "auto" ? status.location : change.location === "us" ? unitedStates : europe, device_location: change.location === "auto" ? status.device_location : change.location, location_auto: change.location === "auto" }
    }
    await route.fulfill({ json: status })
  })
  await signIn(page)
  await openSettings(page)
  await page.getByTestId("open-devices").click()
  const section = await openDetails(page)
  await expect(section.getByRole("combobox", { name: "Location" })).toContainText("Closest (automatic)")
  await expect(section.getByTestId("connect-location")).toHaveText(`${europe.name} · chosen automatically`)
  await section.getByRole("combobox", { name: "Location" }).click()
  await page.getByRole("option", { name: "United States", exact: true }).click()
  const confirm = page.getByRole("alertdialog")
  await expect(confirm).toContainText("Existing bookmarks and QR codes stop working.")
  await expect(confirm).toContainText("A node that reaches it only through connect needs a new invitation.")
  expect(changes).toEqual([])
  await confirm.getByRole("button", { name: "Cancel" }).click()
  await expect(confirm).toHaveCount(0)
  expect(changes).toEqual([])
  await section.getByRole("combobox", { name: "Location" }).click()
  await page.getByRole("option", { name: "United States", exact: true }).click()
  await page.getByTestId("confirm-move-connect").click()
  await expect(section.getByTestId("connect-location")).toHaveText(unitedStates.name)
  await expect.poll(() => changes).toEqual([{ location: "us", expected_device_id: null }])
  await section.getByRole("combobox", { name: "Location" }).click()
  await page.getByRole("option", { name: "Closest (automatic)", exact: true }).click()
  await expect(page.getByRole("alertdialog")).toHaveCount(0)
  await expect.poll(() => changes).toEqual([{ location: "us", expected_device_id: null }, { location: "auto" }])
})

test("Auto confirms a legacy address move while connect is off", async ({ page }) => {
  let status: ConnectStatus = { ...OFF, host: HOST, move_required: true, relay: "https://relay.caudra.net" }
  const changes: unknown[] = []
  await page.route("**/api/connect", async (route) => {
    if (route.request().method() === "POST") {
      changes.push(route.request().postDataJSON())
      status = { ...status, state: "online", move_required: false, location: { id: "eu", name: "Europe" } }
    }
    await route.fulfill({ json: status })
  })
  await signIn(page)
  await openSettings(page)
  await page.getByTestId("open-devices").click()
  const section = page.getByTestId("connect-section")
  await expect(section.getByTestId("connect-status")).toHaveText("Off")
  const details = await openDetails(page)
  await details.getByRole("combobox", { name: "Location" }).click()
  await page.getByRole("option", { name: "Closest (automatic)", exact: true }).click()
  const confirm = page.getByRole("alertdialog")
  await expect(confirm).toContainText("Existing bookmarks and QR codes stop working.")
  expect(changes).toEqual([])
  await confirm.getByRole("button", { name: "Cancel" }).click()
  await expect(confirm).toHaveCount(0)
  expect(changes).toEqual([])
  await details.getByRole("button", { name: "Enable", exact: true }).click()
  await expect(confirm).toBeVisible()
  await page.getByTestId("confirm-move-connect").click()
  await expect.poll(() => changes).toEqual([{ expected_device_id: null }])
  await expect(section.getByTestId("connect-status")).toHaveText("Waiting for certificate")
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

test("a stale confirmation refreshes the device and asks again", async ({ page }) => {
  const changedHost = "p3wn6ky2dqa7mzr5vxcj4thbue.changed.us.d.example.test"
  let status: ConnectStatus = { ...OFF, host: HOST, device_id: "old", move_required: true, location_auto: false, location: { id: "eu", name: "Europe" } }
  const changes: unknown[] = []
  await page.route("**/api/connect", async (route) => {
    if (route.request().method() === "POST") {
      changes.push(route.request().postDataJSON())
      if (changes.length === 1) {
        status = { ...status, host: changedHost, device_id: "changed" }
        await route.fulfill({ status: 409, json: { error: "The connect device changed since confirmation.", reason: MOVED_REFUSAL } })
        return
      }
      status = { ...status, state: "online", move_required: false, device_location: "eu" }
    }
    await route.fulfill({ json: status })
  })
  await signIn(page)
  await openSettings(page)
  await page.getByTestId("open-devices").click()
  const section = page.getByTestId("connect-section")
  await expect((await openDetails(page)).getByRole("combobox", { name: "Location" })).toBeVisible()
  await page.keyboard.press("Escape")
  await section.getByRole("button", { name: "Enable", exact: true }).click()
  await expect(page.getByRole("alertdialog")).toContainText(HOST)
  await page.getByTestId("confirm-move-connect").click()
  await expect(page.getByRole("alertdialog")).toContainText(changedHost)
  expect(changes).toEqual([{ expected_device_id: "old" }])
  await page.getByTestId("confirm-move-connect").click()
  await expect(section.getByTestId("connect-status")).toHaveText("Waiting for certificate")
  expect(changes).toEqual([{ expected_device_id: "old" }, { expected_device_id: "changed" }])
})

test("Connect rotates its address after confirmation", async ({ page }) => {
  let status: ConnectStatus = { ...OFF, state: "online", host: HOST, certificate_valid_until: Date.now() + 60_000 }
  const changes: string[] = []
  await page.route("**/api/connect{,/rotate}", async (route) => {
    const method = route.request().method()
    if (method !== "GET") changes.push(`${method} ${new URL(route.request().url()).pathname}`)
    if (route.request().url().endsWith("/rotate")) status = { ...status, host: ROTATED_HOST }
    await route.fulfill({ json: status })
  })
  await signIn(page)
  await openSettings(page)
  await page.getByTestId("open-devices").click()
  const section = page.getByTestId("connect-section")
  await expect(section.getByTestId("connect-url")).toHaveText(`https://${HOST}`)
  const details = await openDetails(page)
  await details.getByRole("button", { name: ROTATE_LABEL, exact: true }).click()
  const confirm = page.getByRole("alertdialog")
  await expect(confirm).toContainText(`https://${HOST}`)
  await expect(confirm).toContainText(ROTATE_CONNECT)
  await confirm.getByRole("button", { name: "Cancel" }).click()
  await expect(confirm).toHaveCount(0)
  expect(changes).toEqual([])
  await details.getByRole("button", { name: ROTATE_LABEL, exact: true }).click()
  await page.getByTestId("confirm-rotate-connect").click()
  await expect(section.getByTestId("connect-url")).toHaveText(`https://${ROTATED_HOST}`)
  await expect(section.getByTestId("connect-status")).toHaveText("Online")
  expect(changes).toEqual(["POST /api/connect/rotate"])
})

test("a page on the rotated address opens the sign-in link at the new one", async ({ page }) => {
  await signIn(page)
  const here = new URL(page.url())
  const signInUrl = `https://${ROTATED_HOST}/#code=fresh`
  let status: ConnectStatus = { ...OFF, state: "online", host: here.host, certificate_valid_until: Date.now() + 60_000 }
  await page.route("**/api/connect{,/rotate}", async (route) => {
    const rotated = route.request().url().endsWith("/rotate")
    if (rotated) status = { ...status, host: ROTATED_HOST }
    await route.fulfill({ json: rotated ? { ...status, sign_in_url: signInUrl } : status })
  })
  await page.route(`https://${ROTATED_HOST}/**`, (route) => route.fulfill({ contentType: "text/html", body: "" }))
  await openSettings(page)
  await page.getByTestId("open-devices").click()
  await (await openDetails(page)).getByRole("button", { name: ROTATE_LABEL, exact: true }).click()
  await expect(page.getByRole("alertdialog")).toContainText(ROTATE_HERE)
  await page.getByTestId("confirm-rotate-connect").click()
  await page.waitForURL(signInUrl)
})
