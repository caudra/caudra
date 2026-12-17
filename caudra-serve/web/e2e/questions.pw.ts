import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"
import { expect, test, type Page } from "@playwright/test"

import {
  ASK_LONG,
  ASK_REGION,
  ASK_RELEASE,
  ASK_SECRET,
  WEB_ASK_ABOUT_PROMPT,
  WEB_ASK_LATER_PROMPT,
  WEB_ASK_LONG_PROMPT,
  WEB_ASK_MANY_PROMPT,
  WEB_ASK_NOTE_PROMPT,
  WEB_ASK_REPLY,
  WEB_ASK_SIDE_ANSWER,
  WEB_ASK_SIDE_QUESTION,
  WEB_SECRET_PROMPT,
  WEB_SECRET_REPLY,
} from "./model"
import { answeredCountText, DEFERRED_QUESTION, FOLD_ASK, MORE_ASK_ACTIONS, nextUnansweredText, SAVE, UNFOLD_ASK } from "../client/src/chat/ask-words"
import { filledAnswers, RESULT_ACTIONS, SUMMARY_ACTIONS } from "../client/src/btw/words"
import { ATTENTION_LABELS } from "../client/src/sessions/organization"
import { startSession } from "./actions"

const exec = promisify(execFile)
const NOTE = "Deploy to the canary hosts first."
const [EU, US] = ASK_REGION.options.map((option) => option.label)
const [ASK_LONG_FIRST_LINE] = ASK_LONG.question.split("\n")

interface ModelRequest {
  turn: { text?: string }
  userMessages: unknown[]
  toolResults?: string[]
}

/** Each request the scripted model was sent about `prompt`, oldest first. */
async function requestsAbout(prompt: string): Promise<ModelRequest[]> {
  return (await readFile(join(process.env.E2E_ARTIFACTS!, "model.jsonl"), "utf8"))
    .split("\n")
    .filter(Boolean)
    .map((line) => JSON.parse(line) as ModelRequest)
    .filter((request) => JSON.stringify(request.userMessages).includes(prompt))
}

/** Signs in, starts a session from the browser, and sends `prompt`. */
async function ask(page: Page, prompt: string, header = ASK_REGION.question) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, runtime.project)
  await page.getByTestId("prompt").fill(prompt)
  await page.getByTestId("send").click()
  const seat = page.getByTestId("attention-seat")
  await expect(seat.getByText(header)).toBeVisible()
  return seat.locator("[data-shown=true]")
}

test("a note written on a browser session's question reaches the agent with the answer", async ({ page }) => {
  const shown = await ask(page, WEB_ASK_NOTE_PROMPT)

  await shown.getByRole("radio").first().check()
  await shown.getByTestId("ask-note-toggle").click()
  await shown.getByTestId("ask-note").fill(NOTE)
  await shown.getByRole("button", { name: "Answer", exact: true }).click()

  await expect(page.getByText(WEB_ASK_REPLY, { exact: true })).toBeVisible()
  const told = (await requestsAbout(WEB_ASK_NOTE_PROMPT)).flatMap((request) => request.toolResults ?? [])
  expect(told.some((result) => result.includes(NOTE) && result.includes(`${ASK_REGION.header}: ${EU}`))).toBe(true)
})

test("a collapsed question leaves its line in view and keeps its pick until expanded", async ({ page }) => {
  const shown = await ask(page, WEB_ASK_NOTE_PROMPT)
  const seat = page.getByTestId("attention-seat")
  await shown.getByRole("radio").first().check()

  await seat.getByRole("button", { name: FOLD_ASK }).click()
  await expect(shown).toBeHidden()
  await expect(seat.locator(".attention-summary")).toHaveText(ASK_REGION.question)
  await seat.getByRole("button", { name: UNFOLD_ASK }).click()

  await expect(shown.getByRole("radio").first()).toBeChecked()
  await shown.getByRole("button", { name: "Answer", exact: true }).click()
  await expect(page.getByText(WEB_ASK_REPLY, { exact: true })).toBeVisible()
})

test("a long question scrolls inside its card and keeps the answer buttons in view", async ({ page }) => {
  const shown = await ask(page, WEB_ASK_LONG_PROMPT, ASK_LONG_FIRST_LINE)
  const card = shown.getByTestId("question-card")
  const answer = shown.getByRole("button", { name: "Answer", exact: true })

  await expect(answer).toBeInViewport({ ratio: 1 })
  const content = card.locator("[data-slot=card-content]")
  expect(await content.evaluate((element) => element.scrollHeight > element.clientHeight)).toBe(true)
  const header = card.locator("[data-slot=card-header]")
  expect(await header.evaluate((element) => element.scrollHeight <= element.clientHeight)).toBe(true)
  const [cardBox, answerBox] = [await card.boundingBox(), await answer.boundingBox()]
  expect(answerBox!.y + answerBox!.height).toBeLessThanOrEqual(cardBox!.y + cardBox!.height)

  await shown.getByRole("radio").first().check()
  await answer.click()
  await expect(page.getByText(WEB_ASK_REPLY, { exact: true })).toBeVisible()
})

