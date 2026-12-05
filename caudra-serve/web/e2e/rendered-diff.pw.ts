import { expect, test, type Locator, type Page } from "@playwright/test"

import { openWorktree } from "./worktree-files"

const MARKDOWN = "notes.md"
const HTML = "page.html"
const ADDED = "added.md"
const DIFF_VIEW_KEY = "caudra-diff-view"
const NO_FILE = "No file on this side."
const BEFORE = /^Before · /
const AFTER = /^After · /

/** The side of the rendered diff `label` names; on a phone, picked first, since one shows at a time. */
async function side(page: Page, phone: boolean, label: RegExp): Promise<Locator> {
  const rendered = page.getByTestId("rendered-diff").filter({ visible: true })
  if (phone) await rendered.getByRole("radiogroup", { name: "Side shown", exact: true }).getByRole("radio", { name: label === BEFORE ? "Before" : "After", exact: true }).click()
  return rendered.getByRole("region", { name: label })
}

test("a Markdown or HTML diff shows each side rendered, and remembers the choice", async ({ page }, info) => {
  test.setTimeout(120_000)
  const phone = info.project.name === "phone"
  const { session } = await openWorktree(page, info, "rendered-diff", {
    [MARKDOWN]: "# After title\n\nThe new paragraph.\n",
    [HTML]: '<!doctype html><meta charset="utf-8"><h1 id="title">After page</h1>\n',
    [ADDED]: "# Added notes\n",
  }, {
    [MARKDOWN]: "# Before title\n\nThe old paragraph.\n",
    [HTML]: '<!doctype html><meta charset="utf-8"><h1 id="title">Before page</h1>\n',
  })
  const views = () => page.getByRole("radiogroup", { name: "Diff view", exact: true }).filter({ visible: true })

  await page.goto(`${session}?diff=${MARKDOWN}`)
  await expect(page.getByRole("region", { name: `Diff for ${MARKDOWN}`, exact: true }).filter({ visible: true })).toBeVisible()
  await expect(views().getByRole("radio", { name: "Text", exact: true })).toHaveAttribute("aria-checked", "true")
  await views().getByRole("radio", { name: "Rendered", exact: true }).click()
  expect(await page.evaluate((key) => localStorage.getItem(key), DIFF_VIEW_KEY)).toBe("rendered")
  await expect((await side(page, phone, BEFORE)).getByRole("heading", { name: "Before title", exact: true })).toBeVisible()
  await expect((await side(page, phone, AFTER)).getByRole("heading", { name: "After title", exact: true })).toBeVisible()

  await page.reload()
  await expect(views().getByRole("radio", { name: "Rendered", exact: true })).toHaveAttribute("aria-checked", "true")
  await expect((await side(page, phone, AFTER)).getByRole("heading", { name: "After title", exact: true })).toBeVisible()

  await page.goto(`${session}?diff=${HTML}`)
  const before = await side(page, phone, BEFORE)
  await expect(before.getByTestId("page-preview").locator("iframe").contentFrame().locator("#title")).toHaveText("Before page")
  const after = await side(page, phone, AFTER)
  await expect(after.getByTestId("page-preview").locator("iframe").contentFrame().locator("#title")).toHaveText("After page")

  await page.goto(`${session}?diff=${ADDED}`)
  await expect((await side(page, phone, BEFORE)).getByText(NO_FILE, { exact: true })).toBeVisible()
  await expect((await side(page, phone, AFTER)).getByRole("heading", { name: "Added notes", exact: true })).toBeVisible()

  await views().getByRole("radio", { name: "Text", exact: true }).click()
  await expect(page.getByTestId("rendered-diff")).toHaveCount(0)
  expect(await page.evaluate((key) => localStorage.getItem(key), DIFF_VIEW_KEY)).toBe("text")
})
