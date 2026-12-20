import { test, expect, type Page, type TestInfo } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { BTW_ANSWER, BTW_QUESTION, BTW_REFINE_ANSWER, PLAN_READY_DONE, PLAN_READY_PROMPT, PLAN_READY_REPLY, PLAN_READY_STEPS } from "./model"
import { PLAN_MODE, switchMode } from "./settings"
import { choosePlace, sessionAfter, startSession } from "./actions"
import { SESSION_OPTIONS } from "../src/composer/pickers"
import { PLAN_READY_TEXTS } from "../client/src/acp/controls"
import { RESULT_ACTIONS, SUMMARY_ACTIONS } from "../client/src/btw/words"

/** What the session tells the model on a run in Plan. */
const PLAN_REMINDER = "Plan mode ACTIVE"
const BUILD_MODE = "Build"
const PROJECT_CONFIG_VERSION = 9
const exec = promisify(execFile)

interface Runtime {
  binary: string
  project: string
  env: Record<string, string>
}

interface ModelRequest {
  turn: { text?: string }
  userMessages: { content?: unknown }[]
}

const routed = (page: Page) => new URL(page.url()).pathname.split("/").at(-1)!
const chatOf = (page: Page, session: string) => page.locator(`[data-testid="chat"][data-session-id="${session}"]`)
const rowOf = (page: Page, session: string) => page.locator(`[data-testid="session-row"][data-session-id="${session}"]`)

async function modelRequests(start: number): Promise<ModelRequest[]> {
  const log = await readFile(join(process.env.E2E_ARTIFACTS!, "model.jsonl"), "utf8").catch(() => "")
  return log.slice(start).split("\n").filter(Boolean).map((line) => JSON.parse(line))
}

async function modelLogLength(): Promise<number> {
  return (await readFile(join(process.env.E2E_ARTIFACTS!, "model.jsonl"), "utf8").catch(() => "")).length
}

const textOf = (message: { content?: unknown }) => (typeof message.content === "string" ? message.content : JSON.stringify(message.content ?? ""))

/** The user messages of `request` from the last one that says `text` on, empty when none does. */
function from(request: ModelRequest, text: string): string[] {
  const texts = request.userMessages.map(textOf)
  const index = texts.findLastIndex((message) => message.includes(text))
  return index < 0 ? [] : texts.slice(index)
}

/** Logs in, opens a session on a git project of its own, and has it write a plan in Plan.
 * Answers the session's ID once its turn ended and the plan waits. */
async function finishPlan(page: Page, info: TestInfo, name: string): Promise<string> {
  const runtime: Runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const project = join(runtime.project, `${name}-${info.project.name}`)
  await mkdir(project, { recursive: true })
  await writeFile(join(project, "fixture.txt"), "Plan ready fixture.\n")
  await exec("git", ["init", "-b", `${name}-test`], { cwd: project, env: runtime.env })
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, project)
  const session = routed(page)
  await switchMode(page, PLAN_MODE)
  const input = chatOf(page, session).getByTestId("prompt")
  await input.fill(PLAN_READY_PROMPT)
  await input.press("Enter")
  await expect(chatOf(page, session).getByText(PLAN_READY_REPLY, { exact: true })).toBeVisible()
  await expect(chatOf(page, session)).toHaveAttribute("data-busy", "false")
  return session
}

/** On a desktop, where the sidebar shows, checks the session's row carries `attention`. */
async function expectAttention(page: Page, info: TestInfo, session: string, attention: string | null) {
  if (info.project.name === "phone") return
  const row = rowOf(page, session)
  if (attention === null) {
    await expect(row).not.toHaveAttribute("data-attention", "plan")
    return
  }
  await expect(row).toHaveAttribute("data-attention", attention)
  await expect(row.getByTestId("attention-pill")).toHaveText(PLAN_MODE)
}

