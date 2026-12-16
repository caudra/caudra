import { expect, test, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { promisify } from "node:util"

import { COMPACT_PROMPT } from "../client/src/acp/controls"
import { CONVERSATION_TURNS } from "../client/src/chat/navigation"
import type { ActionLogView } from "../client/src/lib/action-log"
import { loggedEffects, startSession } from "./actions"
import { AFTER_COMPACT_PROMPT, AFTER_COMPACT_REPLY } from "./model"
import { textsInOrder } from "./timeline"

const exec = promisify(execFile)
const BEFORE = Array.from({ length: 40 }, (_, i) => `Before compaction ${i + 1}.`)
// Otherwise /compact preserves 39 short turns verbatim and the seam follows prompt 1.
// Make the last turn alone exceed the 15k-token preserved-tail budget.
const LAST_BEFORE = `${BEFORE.at(-1)}\n\n${"word ".repeat(16_000)}`.trimEnd()
const AFTER = [...Array.from({ length: 39 }, (_, i) => `After compaction ${i + 1}.`), AFTER_COMPACT_PROMPT]
const COMPACTED = "Context compacted"
const READ_PAGE = "ReadSessionPage"

/** Wait for the answer to this prompt, not the identical text of an earlier reply. */
async function populate(page: Page) {
  const input = page.getByTestId("prompt")
  let seq = 0
  for (const prompt of [...BEFORE, COMPACT_PROMPT, ...AFTER]) {
    await input.fill(prompt === BEFORE.at(-1) ? LAST_BEFORE : prompt)
    if (prompt === COMPACT_PROMPT) await input.press("Escape")
    await input.press("Enter")
    const answer = await page.waitForFunction((since) => {
      const log = (window as unknown as { __caudraActions: ActionLogView }).__caudraActions
      return log.since(since).find(({ msg }) => msg.type === "PromptAnswered" || msg.type === "PromptFailed")
    }, seq)
    const entry = await answer.jsonValue()
    expect(entry?.msg.type, prompt).toBe("PromptAnswered")
    seq = entry!.seq
    if (prompt === COMPACT_PROMPT) await expect(page.getByRole("status").filter({ hasText: COMPACTED })).toBeVisible()
  }
  await expect(page.getByText(AFTER_COMPACT_REPLY, { exact: true })).toBeVisible()
}

/** Recenter as the virtual list measures the long prompt above the divider. */
async function scrollBack(list: Locator, row: Locator) {
  await list.dispatchEvent("wheel", { deltaY: -1 })
  await expect(async () => {
    if (await row.count()) {
      await row.evaluate((element) => element.scrollIntoView({ block: "center" }), undefined, { timeout: 500 })
      await expect(row).toBeInViewport({ timeout: 500 })
    } else {
      await list.evaluate((scroller) => scroller.scrollBy(0, -scroller.clientHeight))
      await expect(row).toBeInViewport({ timeout: 100 })
    }
  }).toPass({ intervals: [50], timeout: 30_000 })
}

test("opens on the tail and pages back through compaction to the first prompt exactly once", async ({ page }) => {
  test.setTimeout(180_000)
  const { binary, env, project } = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await exec(binary, ["serve"], { env, cwd: project })
  await page.addInitScript(() => localStorage.setItem("caudra-action-log", "1"))
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, project)
  await populate(page)
  await page.reload()

  const list = page.getByTestId("message-list")
  const first = list.getByText(BEFORE[0], { exact: true })
  // Unlike the virtualized timeline, the turn rail names every loaded prompt, even on a phone.
  const turns = page.locator(`nav[aria-label="${CONVERSATION_TURNS}"] button`)
  const titles = () => turns.evaluateAll((buttons) => buttons.map((button) => button.getAttribute("title")?.split("\n")[0]))
  await expect(list.getByText(AFTER_COMPACT_REPLY, { exact: true })).toBeInViewport()
  await expect(first).toHaveCount(0)
  await expect(list.getByText(AFTER[0], { exact: true })).toHaveCount(0)
  const tail = await titles()
  expect(tail.length).toBeGreaterThan(0)
  expect(tail.length).toBeLessThan(AFTER.length)
  expect(tail).toEqual(AFTER.slice(-tail.length))
  expect(await loggedEffects(page, READ_PAGE)).toHaveLength(0)

  const seam = list.getByTestId("compaction")
  await scrollBack(list, seam)
  await expect(seam).toHaveText(COMPACTED)
  const adjacent = list.getByTestId("user-message").filter({ hasText: BEFORE.at(-1)! }).or(seam).or(list.getByText(AFTER[0], { exact: true }))
  await expect.poll(() => textsInOrder(adjacent)).toEqual([expect.stringContaining(BEFORE.at(-1)!), COMPACTED, AFTER[0]])

  await expect(async () => {
    await list.evaluate((scroller) => scroller.scrollTo(0, 0))
    await expect(first).toBeInViewport({ timeout: 500 })
  }).toPass({ timeout: 15_000 })
  await expect.poll(titles).toEqual([...BEFORE, ...AFTER])
  await expect(page.getByTestId("load-earlier")).toHaveCount(0)
  // The tail includes the last partial page and one full page, leaving [0, 100).
  expect(await loggedEffects(page, READ_PAGE)).toHaveLength(2)
})
