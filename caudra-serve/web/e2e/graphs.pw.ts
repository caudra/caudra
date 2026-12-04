import { expect, test, type Locator, type Page, type TestInfo } from "@playwright/test"
import { execFile } from "node:child_process"
import { copyFile, mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import {
  ADD_TO_CHAT, EVIDENCE, FOCUS_CANVAS, GRAPH_PANES_LABEL, NO_PROPOSALS, OPS, PANE_NAMES, ROWS_LABEL, SEARCH_LABEL, VALID_AT, VERDICT_NAMES, viewSummary,
} from "../src/graph/graph-words"
import { startSession } from "./actions"
import { recordPrompts } from "./annotate"
import { GRAPH_FILE, GRAPH_PROMPT, GRAPH_REPLY } from "./model"
import { shoot } from "./timeline"

const exec = promisify(execFile)
const SHOTS = "graphs"
const FIXTURE = join(import.meta.dirname, "fixtures", "graphs", GRAPH_FILE)
const ATTACHED_PROMPT = "What does the attached selection say about Ada?"
const ADDED = `Added ${GRAPH_FILE} · 1 record to the chat`
/** The label the working tree gives the object the commit calls Bo. */
const RENAMED = { before: '"label":"Bo"', after: '"label":"Bob"' }
const CLAIM_QUOTE = "Ada is an engineer"
/** The line the engine writes for Ada in the text a selection sends. */
const ADA_LINE = 'object "o_ada" "Ada" types "t:local/Person"'
const NOTE = "Checked with Ada."
const SOURCE_TITLE = "Team page"
const SOURCE_URL = "https://example.com/team"
/** The label the fixture's schema gives `p:local/role`, and Ada's value of it. */
const ROLE_FACT = { label: "role", id: "p:local/role", value: "engineer" }
const VALID_DATE = "2025-03-01"
/** A person an agent proposed, which waits for review. */
const PROPOSED = { id: "o_dee", label: "Dee" }
const PROPOSED_LINE = `{"kind":"object","id":"${PROPOSED.id}","label":"${PROPOSED.label}","types":["t:local/Person"],"status":"proposed","recorded_at":"2025-07-01T00:00:00Z","recorded_by":"agent:caudra"}\n`
/** The most height the folded time controls may take on a phone: one row. */
const FOLDED_TIME_PX = 56
/** More Tab presses than any control in the tab is away from the one before it. */
const MOST_TABS = 25

/** A project holding the fixture graph, committed and then edited, and a session whose agent read
 * its schema. */
async function graphFlow(page: Page, info: TestInfo, name: string) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, `${name}-${info.project.name}-${info.repeatEachIndex}`)
  const git = (...args: string[]) => exec("git", args, { cwd: root, env: runtime.env })
  await mkdir(root)
  await git("init", "-b", "main")
  await git("config", "user.name", "Graph test")
  await git("config", "user.email", "graph@example.invalid")
  await git("config", "commit.gpgsign", "false")
  await copyFile(FIXTURE, join(root, GRAPH_FILE))
  await git("add", GRAPH_FILE)
  await git("commit", "-m", "test: people graph")
  await writeFile(join(root, GRAPH_FILE), (await readFile(FIXTURE, "utf8")).replace(RENAMED.before, RENAMED.after))
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  const prompts = recordPrompts(page)
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, root)
  await page.getByTestId("prompt").fill(GRAPH_PROMPT)
  await page.getByTestId("send").click()
  await expect(page.getByText(GRAPH_REPLY, { exact: true })).toBeVisible()
  await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
  return { errors, prompts, root }
}

/** Presses Tab until `target` has the keyboard, failing when it takes more than `MOST_TABS`. */
async function tabTo(page: Page, target: Locator) {
  for (let presses = 0; presses < MOST_TABS; presses++) {
    await page.keyboard.press("Tab")
    if (await target.evaluate((element) => element === document.activeElement)) return
  }
  throw new Error(`Tab never reached ${target}`)
}