test("a finished plan waits under Needs you, and Implement plan runs it in Build in the same session", async ({ page }, info) => {
  test.setTimeout(120_000)
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  const session = await finishPlan(page, info, "plan-ready-here")
  const card = chatOf(page, session).getByTestId("plan-ready")
  await expect(card).toContainText(PLAN_READY_TEXTS.title)
  await card.getByText(PLAN_READY_TEXTS.title, { exact: true }).click()
  await expect(card.getByTestId("plan-implement")).toBeHidden()
  await card.getByTestId("plan-fold").press("Space")
  await expect(card.getByTestId("plan-implement")).toBeVisible()
  await expectAttention(page, info, session, "plan")
  const plan = chatOf(page, session).locator('.tool-output[data-card-kind="Markdown"]', { hasText: PLAN_READY_STEPS })
  expect(await plan.evaluate((output) => getComputedStyle(output).fontSize === getComputedStyle(output.parentElement!).fontSize)).toBe(true)

  await card.getByTestId("plan-ask").click()
  const panel = page.getByTestId("btw-panel")
  const refine = panel.getByRole("button", { name: SUMMARY_ACTIONS.plan, exact: true })
  await expect(refine).toBeDisabled()
  await panel.getByTestId("btw-input").fill(BTW_QUESTION)
  await panel.getByTestId("btw-input").press("Enter")
  await expect(panel.getByText(BTW_ANSWER, { exact: true })).toBeVisible()
  await refine.click()
  await expect(panel.getByText(BTW_REFINE_ANSWER, { exact: true })).toBeVisible()
  await panel.getByRole("button", { name: RESULT_ACTIONS.plan, exact: true }).click()
  await expect(panel).toHaveCount(0)
  const input = chatOf(page, session).getByTestId("prompt")
  await expect(input).toHaveValue(BTW_REFINE_ANSWER)
  await expect(card).toBeVisible()
  await expectAttention(page, info, session, "plan")
  await input.fill("")

  await card.getByRole("button", { name: PLAN_READY_TEXTS.fold }).click()
  await expect(card.getByTestId("plan-implement")).toBeHidden()
  await card.getByRole("button", { name: PLAN_READY_TEXTS.unfold }).click()

  const start = await modelLogLength()
  await card.getByTestId("plan-implement").click()
  await expect(chatOf(page, session).getByText(PLAN_READY_DONE, { exact: true })).toBeVisible()
  await expect(card).toHaveCount(0)
  await expectAttention(page, info, session, null)
  const implemented = (await modelRequests(start)).filter((request) => request.turn.text === PLAN_READY_DONE)
  const opened = implemented.map((request) => from(request, PLAN_READY_STEPS))
  expect(opened.map((messages) => [messages.length > 0, messages.some((message) => message.includes(PLAN_REMINDER))])).toEqual([[true, false]])
  expect(errors).toEqual([])
})

test("a project whose default mode is Plan starts its sessions in Plan unless the starter picks Build", async ({ page }, info) => {
  const runtime: Runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const project = join(runtime.project, `default-plan-${info.project.name}`)
  await mkdir(join(project, ".caudra"), { recursive: true })
  await writeFile(join(project, ".caudra", "caudra.toml"), `version = ${PROJECT_CONFIG_VERSION}\n[ui]\ndefault_mode = "plan"\n`)
  const sessionMode = page.getByRole("group", { name: SESSION_OPTIONS, exact: true }).getByRole("combobox", { name: "Mode", exact: true })

  for (const mode of [PLAN_MODE, BUILD_MODE]) {
    await page.goto("/")
    await page.evaluate(() => {
      localStorage.clear()
      sessionStorage.clear()
    })
    const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
    await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
    const before = new URL(page.url()).pathname
    const flow = await choosePlace(page, project)
    const chip = flow.getByTestId("starter-mode")
    await expect(chip).toHaveText(PLAN_MODE)
    if (mode !== PLAN_MODE) {
      await chip.click()
      await page.getByRole("option", { name: new RegExp(`^${mode}`) }).click()
      await expect(chip).toHaveText(mode)
    }
    await flow.getByTestId("new-session").click()
    await sessionAfter(page, before)
    await expect(sessionMode).toHaveText(mode)
  }
})

test("Refine plan hides the card until the page loads again, and Clear context and implement opens the fresh session", async ({ page }, info) => {
  test.setTimeout(120_000)
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  const session = await finishPlan(page, info, "plan-ready-fresh")
  const card = chatOf(page, session).getByTestId("plan-ready")
  await card.getByTestId("plan-refine").click()
  await expect(card).toHaveCount(0)
  if (info.project.name !== "phone") await expect(chatOf(page, session).getByTestId("prompt")).toBeFocused()
  await expectAttention(page, info, session, "plan")

  await page.reload()
  await card.getByTestId("plan-clear-implement").click()
  await expect.poll(() => routed(page)).not.toBe(session)
  const fresh = routed(page)
  await expect(chatOf(page, fresh).getByText(PLAN_READY_DONE, { exact: true })).toBeVisible()
  await expectAttention(page, info, session, null)
  expect(errors).toEqual([])
})
