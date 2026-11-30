import { expect, test, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { promisify } from "node:util"

import { SECRET_SET, STALE } from "../client/src/settings/form"
import { openServerPage } from "./settings"

const exec = promisify(execFile)
const USER_AGENT = "web.user_agent"
const FIRST_SECTION = "/nodes/self/settings/web"
const GLOBAL = "Global"
const DEFAULT = "Default"
const SCHEMA = "/api/n/self/manage/settings/schema"
const SETTINGS = "/api/n/self/manage/settings"
const SECRET_KEY = "web.token"
const CANARY = "sk-e2e-canary-0123456789"
const REVISION = "r1"
const path = (page: Page) => new URL(page.url()).pathname
const field = (page: Page, key: string) => page.getByRole("main").getByTestId(`settings-field-${key}`)

async function signIn(page: Page) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
}

/** Sets the user agent on `page`'s settings form and saves it. */
async function saveUserAgent(page: Page, value: string) {
  await field(page, USER_AGENT).getByRole("textbox").fill(value)
  await page.getByTestId("settings-save").click()
}

/** Puts the user agent back to its default, so later specs see the file as it was. */
async function resetUserAgent(page: Page) {
  await page.goto(FIRST_SECTION)
  const row = field(page, USER_AGENT)
  await row.getByTestId("settings-reset").click()
  await page.getByTestId("settings-save").click()
  await expect(row.getByTestId("settings-source")).toHaveText(DEFAULT)
}

test("Server settings opens this node's first section, and a saved change survives a reload", async ({ page }) => {
  await signIn(page)
  await openServerPage(page, "server-settings")
  await expect.poll(() => path(page)).toBe(FIRST_SECTION)
  await expect(page.getByTestId("settings-section-web")).toHaveAttribute("aria-current", "page")

  await saveUserAgent(page, "caudra-e2e/1")
  const row = field(page, USER_AGENT)
  await expect(row.getByTestId("settings-source")).toHaveText(GLOBAL)
  await page.reload()
  await expect(row.getByRole("textbox")).toHaveValue("caudra-e2e/1")
  await expect(row.getByTestId("settings-source")).toHaveText(GLOBAL)

  await resetUserAgent(page)
})

test("a save over another editor's change is refused, and Reload shows theirs", async ({ page, context }) => {
  await signIn(page)
  await page.goto(FIRST_SECTION)
  await expect(field(page, USER_AGENT)).toBeVisible()

  const other = await context.newPage()
  await other.goto(FIRST_SECTION)
  await saveUserAgent(other, "theirs/1")
  await expect(field(other, USER_AGENT).getByTestId("settings-source")).toHaveText(GLOBAL)
  await other.close()

  await saveUserAgent(page, "mine/1")
  await expect(page.getByTestId("settings-conflict")).toContainText(STALE)
  await page.getByTestId("settings-reload").click()
  await expect(page.getByTestId("settings-conflict")).toHaveCount(0)
  await expect(field(page, USER_AGENT).getByRole("textbox")).toHaveValue("theirs/1")

  await resetUserAgent(page)
})

test("a secret is never shown: it reads as set, and a replacement goes only to the node", async ({ page }) => {
  const schema = {
    version: 1,
    sections: [{
      id: "web", title: "Web", tables: [{
        path: ["web"], docs: "configuration#web", fields: [{
          key: SECRET_KEY, name: "token", kind: "text", default: null, default_text: null, min: null, max: null, choices: [], env: null,
          description: "", secret: true, scope: "global", applies: "new_session",
        }],
      }],
    }],
  }
  const envelope = { stored: { state: "hidden" }, effective: { state: "hidden" }, source: "global", locked_by: null, revision: REVISION, applies: "new_session" }
  const written: unknown[] = []
  await page.route((url) => url.pathname === SCHEMA, (route) => route.fulfill({ json: schema }))
  await page.route((url) => url.pathname === SETTINGS, (route) => {
    if (route.request().method() !== "PATCH") return route.fulfill({ json: { revision: REVISION, project: null, settings: { [SECRET_KEY]: envelope } } })
    written.push({ ifMatch: route.request().headers()["if-match"], body: route.request().postDataJSON() })
    return route.fulfill({ json: { revision: REVISION, changed: [{ key: SECRET_KEY, applies: "new_session" }] } })
  })
  await signIn(page)
  await page.goto(FIRST_SECTION)

  const row = field(page, SECRET_KEY)
  await expect(row.getByTestId("settings-secret-state")).toHaveText(SECRET_SET)
  await expect(row.getByTestId("settings-reset")).toHaveCount(0)
  await row.getByTestId("settings-secret-replace").click()
  const input = row.getByTestId("settings-secret-input")
  await expect(input).toHaveAttribute("type", "password")
  await expect(input).toHaveValue("")
  await input.fill(CANARY)
  await page.getByTestId("settings-save").click()

  await expect(row.getByTestId("settings-secret-state")).toHaveText(SECRET_SET)
  expect(written).toEqual([{ ifMatch: `"${REVISION}"`, body: { edits: [{ op: "set", key: SECRET_KEY, value: CANARY }] } }])
  await expect(page.getByRole("main")).not.toContainText(CANARY)
})