test("a graph the agent read opens from its card, and the keyboard alone searches, focuses, reads the evidence, keeps it across a reload, and adds the selection to chat", async ({ page }, info) => {
  const { errors, prompts } = await graphFlow(page, info, "graph-chat")
  const card = page.getByTestId("tool-card").filter({ visible: true, hasText: `schema ${GRAPH_FILE}` }).last()
  await card.getByRole("button", { name: `Done Graph schema ${GRAPH_FILE}`, exact: true }).click()
  await card.getByRole("link", { name: new RegExp(`${GRAPH_FILE.replace(".", "\\.")}$`) }).click()

  const view = page.getByTestId("graph-view").filter({ visible: true })
  const rows = view.getByRole("listbox", { name: ROWS_LABEL, exact: true })
  await expect(rows.getByRole("option")).toHaveText([/Acme/, /Ada/, /Bob/])
  await shoot(page, info, SHOTS, "table")

  const search = view.getByRole("combobox", { name: SEARCH_LABEL, exact: true })
  await search.focus()
  await page.keyboard.type("ada")
  await expect(view.getByRole("listbox", { name: SEARCH_LABEL, exact: true }).getByRole("option")).toHaveText([/Ada/])
  await page.keyboard.press("Enter")

  const panes = view.getByRole("tablist", { name: GRAPH_PANES_LABEL, exact: true })
  await expect(panes.getByRole("tab", { name: PANE_NAMES.focus, exact: true })).toHaveAttribute("aria-selected", "true")
  const focus = view.getByTestId("graph-focus")
  await expect(focus.getByRole("list", { name: /works at/ })).toContainText("Acme")
  const evidence = view.getByRole("complementary", { name: EVIDENCE, exact: true })
  await expect(evidence).toContainText(CLAIM_QUOTE)
  await expect(evidence).toContainText(NOTE)
  const source = evidence.getByRole("link", { name: SOURCE_TITLE }).first()
  await expect(source).toHaveAttribute("href", SOURCE_URL)
  await expect(source).toHaveAttribute("rel", "noopener noreferrer")
  await expect(view.getByRole("img", { name: FOCUS_CANVAS }).locator("canvas").first()).toBeVisible()
  await shoot(page, info, SHOTS, "focus")

  await page.reload()
  await expect(panes.getByRole("tab", { name: PANE_NAMES.focus, exact: true })).toHaveAttribute("aria-selected", "true")
  await expect(evidence).toContainText(CLAIM_QUOTE)

  await search.focus()
  await tabTo(page, panes.getByRole("tab", { selected: true }))
  await tabTo(page, focus.getByRole("button").first())
  await search.focus()
  await tabTo(page, view.getByRole("button", { name: ADD_TO_CHAT, exact: true }))
  await page.keyboard.press("Enter")
  const dialog = page.getByTestId("graph-send")
  const sent = dialog.getByTestId("graph-send-text")
  await expect(sent).toContainText(ADA_LINE)
  await shoot(page, info, SHOTS, "send")
  const shown = await sent.textContent()
  await tabTo(page, dialog.getByRole("button", { name: ADD_TO_CHAT, exact: true }))
  await page.keyboard.press("Enter")
  await expect(dialog).toHaveCount(0)

  await page.getByText(ADDED).last().locator("xpath=ancestor::li").getByRole("button", { name: "Open chat", exact: true }).click()
  await expect(page.getByTestId("attachment-chip").filter({ visible: true })).toHaveCount(1)
  const input = page.getByTestId("prompt")
  await input.fill(ATTACHED_PROMPT)
  await input.press("Enter")
  const prompt = () => prompts.find((blocks) => blocks.some((block) => block.text === ATTACHED_PROMPT))
  await expect.poll(prompt).toBeTruthy()
  const [resource] = prompt()!.filter((block) => block.type === "resource")
  expect(resource?.resource?.uri).toMatch(/^cgraph:.*people\.cgraph\?sha256=[0-9a-f]{64}$/)
  expect(shown, "the dialog shows the heading and the text the model reads").toBe(`--- ${resource!.resource!.uri} ---\n${resource!.resource!.text}`)
  expect(errors).toEqual([])
})

test("the changes pane lists what the working tree changed since the last commit, field by field", async ({ page }, info) => {
  const { errors } = await graphFlow(page, info, "graph-changes")
  await page.goto(`${new URL(page.url()).pathname}?file=${GRAPH_FILE}`)
  const view = page.getByTestId("graph-view").filter({ visible: true })
  await view.getByRole("tablist", { name: GRAPH_PANES_LABEL, exact: true }).getByRole("tab", { name: PANE_NAMES.changes, exact: true }).click()
  const change = view.getByTestId("graph-changes").getByRole("article", { name: `${OPS.changed} object o_bo` })
  await expect(change).toContainText("Bo → Bob")
  await expect(change.getByRole("definition")).toHaveText("Bo → Bob")
  await shoot(page, info, SHOTS, "changes")
  expect(errors).toEqual([])
})

