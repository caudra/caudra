import { expect, test, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { promisify } from "node:util"

import { legacyNodeId } from "../client/src/lib/node-id"
import { REVOKED_PROVIDER_ACCOUNTS } from "../client/src/nodes/fleet"
import { testNodeId } from "../client/src/test/ids"
import { PHONE_LAYOUT_PX } from "../src/lib/breakpoints"
import { startSession } from "./actions"
import { openServerPage } from "./settings"

const exec = promisify(execFile)
const NODES = "/api/nodes"
const GPU = testNodeId("gpu")
const NAS = testNodeId("nas")
const OLD = testNodeId("old")
const LEGACY_FINGERPRINT = "aLRxlCJBsQD_nG7nv3s6O5meCw9QWEyLt6OaKRAMFo0"
const LEGACY_ID = legacyNodeId(LEGACY_FINGERPRINT)
const path = (page: Page) => new URL(page.url()).pathname

function paired(id: string, label: string) {
  return {
    id, label, kind: "remote", online: true, managed: true, no_manage: false, instances: [], sessions: { total: 0, offline: 0 }, scopes: [],
    created_at: null, last_seen: null, revoked_at: null as number | null,
  }
}

async function signIn(page: Page) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
}

test("machine appearance is a browser preference and resets to automatic", async ({ page }) => {
  await signIn(page)
  const main = await openServerPage(page, "nodes")
  const card = main.getByTestId("hub-card")
  const mark = card.getByTestId("machine-mark")
  const menu = card.getByRole("button", { name: /^Actions for/ })
  const edit = async () => {
    await menu.click()
    await page.getByTestId("customize-machine").click()
    return page.getByRole("dialog", { name: "Machine icon and color" })
  }
  await expect(mark).toHaveAttribute("data-shape", "home")
  const dialog = await edit()
  await dialog.getByTitle("diamond").click()
  await dialog.getByTitle("Indigo").click()
  await dialog.getByRole("button", { name: "Save" }).click()
  await expect(menu).toBeFocused()
  await expect(mark).toHaveAttribute("data-shape", "diamond")
  await page.reload()
  await expect(mark).toHaveAttribute("data-shape", "diamond")
  await expect(mark).toHaveCSS("--machine-hue", "280")
  await edit()
  await dialog.getByRole("button", { name: "Reset to automatic" }).click()
  await dialog.getByRole("button", { name: "Save" }).click()
  await expect(mark).toHaveAttribute("data-shape", "home")
})

test("the server's pages open from Settings, follow Back, and return to the workspace", async ({ page }) => {
  await signIn(page)
  const main = await openServerPage(page, "nodes")
  await expect(main.getByRole("heading", { level: 1, name: "Nodes", exact: true })).toBeVisible()
  await expect(page.getByRole("navigation", { name: "Server", exact: true })).toBeVisible()
  await expect(page.getByTestId("fleet-page-nodes")).toHaveAttribute("aria-current", "page")

  await main.getByTestId("hub-card").getByRole("button", { name: await main.getByTestId("hub-label").innerText(), exact: true }).click()
  await expect.poll(() => path(page)).toBe("/nodes/self/overview")
  await expect(main.getByTestId("hub-details")).toBeVisible()
  await main.getByTestId("node-section-providers").click()
  await expect.poll(() => path(page)).toBe("/nodes/self/providers")
  await expect(main.getByTestId("node-providers")).toBeVisible()

  await page.getByTestId("fleet-page-devices").click()
  await expect(main.getByRole("heading", { level: 1, name: "Devices", exact: true })).toBeFocused()
  await expect(page).toHaveTitle("Devices · Caudra")
  await page.getByTestId("fleet-page-integrations").click()
  await expect.poll(() => path(page)).toBe("/hub/integrations")
  await page.getByTestId("fleet-page-connect").click()
  await expect.poll(() => path(page)).toBe("/hub/connect")
  await page.getByTestId("fleet-page-push").click()
  await expect(main.getByRole("heading", { level: 1, name: "Notifications", exact: true })).toBeFocused()

  for (const expected of ["/hub/connect", "/hub/integrations", "/hub/devices", "/nodes/self/providers", "/nodes/self/overview", "/nodes"]) {
    await page.goBack()
    await expect.poll(() => path(page)).toBe(expected)
  }
  await expect(main.getByRole("heading", { level: 1, name: "Nodes", exact: true })).toBeVisible()

  await page.getByTestId("leave-fleet").click()
  await expect(page.getByTestId("fleet")).toHaveCount(0)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  await expect.poll(() => path(page)).toBe("/")
})

