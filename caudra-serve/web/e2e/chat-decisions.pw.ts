import { expect, test } from "@playwright/test"
import { execFile } from "node:child_process"
import { appendFile, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { startSession } from "./actions"
import { DECISION_PROMPT, DECISION_REPLY } from "./model"
import { captureSessionSocket, closeSession } from "./session-socket"

test("decisions stay on the folded call and its prompt across a reload", async ({ page }, info) => {
  const { binary, env, project, modelOrigin } = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const cli = (...args: string[]) => promisify(execFile)(binary, args, { cwd: project, env })
  const configDir = join(env.XDG_CONFIG_HOME, env.CAUDRA_NAMESPACE)
  const config = join(configDir, "caudra.toml")
  const providers = join(configDir, "providers.toml")
  const original = await readFile(config)
  const originalProviders = await readFile(providers)
  try {
    await appendFile(providers, `\n[decisions.fixture]\nprotocol = "openai"\nbase_url = "${modelOrigin}/v1"\n`)
    await appendFile(config, '\n[decisions.features]\ncontent_screening = "shadow"\nskill_suggestions = "shadow"\ncode_suggestions = "off"\nquestion_tool_nudge = "off"\ntodo_nudge = "off"\nmemory_recall = "off"\n')
    await cli("decisions", "use", "fixture")
    const { stdout } = await cli("serve")
    await captureSessionSocket(page)
    await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
    const path = await startSession(page, project, DECISION_PROMPT)
    const sessionId = path.split("/").at(-1)!
    const reply = page.getByTestId("agent-message").filter({ hasText: DECISION_REPLY, visible: true })
    const card = page.getByTestId("tool-card").filter({ visible: true })
    const toolChip = card.locator(".tool-header").getByRole("button", { name: "1 decision: would flag", exact: true })
    const promptChip = page.getByTestId("user-message").filter({ hasText: DECISION_PROMPT, visible: true }).getByRole("button", { name: "1 decision: would decide", exact: true })
    await expect(reply).toBeVisible()
    await expect(promptChip).toBeVisible()
    if (await card.getAttribute("data-open") === "true") await card.locator(".tool-toggle").first().click()
    await expect(card).toHaveAttribute("data-open", "false")
    const phone = info.project.name === "phone"
    await expect(toolChip.locator('[data-tone="shadow"]')).toContainText(phone ? "1 decision" : "would flag")
    await toolChip.click()
    const details = page.getByRole("dialog", { name: "Decisions" })
    await expect(details).toHaveAttribute("data-slot", phone ? "sheet-content" : "popover-content")
    if (phone) await expect(details).toHaveAttribute("data-side", "bottom")
    const verdict = details.getByRole("list", { name: "Decision details" })
    await expect(verdict).toContainText("content_screening")
    await expect(verdict.locator(".decision-tag")).toHaveText(["shadow", "screening flagged"])
    await expect(verdict.locator(".decision-line")).toContainText(["injection"])
    await expect(card).toHaveAttribute("data-open", "false")
    await page.keyboard.press("Escape")
    await expect(details).toBeHidden()
    await expect(toolChip).toBeFocused()
    await expect(card).toHaveAttribute("data-open", "false")
    if (!phone) {
      await page.mouse.move(0, 0)
      await toolChip.hover()
      await expect(details).toBeVisible()
      await page.mouse.move(0, 0)
      await expect(details).toBeHidden()
    }

    await page.reload()
    await expect(promptChip).toBeVisible()
    await expect(toolChip).toBeVisible()

    await closeSession(page, sessionId)
    await page.goto(path)
    await expect(promptChip).toBeVisible()
    await expect(toolChip).toBeVisible()

    await writeFile(config, (await readFile(config, "utf8")).replace("[ui]\n", "[ui]\nshow_decisions = false\n"))
    await closeSession(page, sessionId)
    await page.goto(path)
    await expect(reply).toBeVisible()
    await expect(card).toBeVisible()
    await expect(page.locator(".decision-chips")).toHaveCount(0)
    await closeSession(page, sessionId)
  } finally {
    await cli("decisions", "use", "off")
    await writeFile(config, original)
    await writeFile(providers, originalProviders)
  }
})
