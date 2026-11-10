import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { promisify } from "node:util"

const EVENTS = "**/api/events"
const INFO_PATH = "/api/info"
const OTHER_VERSION = "999.0.0-e2e"
const UPDATE_TEXT = `The server now runs Caudra ${OTHER_VERSION}. Refresh to load it.`
const OTHER_PID = 999_999
const exec = promisify(execFile)

/** Signs in, returning the version the server answered the page's info
 * request with, which is the version the page was built for. */
async function signIn(page: Page): Promise<string> {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  const info = page.waitForResponse((response) => new URL(response.url()).pathname === INFO_PATH && response.ok())
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  return (await (await info).json()).version
}

/** Answers every event stream with `info` and an empty snapshot, then ends
 * it, which the page reconnects from. Counts the streams asked for: one
 * asked after another means the page heard all of the one before. */
async function answerStreams(page: Page, info: { version: string; pid: number }) {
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
  const version = await signIn(page)
  const asked = await answerStreams(page, { version, pid: OTHER_PID })
  await page.reload()

  await expect.poll(() => asked.count).toBeGreaterThan(1)
  await expect(page.getByText("Refresh to load it.")).toHaveCount(0)
})
