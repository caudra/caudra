import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { promisify } from "node:util"

import { REBUILT_TEXT } from "../src/lib/toast"
import { appAction } from "./menus"

const EVENTS = "**/api/events"
const INFO_PATH = "/api/info"
const OTHER_VERSION = "999.0.0-e2e"
const UPDATE_TEXT = `The server now runs Caudra ${OTHER_VERSION}. Refresh to load it.`
const OTHER_PID = 999_999
const OTHER_BUILD = "e2e-other-build"
const SEARCH = "Search everything"
const ASSETS = "/assets/"
const NOT_FOUND = 404
const BUILD_CONTENT = /(<meta name="caudra-web-ui" content=")[^"]*"/
const exec = promisify(execFile)

/** Signs in, returning what the server answered the page's info request
 * with: the version the page was built for, and the server's own build. */
async function signIn(page: Page): Promise<{ version: string; web_ui: string }> {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  const info = page.waitForResponse((response) => new URL(response.url()).pathname === INFO_PATH && response.ok())
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  return (await info).json()
}

/** Answers every event stream with `info` and an empty snapshot, then ends
 * it, which the page reconnects from. Counts the streams asked for: one
 * asked after another means the page heard all of the one before. */
async function answerStreams(page: Page, info: { version: string; pid: number; web_ui?: string }) {
  const asked = { count: 0 }
  const body =
    `event: info\ndata: ${JSON.stringify({ ...info, started_at: "2026-11-09T00:00:00Z", ephemeral: false })}\n\n` +
    `event: snapshot\ndata: []\n\n`
  await page.route(EVENTS, (route) => {
    asked.count++
    return route.fulfill({ status: 200, contentType: "text/event-stream", body })
  })
  return asked
}

test("a server on another version offers one Refresh, which loads the page again", async ({ page }) => {
  await signIn(page)
  const asked = await answerStreams(page, { version: OTHER_VERSION, pid: OTHER_PID })
  await page.reload()

  const notice = page.getByText(UPDATE_TEXT, { exact: true })
  await expect(notice).toBeVisible()
  await expect(page.getByRole("button", { name: "Refresh", exact: true })).toBeVisible()
  const heard = asked.count
  await expect.poll(() => asked.count).toBeGreaterThan(heard + 1)
  await expect(notice).toHaveCount(1)

  await page.unroute(EVENTS)
  const reloaded = page.waitForEvent("load")
  await page.getByRole("button", { name: "Refresh", exact: true }).click()
  await reloaded
  await expect(page.getByText("The Caudra server is unreachable")).toHaveCount(0)
  await expect(notice).toHaveCount(0)
})

test("a server restarted on the page's version offers nothing", async ({ page }) => {
  const { version } = await signIn(page)
  const asked = await answerStreams(page, { version, pid: OTHER_PID })
  await page.reload()

  await expect.poll(() => asked.count).toBeGreaterThan(1)
  await expect(page.getByText("Refresh to load it.")).toHaveCount(0)
})

/** Names `build` in every page the browser loads and `OTHER_BUILD` in the
 * page the app fetches to check its build, as Caudra's server would: the Vite
 * preview server sends the page with the placeholder, which names none. Runs
 * `served` before answering the app's fetch. */
async function nameBuilds(page: Page, build: string, served: () => Promise<void> = async () => {}) {
  await page.route((url) => url.pathname === "/", async (route) => {
    const fetched = route.request().resourceType() === "fetch"
    if (fetched) await served()
    const html = await (await route.fetch()).text()
    return route.fulfill({ status: 200, contentType: "text/html", body: html.replace(BUILD_CONTENT, `$1${fetched ? OTHER_BUILD : build}"`) })
  })
}

test("a server on another build of the page's version offers one Refresh", async ({ page }) => {
  const { version, web_ui } = await signIn(page)
  await nameBuilds(page, web_ui)
  const asked = await answerStreams(page, { version, pid: OTHER_PID, web_ui: OTHER_BUILD })
  await page.reload()

  const notice = page.getByText(REBUILT_TEXT, { exact: true })
  await expect(notice).toBeVisible()
  const heard = asked.count
  await expect.poll(() => asked.count).toBeGreaterThan(heard + 1)
  await expect(notice).toHaveCount(1)
  await expect(page.getByRole("button", { name: "Refresh", exact: true })).toBeVisible()
})

test("a part of the page an older build named loads the server's new build", async ({ page }) => {
  const { web_ui } = await signIn(page)
  const missing = (url: URL) => url.pathname.startsWith(ASSETS)
  await nameBuilds(page, web_ui, () => page.unroute(missing))
  await page.reload()
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  await page.route(missing, (route) => route.fulfill({ status: NOT_FOUND }))

  const reloaded = page.waitForEvent("load")
  await appAction(page, SEARCH)
  await reloaded

  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  await expect(page.getByTestId("app-error")).toHaveCount(0)
  await expect(page.getByRole("combobox", { name: SEARCH })).toHaveCount(0)
})