test("a node's address opens its overview, survives a reload, and the picker keeps the section", async ({ page }) => {
  await signIn(page)
  await page.goto("/nodes/self")
  await expect.poll(() => path(page)).toBe("/nodes/self/overview")
  const main = page.getByRole("main")
  await expect(main.getByTestId("hub-details")).toBeVisible()

  await page.goto("/nodes/self/providers")
  await expect(main.getByTestId("node-providers")).toBeVisible()
  await page.reload()
  await expect(main.getByTestId("node-providers")).toBeVisible()
  await expect(page.getByTestId("node-section-providers")).toHaveAttribute("aria-current", "page")

  await page.getByTestId("node-picker").click()
  await page.getByRole("option").first().click()
  await expect.poll(() => path(page)).toBe("/nodes/self/providers")

  await page.goto("/nodes/missing-node/overview")
  await expect(main.getByTestId("no-such-node")).toBeVisible()

  await page.goto("/hub/devices")
  await expect(main.getByRole("heading", { level: 1, name: "Devices", exact: true })).toBeVisible()
  await expect(main.getByTestId("device-row").first()).toBeVisible()
})

test("a help button on a server page opens the docs beside it, and closing them leaves the page as it was", async ({ page }) => {
  await signIn(page)
  await page.goto("/hub/devices")
  const main = page.getByRole("main")
  await main.getByRole("button", { name: "Help with Devices", exact: true }).click()
  const docs = page.getByTestId("fleet-docs")
  await expect(docs.getByRole("heading", { name: "Devices", exact: true })).toBeVisible()
  await expect.poll(() => path(page)).toBe("/hub/devices")
  await expect.poll(() => new URL(page.url()).searchParams.get("section")).toBe("devices")

  const handle = page.getByRole("separator", { name: "Resize docs" })
  const width = () => docs.evaluate(node => node.clientWidth)
  let resized: number | undefined
  if (page.viewportSize()!.width >= PHONE_LAYOUT_PX) {
    const initial = await width()
    await handle.press("ArrowLeft")
    await expect.poll(width).toBeGreaterThan(initial)
    resized = await width()
    await docs.getByRole("button", { name: "Close docs", exact: true }).click()
    await main.getByRole("button", { name: "Help with Devices", exact: true }).click()
    await expect.poll(width).toBe(resized)
  } else {
    await expect(handle).toHaveCount(0)
  }
  await page.reload()
  await expect(docs.getByRole("heading", { name: "Devices", exact: true })).toBeVisible()
  if (resized !== undefined) await expect.poll(width).toBe(resized)
  await docs.getByRole("button", { name: "Close docs", exact: true }).click()
  await expect(docs).toHaveCount(0)
  await expect(main.getByRole("heading", { level: 1, name: "Devices", exact: true })).toBeVisible()
  await expect.poll(() => path(page)).toBe("/hub/devices")
})

test("Settings and the palette open caudra connect and Notifications directly", async ({ page }) => {
  await signIn(page)
  const main = await openServerPage(page, "connect")
  await expect.poll(() => path(page)).toBe("/hub/connect")
  await expect(main.getByRole("heading", { level: 1, name: "caudra connect", exact: true })).toBeVisible()
  await expect(page.getByRole("dialog", { includeHidden: true })).toHaveCount(0)

  await page.keyboard.press("ControlOrMeta+k")
  const palette = page.getByRole("dialog", { name: "Go to anything", exact: true })
  await palette.getByRole("combobox").fill(">Open Notifications")
  await palette.getByRole("option", { name: "Open Notifications", exact: true }).click()
  await expect.poll(() => path(page)).toBe("/hub/push")
})

