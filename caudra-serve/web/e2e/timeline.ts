import { expect, type Locator, type Page, type TestInfo } from "@playwright/test"
import { readFile } from "node:fs/promises"
import { join } from "node:path"

import { CLOSE_CONVERSATION, OPEN_CONVERSATION } from "../client/src/chat/children/words"
import { JUMP_TO_LATEST } from "../client/src/chat/follow"
import { CLOSE_OUTPUT } from "../client/src/chat/shell-view"
import { MS_PER_SECOND, percentOf, rateLabel } from "../client/src/chat/prefill"
import { PROCESSING_PROMPT, prefillText } from "../client/src/status/prefill-words"
import { OVERLOADED_PROMPT, PREFILL_REPLY, PREFILL_REQUESTS, STREAM_PARTS, STREAM_THOUGHT, WAIT_PROMPT, WAIT_REPLY } from "./model"
import { RETRY_NOW_LABEL } from "../client/src/controls/model"

/** The label of a call's rendered HTML page, from `HtmlRender` in `src/chat/tools/bodies/registry.ts`. */
const RENDERED_PAGE = "Rendered page"
/** The label of a `sheet` call's workbook, from `Sheet` in `src/chat/tools/bodies/registry.ts`. */
const SPREADSHEET = "Spreadsheet"
/** The label of a `drawing` call's drawing, from `Drawing` in `src/chat/tools/bodies/registry.ts`. */
const DRAWING = "Drawing"

/** The actions a child's or a background task's menu leads with, among the row's own. */
const CARD_ACTIONS = '[data-testid="stop-child"], [data-testid="background-child"]'

/** A call among the steps a child's Details lists, beside its thoughts and replies. */
export const CALL_STEP = '[data-testid="delegation-step"]:not([data-phase])'

/** The jump button, whatever count of new rows it adds. */
export const jumpToLatest = new RegExp(`^${JUMP_TO_LATEST}`)

/** Past the 30 seconds a request without any history to compare with takes to be called slow. */
const DELAY_TOLD_MS = 45_000
/** Between two progress frames, long enough for the second to measure a rate. */
const PREFILL_SAMPLE_MS = 500
/** Past what any scripted model takes to be called slow. */
const SLOW_WAIT_MS = 60_000

/** `pane` shows the progress `ask` sets off for `PREFILL_PROMPT`: each request's until its response starts. */
export async function expectPrefill(pane: Locator, ask: () => Promise<void>, measured: () => Promise<void>) {
  const page = pane.page()
  const { modelOrigin } = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  let remaining = PREFILL_REQUESTS.flat().length
  const release = async () => {
    await page.request.post(`${modelOrigin}/release`)
    remaining--
  }
  const meter = pane.getByTestId("prefill")
  const bar = meter.getByRole("progressbar", { name: PROCESSING_PROMPT })
  const rate = meter.getByTestId("prefill-rate")
  const [[first, second], [next]] = PREFILL_REQUESTS
  const now = await page.evaluate(() => Date.now())
  await page.clock.setFixedTime(now)
  try {
    await ask()
    await expect(bar).toHaveAttribute("aria-valuetext", prefillText(first))
    await expect(rate).toHaveCount(0)

    await page.clock.setFixedTime(now + PREFILL_SAMPLE_MS)
    await release()
    await expect(bar).toHaveAttribute("aria-valuenow", String(percentOf(second.processed, second.total)))
    await expect(rate).toHaveText(rateLabel(((second.processed - first.processed) * MS_PER_SECOND) / PREFILL_SAMPLE_MS))
    await expect(bar).toBeInViewport()
    await measured()

    await release()
    await expect(bar).toHaveAttribute("aria-valuetext", prefillText(next))
    await expect(rate).toHaveCount(0)
    await expect(pane.getByTestId("tool-card").last()).toBeVisible()

    await release()
    await expect(pane.getByText(PREFILL_REPLY, { exact: true })).toBeVisible()
    await expect(meter).toHaveCount(0)
  } finally {
    while (remaining > 0) await release()
  }
}

/** Lets the model go on once it holds a request. */
export async function releaseModel(page: Page) {
  const { modelOrigin } = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  await expect.poll(async () => (await (await page.request.post(`${modelOrigin}/release`)).json()).count).toBeGreaterThan(0)
}

/** `status` tells where the request `WAIT_PROMPT` sets off stands, until its reply starts. */
export async function expectWait(status: Locator, ask: () => Promise<void>, seen: (stage: string) => Promise<void>) {
  const page = status.page()
  await ask()
  await expect(status).toHaveText(/Waiting for scripted · \d+s$/i)
  await seen("waiting")
  await releaseModel(page)
  await expect(status).toHaveText(/scripted accepted the request · \d+s$/i)
  await seen("accepted")
  await page.clock.setFixedTime(await page.evaluate((later) => Date.now() + later, SLOW_WAIT_MS))
  await expect(status).toHaveText(/scripted is slow to respond · 1m \d+s$/i)
  await seen("slow")
  await releaseModel(page)
  await expect(page.getByText(WAIT_REPLY, { exact: true }).first()).toBeVisible()
  await expect(status).toHaveCount(0)
}

