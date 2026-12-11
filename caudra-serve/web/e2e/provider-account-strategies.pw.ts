import { expect, test, type Page, type Route } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { promisify } from "node:util"

import { PROVIDER_ACCOUNTS_SAVED, nextUpText, STRATEGY_LABELS, SWITCH_LABEL } from "../client/src/provider-accounts/pool"
import { dropped, moveLabel } from "../src/provider-accounts/reorder-list"

const exec = promisify(execFile)
const PAGE = "/nodes/self/credentials"
const PROVIDER_ACCOUNTS = "/api/n/self/manage/provider-accounts"
const PROVIDER = "/api/n/self/manage/provider-accounts/anthropic"
const REFRESH = "/api/n/self/manage/provider-accounts/refresh"
const ACCEPTED = 202
const STALE = 412
const WORK = "work"
const HOME = "home"
const LENT = "lent"
const LIST_FIRST = 0
const DEVICE_TOKEN = "caudra-device-token"
const PHONE = { width: 390, height: 844 }

interface Pool {
  revision: number
  strategy: "drain" | "ordered" | "paced"
  order: string[]
  selection: string
}

function providerAccount(name: string, used: number, hub?: string) {
  return {
    name, ...(hub && { hub_provider_account: hub }), kind: "subscription", state: "healthy", pinned: false, orderable: hub === undefined, fallback: false,
    takes_fallback: false, plan: "max", left_percent: 100 - used, windows: [{ label: "5h", used_percent: used, resets_at: null }],
    observed_at: null, reading_age_secs: 30, rate_limited_until: null,
  }
}

/** A node whose Anthropic accounts the page reads and changes, holding each change it takes. */
function listing(pool: Pool) {
  const providerAccounts = [...pool.order.map((name) => providerAccount(name, name === WORK ? 40 : 85)), providerAccount(LENT, 10, WORK)]
  return {
    revision: String(pool.revision),
    across: [],
    providers: [{
      provider: "anthropic", name: "Anthropic", auto: pool.selection === "auto", overridden: false, locked_by: null, strategy: pool.strategy,
      switch_below: 5, prefer_below: 20, windows: null, next: { provider_account: pool.order[LIST_FIRST]!, exhausted: false },
      selection: pool.selection, effective_selection: pool.selection,
      accounts: providerAccounts.map((listed) => ({ ...listed, pin: listed.name, pinnable: true, pinned: listed.name === pool.selection })),
    }],
  }
}

async function signIn(page: Page) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
}

/** Serves `pool` at the node's accounts routes, refusing a change against any revision but the current one. */
async function serve(page: Page, pool: Pool) {
  const changes: unknown[] = []
  await page.route((url) => [PROVIDER_ACCOUNTS, PROVIDER, REFRESH].includes(url.pathname), async (route: Route) => {
    const request = route.request()
    const path = new URL(request.url()).pathname
    if (path === REFRESH) return route.fulfill({ status: ACCEPTED })
    if (request.method() === "GET") return route.fulfill({ json: listing(pool) })
    if (request.headers()["if-match"] !== `"${pool.revision}"`) return route.fulfill({ status: STALE, json: { error: "changed", kind: "stale_revision" } })
    const change = request.postDataJSON()
    changes.push(change)
    Object.assign(pool, { revision: pool.revision + 1 }, change.strategy && { strategy: change.strategy }, change.order && { order: change.order }, change.selection && { selection: change.selection })
    return route.fulfill({ json: { revision: String(pool.revision), applies: "now" } })
  })
  return changes
}

test("a strategy, a keyboard reorder and a pin taken back each save as one change", async ({ page }) => {
  const changes = await serve(page, { revision: 1, strategy: "drain", order: [WORK, HOME], selection: "auto" })
  await signIn(page)
  await page.goto(PAGE)
  const card = page.getByRole("region", { name: "Anthropic" })
  await expect(card.getByTestId("next-up")).toHaveText(nextUpText({ provider_account: WORK, exhausted: false }))
  await expect(card.getByTestId("quota-tick")).toHaveCount(6)

  await card.getByText(STRATEGY_LABELS.ordered).click()
  await expect(page.getByTestId("provider-accounts-save-bar")).toContainText("1 unsaved change")
  await page.getByTestId("provider-accounts-save").click()
  await expect(page.getByTestId("provider-accounts-saved")).toHaveText(PROVIDER_ACCOUNTS_SAVED)
  await expect(card.getByRole("radio", { name: STRATEGY_LABELS.ordered })).toBeChecked()

  const handle = card.getByRole("button", { name: moveLabel(WORK, 0, 2) })
  await handle.focus()
  await page.keyboard.press("Space")
  await page.keyboard.press("ArrowDown")
  await page.keyboard.press("Space")
  await expect(card.getByTestId("reorder-announcement")).toHaveText(dropped(WORK, 1, 2))
  await expect(card.getByRole("button", { name: moveLabel(WORK, 1, 2) })).toBeFocused()
  await page.getByTestId("provider-accounts-save").click()
  await expect(card.getByTestId("next-up")).toHaveText(nextUpText({ provider_account: HOME, exhausted: false }))

  await card.getByTestId("selection-pinned").click()
  await expect(card.getByTestId("pinned-provider-account")).toBeVisible()
  await expect(page.getByTestId("provider-accounts-save-bar")).toContainText("1 unsaved change")
  await card.getByTestId("selection-auto").click()
  await expect(page.getByTestId("provider-accounts-save-bar")).toHaveCount(0)

  expect(changes).toEqual([{ strategy: "ordered" }, { order: [HOME, WORK] }])
})