test("a form of several questions counts the answered ones, goes to the next, and the timeline shows each question with its answer", async ({ page }) => {
  const shown = await ask(page, WEB_ASK_MANY_PROMPT)
  const progress = shown.getByTestId("ask-progress")
  const [region, release] = [shown.locator("fieldset").nth(0), shown.locator("fieldset").nth(1)]

  await expect(progress).toHaveText(answeredCountText(0, 2))
  await region.getByRole("radio").first().check()
  await expect(progress).toHaveText(answeredCountText(1, 2))
  await shown.getByRole("button", { name: nextUnansweredText(1), exact: true }).click()
  await expect(release.getByRole("radio").first()).toBeFocused()
  await release.getByRole("radio").first().check()
  await expect(progress).toHaveText(answeredCountText(2, 2))
  await shown.getByRole("button", { name: "Answer", exact: true }).click()

  await expect(page.getByText(WEB_ASK_REPLY, { exact: true })).toBeVisible()
  const answered = page.getByTestId("answered-question")
  await expect(answered).toHaveCount(2)
  await expect(answered.nth(0)).toContainText(ASK_REGION.question)
  const [picked, passed] = ASK_REGION.options.map((option) => `${option.label}${option.description}`)
  await expect(answered.nth(0).locator('[data-picked="true"]')).toHaveText([picked])
  await expect(answered.nth(0).locator('[data-picked="false"]')).toHaveText([passed])
  await expect(answered.nth(1)).toContainText(ASK_RELEASE.question)
  await expect(answered.nth(1).locator('[data-picked="true"]')).toHaveText([ASK_RELEASE.options[0].label])
  await expect(page.getByTestId("inline-ask")).toHaveCount(0)
})

test("Later lets a browser session's agent carry on, and the question put off is answered after", async ({ page }) => {
  const shown = await ask(page, WEB_ASK_LATER_PROMPT)

  await shown.getByRole("button", { name: MORE_ASK_ACTIONS, exact: true }).click()
  await page.getByRole("menu").getByTestId("ask-later").click()
  await expect(page.getByText(WEB_ASK_REPLY, { exact: true })).toBeVisible()
  await expect(page.getByTestId("attention-seat").getByText(DEFERRED_QUESTION, { exact: true })).toBeVisible()
  await shown.getByRole("radio").nth(1).check()
  await shown.getByRole("button", { name: "Answer", exact: true }).click()

  await expect(page.getByTestId("attention-seat")).toHaveCount(0)
  const answered = `${ASK_REGION.question}: ${US}`
  await expect.poll(async () => (await requestsAbout(WEB_ASK_LATER_PROMPT)).some((request) => JSON.stringify(request.userMessages).includes(answered))).toBe(true)
})

test("a session asking for a secret waits under Needs you with a key until the secret is saved", async ({ page }, info) => {
  const shown = await ask(page, WEB_SECRET_PROMPT, ASK_SECRET.label)
  const session = new URL(page.url()).pathname.split("/").at(-1)!
  const row = page.locator(`[data-section="needs"] [data-testid="session-row"][data-session-id="${session}"]`)

  if (info.project.name !== "phone") {
    await expect(row).toHaveAttribute("data-attention", "secret")
    await expect(row.getByTestId("attention-pill")).toHaveText(ATTENTION_LABELS.secret)
    await expect(row.locator("svg.lucide-key-round")).toBeVisible()
  }
  await shown.getByLabel(ASK_SECRET.label).fill("canary-token")
  await shown.getByRole("button", { name: SAVE, exact: true }).click()

  await expect(page.getByText(WEB_SECRET_REPLY, { exact: true })).toBeVisible()
  await expect(row).toHaveCount(0)
})

test("F2 and Ask about this open a side question that reads the browser session's question form and suggests an answer to it", async ({ page }, info) => {
  const shown = await ask(page, WEB_ASK_ABOUT_PROMPT)
  const panel = page.getByTestId("btw-panel")

  const about = shown.getByTestId("ask-about")
  await expect(about).toBeVisible()
  if (info.project.name === "phone") await about.click()
  else await page.keyboard.press("F2")
  await expect(panel).toBeVisible()
  await panel.getByTestId("btw-input").fill(WEB_ASK_SIDE_QUESTION)
  await panel.getByTestId("btw-input").press("Enter")
  const exchange = panel.getByTestId("btw-exchange").last()
  await expect(panel.getByText(WEB_ASK_SIDE_ANSWER, { exact: true })).toBeVisible()
  await expect(exchange.getByTestId("btw-clarifying")).toBeVisible()

  const side = await requestsAbout(WEB_ASK_SIDE_QUESTION)
  expect(side.some((request) => JSON.stringify(request.userMessages).includes(ASK_REGION.question))).toBe(true)
  await panel.getByRole("button", { name: SUMMARY_ACTIONS.question, exact: true }).click()
  await panel.getByRole("button", { name: RESULT_ACTIONS.question, exact: true }).click()
  await expect(panel).toHaveCount(0)
  await expect(page.getByText(filledAnswers(1), { exact: true })).toBeVisible()
  if (info.project.name === "phone") await expect(about).toBeFocused()
  await expect(shown.getByRole("radio").nth(1)).toBeChecked()
  await shown.getByRole("button", { name: "Answer", exact: true }).click()
  await expect(page.getByText(WEB_ASK_REPLY, { exact: true })).toBeVisible()
  const told = (await requestsAbout(WEB_ASK_ABOUT_PROMPT)).flatMap((request) => request.toolResults ?? [])
  expect(told.some((result) => result.includes(`${ASK_REGION.header}: ${US}`))).toBe(true)
})