test("a reload of Nodes entered from a session stays on Nodes, and leaving returns to the session", async ({ page }) => {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  await signIn(page)
  const session = await startSession(page, runtime.project)
  const main = await openServerPage(page, "nodes")
  await expect.poll(() => path(page)).toBe("/nodes")

  await page.reload()
  await expect(main.getByTestId("hub-card")).toBeVisible()
  await expect(page.getByTestId("prompt").filter({ visible: true })).toHaveCount(0)
  expect(path(page)).toBe("/nodes")

  await page.getByTestId("leave-fleet").click()
  await expect.poll(() => path(page)).toBe(session)
})

test("signing this browser out on Devices shows the sign-in in place of the page", async ({ page }) => {
  await signIn(page)
  const main = await openServerPage(page, "devices")
  const current = main.getByTestId("device-row").filter({ has: page.getByTestId("this-device") })
  await current.getByRole("button", { name: /^Actions for / }).click()
  await page.getByTestId("sign-out-device").click()

  await expect(page.getByTestId("sign-in")).toBeVisible()
  await expect(page.getByTestId("fleet")).toHaveCount(0)
})

test("a rename left open on one node never reaches another, and a revoked node's accounts say why they are missing", async ({ page }) => {
  const renamed: string[] = []
  await page.route((url) => url.pathname === NODES, (route) => route.fulfill({ json: [paired(GPU, "gpu"), paired(NAS, "nas"), { ...paired(OLD, "old"), online: false, revoked_at: Date.now() }] }))
  await page.route((url) => url.pathname.startsWith(`${NODES}/`), (route) => {
    renamed.push(route.request().method())
    return route.fulfill({ json: paired(NAS, "nas") })
  })
  await signIn(page)
  await page.goto(`/nodes/${GPU}/overview`)
  const main = page.getByRole("main")
  await main.getByTestId("rename-node").click()
  await main.getByRole("textbox", { name: "Node name", exact: true }).fill("draft")

  await page.getByTestId("node-picker").click()
  await page.getByRole("option", { name: "nas", exact: true }).click()
  await expect.poll(() => path(page)).toBe(`/nodes/${NAS}/overview`)
  await expect(main.getByTestId("rename-node-form")).toHaveCount(0)
  await main.getByTestId("rename-node").click()
  await expect(main.getByRole("textbox", { name: "Node name", exact: true })).toHaveValue("nas")
  expect(renamed).toEqual([])

  await page.goto(`/nodes/${OLD}/providers`)
  await expect(main.getByTestId("node-provider-accounts-status")).toHaveText(REVOKED_PROVIDER_ACCOUNTS)
})

test("a node's overview shows its id and copies it, and the node's id in its fingerprint form opens the same node", async ({ page, context }, info) => {
  test.skip(info.project.name !== "desktop", "one viewport covers the clipboard")
  await context.grantPermissions(["clipboard-read", "clipboard-write"])
  await page.route((url) => url.pathname === NODES, (route) => route.fulfill({ json: [paired(LEGACY_ID, "gpu")] }))
  await signIn(page)
  await page.goto(`/nodes/${LEGACY_FINGERPRINT}/overview`)
  const main = page.getByRole("main")

  await expect(main.getByTestId("node-id")).toHaveText(LEGACY_ID)
  await main.getByTestId("node-id-copy").click()
  await expect.poll(() => page.evaluate(() => navigator.clipboard.readText())).toBe(LEGACY_ID)
})

test("an edge swipe on a phone leaves a server page as it is", async ({ page, context }) => {
  test.skip(page.viewportSize()!.width >= PHONE_LAYOUT_PX, "Only a phone swipes back")
  await signIn(page)
  await openServerPage(page, "nodes")
  await expect(page.getByRole("main").getByTestId("hub-card")).toBeVisible()

  const cdp = await context.newCDPSession(page)
  for (const [type, x] of [["touchStart", 4], ["touchMove", 120], ["touchEnd", 220]] as const)
    await cdp.send("Input.dispatchTouchEvent", { type, touchPoints: type === "touchEnd" ? [] : [{ x, y: 400, id: 1 }] })
  await cdp.detach()
  await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))))

  await expect(page.getByRole("dialog", { name: "Sidebar" })).toHaveCount(0)
  expect(path(page)).toBe("/nodes")
})