/** The requests that take long, what the server's status stream says of each, and what ends it. */
export const REQUEST_DELAYS = [
  { prompt: WAIT_PROMPT, kind: "slow", end: async (page: Page) => { await releaseModel(page); await releaseModel(page) } },
  { prompt: OVERLOADED_PROMPT, kind: "retrying", end: (page: Page) => page.getByRole("button", { name: RETRY_NOW_LABEL }).click() },
]

/** The server's status stream says why the request of `session` takes long, which the phone's
 * notification shows, until it `end`s. `watchLinkStatuses` must be watching `page`. */
export async function expectDelayTold(page: Page, session: string, { kind, end }: (typeof REQUEST_DELAYS)[number]) {
  const told = () => page.evaluate((id) => (window.linkStatuses[id] as { request?: { kind: string } } | undefined)?.request?.kind, session)
  await expect.poll(told, { timeout: DELAY_TOLD_MS }).toBe(kind)
  await end(page)
  await expect.poll(told).toBeUndefined()
}

export async function expectStreamingReply(chat: Locator, whileRunning?: () => Promise<void>) {
  const { modelOrigin } = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  let remaining = STREAM_THOUGHT.length + STREAM_PARTS.length - 1
  const release = async () => {
    await chat.page().request.post(`${modelOrigin}/release`)
    remaining--
  }
  const list = chat.getByTestId("message-list")
  const thought = list.getByTestId("thought")
  const reply = list.getByTestId("agent-message").locator(".markdown")
  let reasoning = ""
  let answer = ""
  try {
    for (const part of STREAM_THOUGHT) {
      reasoning += part
      const live = thought.getByRole("group", { name: "Live reasoning" })
      await expect(live).toHaveText(reasoning)
      await expect(live).toBeInViewport()
      await expect(list).toHaveAttribute("aria-busy", "true")
      await expect(reply).toHaveCount(0)
      await whileRunning?.()
      await release()
    }
    for (const [index, part] of STREAM_PARTS.entries()) {
      answer += part
      const live = index < STREAM_PARTS.length - 1
      await expect(reply).toHaveCount(1)
      await expect(reply.locator("p")).toHaveText(answer.split("\n\n"))
      await expect(list).toHaveAttribute("aria-busy", String(live))
      await expect(reply.locator("p").last()).toBeInViewport()
      if (live) {
        await whileRunning?.()
        await release()
      }
    }
    await expect(thought.locator(".thought-body")).toHaveText(reasoning)
  } finally {
    while (remaining > 0) await release()
  }
}

/** The delegation card of a child, found by its id, or by its label where a spec cannot know the id. */
export function delegationCard(page: Page, child: { id: string } | { label: string }): Locator {
  const cards = page.getByTestId("delegation-card")
  if ("id" in child) return cards.and(page.locator(`[data-child="${child.id}"]`))
  return cards.filter({ has: page.locator(".delegation-label").getByText(child.label, { exact: true }) })
}

/** Opens the conversation of the child `card` stands for, wherever the page shows it. */
export async function openConversation(card: Locator): Promise<Locator> {
  const child = await card.getAttribute("data-child")
  await card.getByRole("button", { name: OPEN_CONVERSATION, exact: true }).click()
  const view = card.page().locator(`[data-testid="child-view"][data-child="${child}"]`)
  await expect(view).toBeVisible()
  return view
}

/** What the menu of a child's or a background task's `card` offers to do
 * with it, closing it again; nothing where it has no menu. */
export async function cardMenuItems(card: Locator): Promise<string[]> {
  const menu = card.getByTestId("child-menu")
  if ((await menu.count()) === 0) return []
  await menu.click()
  const items = card.page().getByRole("menu")
  await expect(items).toBeVisible()
  const labels = await items.locator(CARD_ACTIONS).allTextContents()
  await card.page().keyboard.press("Escape")
  await expect(items).toHaveCount(0)
  return labels
}

/** Picks `label` in the menu of `card`. */
export async function chooseCardAction(card: Locator, label: string) {
  await card.getByTestId("child-menu").click()
  await card.page().getByRole("menu").getByRole("menuitem", { name: label, exact: true }).click()
}

/** Stops what `card` stands for from its menu, its stop named `label`, and confirms. */
export async function stopFromCard(card: Locator, label: string) {
  await chooseCardAction(card, label)
  await card.page().getByTestId("confirm-stop-child").click()
}

/** Stops the child shown in `view` from its head's menu, and confirms. */
export async function stopFromView(view: Locator) {
  await view.getByTestId("child-view-menu").click()
  await view.page().getByTestId("stop-child").click()
  await view.page().getByTestId("confirm-stop-child").click()
}

/** Back to the parent alone, from a conversation in any of its places. */
export async function closeConversation(view: Locator) {
  await view.getByTestId("back-to-main").or(view.getByRole("button", { name: CLOSE_CONVERSATION, exact: true })).click()
  await expect(view).toHaveCount(0)
}