test("facts name a prop by the label the schema gives it", async ({ page }, info) => {
  const { errors } = await graphFlow(page, info, "graph-props")
  await page.goto(`${new URL(page.url()).pathname}?file=${GRAPH_FILE}`)
  const view = page.getByTestId("graph-view").filter({ visible: true })
  const ada = view.getByRole("listbox", { name: ROWS_LABEL, exact: true }).getByRole("option", { name: /Ada/ })
  await expect(ada).toContainText(`${ROLE_FACT.label}: ${ROLE_FACT.value}`)
  await ada.click()
  const evidence = view.getByRole("complementary", { name: EVIDENCE, exact: true })
  await expect(evidence.getByRole("term").filter({ hasText: ROLE_FACT.label })).toHaveText(ROLE_FACT.label)
  await expect(evidence).not.toContainText(ROLE_FACT.id)
  expect(errors).toEqual([])
})

test("a phone folds the time controls behind one button that names the view, and the address keeps the view", async ({ page }, info) => {
  const { errors } = await graphFlow(page, info, "graph-time")
  await page.goto(`${new URL(page.url()).pathname}?file=${GRAPH_FILE}`)
  const view = page.getByTestId("graph-view").filter({ visible: true })
  await expect(view.getByRole("listbox", { name: ROWS_LABEL, exact: true }).getByRole("option")).toHaveText([/Acme/, /Ada/, /Bob/])

  const time = view.getByTestId("graph-time")
  const toggle = time.getByRole("button", { name: viewSummary({}), exact: true })
  const valid = time.getByLabel(VALID_AT, { exact: true })
  const phone = info.project.name === "phone"
  if (phone) {
    await expect(toggle).toHaveAttribute("aria-expanded", "false")
    await expect(valid).toBeHidden()
    expect((await time.boundingBox())!.height).toBeLessThanOrEqual(FOLDED_TIME_PX)
    await shoot(page, info, SHOTS, "time-folded")
    await toggle.focus()
    await page.keyboard.press("Enter")
    await expect(toggle).toHaveAttribute("aria-expanded", "true")
  } else {
    await expect(toggle).toBeHidden()
  }
  await expect(valid).toBeVisible()
  await valid.fill(VALID_DATE)
  const summary = time.getByRole("button", { name: viewSummary({ valid: VALID_DATE }), exact: true })
  await expect.poll(() => new URL(page.url()).searchParams.get("graph")).toContain(VALID_DATE)
  await shoot(page, info, SHOTS, "time")
  if (phone) {
    await valid.focus()
    await page.keyboard.press("Escape")
    await expect(summary).toBeFocused()
    await expect(valid).toBeHidden()
  }

  await page.reload()
  await expect(valid).toHaveValue(VALID_DATE)
  if (phone) await expect(summary).toBeVisible()
  expect(errors).toEqual([])
})

test("the review pane accepts a proposed record only when asked, and writes the review to the working tree's file", async ({ page }, info) => {
  const { errors, root } = await graphFlow(page, info, "graph-review")
  const file = join(root, GRAPH_FILE)
  await writeFile(file, `${await readFile(file, "utf8")}${PROPOSED_LINE}`)
  await page.goto(`${new URL(page.url()).pathname}?file=${GRAPH_FILE}`)
  const view = page.getByTestId("graph-view").filter({ visible: true })
  await view.getByRole("tablist", { name: GRAPH_PANES_LABEL, exact: true }).getByRole("tab", { name: PANE_NAMES.review, exact: true }).click()
  const review = view.getByTestId("graph-review")
  const entry = review.getByRole("article", { name: `object ${PROPOSED.id}` })
  await expect(entry).toContainText(PROPOSED.label)
  await shoot(page, info, SHOTS, "review")
  expect(await readFile(file, "utf8")).not.toContain('"kind":"review"')

  await entry.getByRole("button", { name: VERDICT_NAMES.accept, exact: true }).click()
  await expect(review).toContainText(NO_PROPOSALS)
  const reviews = (await readFile(file, "utf8")).split("\n").filter((line) => line.includes('"kind":"review"'))
  expect(reviews).toHaveLength(1)
  expect(JSON.parse(reviews[0]!)).toMatchObject({ target: PROPOSED.id, status: "accepted", recorded_by: "user" })
  expect(errors).toEqual([])
})