test.describe("on a phone", () => {
  test.use({ viewport: PHONE })

  test("dragging a handle reorders the accounts, and the order saved is the one shown", async ({ page }) => {
    const changes = await serve(page, { revision: 1, strategy: "ordered", order: [WORK, HOME], selection: "auto" })
    await signIn(page)
    await page.goto(PAGE)
    const card = page.getByRole("region", { name: "Anthropic" })
    const order = card.getByRole("list", { name: "Anthropic Order" })
    const rows = order.getByRole("listitem")
    await order.scrollIntoViewIfNeeded()
    const from = (await card.getByRole("button", { name: moveLabel(WORK, 0, 2) }).boundingBox())!
    const to = (await rows.nth(1).boundingBox())!

    await page.mouse.move(from.x + from.width / 2, from.y + from.height / 2)
    await page.mouse.down()
    await page.mouse.move(from.x + from.width / 2, to.y + to.height / 2, { steps: 8 })
    await page.mouse.up()
    await expect(card.getByTestId("reorder-announcement")).toHaveText(dropped(WORK, 1, 2))
    await page.getByTestId("provider-accounts-save").click()
    await expect(page.getByTestId("provider-accounts-saved")).toHaveText(PROVIDER_ACCOUNTS_SAVED)

    expect(changes).toEqual([{ order: [HOME, WORK] }])
    await expect(card.getByTestId("next-up")).toHaveText(nextUpText({ provider_account: HOME, exhausted: false }))
  })

  test("the threshold slider and the number fields move together", async ({ page }) => {
    await serve(page, { revision: 1, strategy: "drain", order: [WORK, HOME], selection: "auto" })
    await signIn(page)
    await page.goto(PAGE)
    const card = page.getByRole("region", { name: "Anthropic" })

    await card.getByRole("slider", { name: SWITCH_LABEL }).focus()
    await page.keyboard.press("ArrowRight")

    await expect(card.getByLabel(SWITCH_LABEL, { exact: true }).and(page.locator("input"))).toHaveValue("6")
    await expect(page.getByTestId("provider-accounts-save-bar")).toContainText("1 unsaved change")
  })
})

test("a hub's account stays below the node's own and its handle is never offered", async ({ page }) => {
  await serve(page, { revision: 1, strategy: "ordered", order: [WORK, HOME], selection: "auto" })
  await signIn(page)
  await page.goto(PAGE)
  const card = page.getByRole("region", { name: "Anthropic" })

  await expect(card.getByTestId("reorder-handle")).toHaveCount(2)
  await expect(card.getByTestId("fixed-provider-account")).toContainText(`${WORK} (hub)`)
  await expect(card.getByTestId("fixed-provider-account")).toContainText("Tried after this node's own accounts.")
})

test("the node refuses a change named at a revision it no longer holds", async ({ page }) => {
  await signIn(page)

  const { revision, refused } = await page.evaluate(async ({ key, providerAccounts }) => {
    const authorization = `Bearer ${localStorage.getItem(key)}`
    const listed: { revision: string } = await (await fetch(providerAccounts, { headers: { Authorization: authorization } })).json()
    const answer = await fetch(`${providerAccounts}/scripted`, {
      method: "PATCH",
      headers: { Authorization: authorization, "If-Match": `"${listed.revision}-stale"`, "Content-Type": "application/json" },
      body: JSON.stringify({ strategy: "ordered" }),
    })
    return { revision: listed.revision, refused: [answer.status, ((await answer.json()) as { kind: string }).kind] }
  }, { key: DEVICE_TOKEN, providerAccounts: PROVIDER_ACCOUNTS })

  expect(revision).toMatch(/^[0-9a-f]{64}$/)
  expect(refused).toEqual([STALE, "stale_revision"])
})