/** Back to the conversation alone, from a shell command's view in any of its places. */
export async function closeShellView(view: Locator) {
  await view.getByTestId("back-to-main").or(view.getByRole("button", { name: CLOSE_OUTPUT, exact: true })).click()
  await expect(view).toHaveCount(0)
}

/** Scrolls the timeline toward its start until `row` is drawn: it draws only
 * the rows near its view. The wheel lets go of the end first, as a reader's would. */
export async function revealEarlier(page: Page, row: Locator) {
  const list = page.getByTestId("message-list")
  await list.dispatchEvent("wheel", { deltaY: -1 })
  await expect(async () => {
    if ((await row.count()) === 0)
      await list.evaluate((scroller) => {
        scroller.scrollBy(0, -scroller.clientHeight)
      })
    await expect(row.first()).toBeAttached({ timeout: 1_000 })
  }).toPass()
}

/** The text of each of `rows`, in the order the timeline shows them. Rows sit
 * in the document in the order they were drawn until the list sorts them. */
export function textsInOrder(rows: Locator): Promise<string[]> {
  return rows.evaluateAll((elements) =>
    elements
      .map((element) => ({
        at: Number(element.closest<HTMLElement>("[data-row-index]")?.dataset.rowIndex),
        text: element.textContent ?? ""
      }))
      .sort((one, other) => one.at - other.at)
      .map(({ text }) => text)
  )
}

/** The latest prompt's row menu, scrolling back to it when its turn is long. */
export async function lastTurnMenu(page: Page): Promise<Locator> {
  const prompts = page.getByTestId("user-message")
  await revealEarlier(page, prompts)
  const index = await prompts.evaluateAll((elements) =>
    Math.max(...elements.map((element) => Number(element.closest<HTMLElement>("[data-row-index]")?.dataset.rowIndex)))
  )
  return page.locator(`[data-row-index="${index}"]`).getByTestId("user-message").getByTestId("row-details")
}

/** Opens the latest call that is still closed, scrolling up to it from the end, and returns its card. */
async function openLatestClosedCall(page: Page): Promise<Locator> {
  const closed = page.locator('[data-testid="tool-card"][data-open="false"]')
  await revealEarlier(page, closed)
  const index = await closed.evaluateAll((elements) =>
    Math.max(...elements.map((element) => Number(element.closest<HTMLElement>("[data-row-index]")?.dataset.rowIndex)))
  )
  const card = page.locator(`[data-row-index="${index}"]`).getByTestId("tool-card")
  await card.locator(".tool-toggle").first().click()
  await expect(card).toHaveAttribute("data-open", "true")
  return card
}

/** The output labelled `label` that the latest open call leaving one shows last, scrolled to. */
async function latestOutput(page: Page, label: string): Promise<Locator> {
  const outputs = page.getByRole("group", { name: label, exact: true })
  await revealEarlier(page, outputs)
  const index = await outputs.evaluateAll((elements) =>
    Math.max(...elements.map((element) => Number(element.closest<HTMLElement>("[data-row-index]")?.dataset.rowIndex)))
  )
  const output = page.locator(`[data-row-index="${index}"]`).getByRole("group", { name: label, exact: true }).last()
  await output.scrollIntoViewIfNeeded()
  return output
}

/** The workbook the latest open call that left one shows last, scrolled to. */
export function latestSheet(page: Page): Promise<Locator> {
  return latestOutput(page, SPREADSHEET)
}

/** The drawing the latest open call that read or left one shows last, scrolled to. */
export function latestDrawing(page: Page): Promise<Locator> {
  return latestOutput(page, DRAWING)
}

/** The page the latest closed call rendered, with that call opened and scrolled to: a preview loads only near the view. */
export async function openLatestRenderedPage(page: Page): Promise<Locator> {
  const card = await openLatestClosedCall(page)
  await card.getByRole("group", { name: RENDERED_PAGE, exact: true }).scrollIntoViewIfNeeded()
  return card.getByTestId("html-preview")
}

/** Takes the timeline back to its end if the reader let go of it. */
export async function backToLatest(page: Page) {
  if ((await page.getByTestId("timeline").getAttribute("data-follow")) === "released")
    await page.getByRole("button", { name: jumpToLatest }).click()
}

/** Saves the page, or only `part` of it, as it stands, light then dark, under `folder` of the run's
 * artifacts, the pointer out of the way. */
export async function shoot(page: Page, info: TestInfo, folder: string, name: string, part?: Locator) {
  await page.mouse.move(0, 0)
  for (const scheme of ["light", "dark"] as const) {
    await page.emulateMedia({ colorScheme: scheme })
    await page.evaluate(() => new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))))
    await (part ?? page).screenshot({ path: join(process.env.E2E_ARTIFACTS!, folder, `${info.project.name}-${scheme}-${name}.png`), animations: "disabled" })
  }
  await page.emulateMedia({ colorScheme: "light" })
}
