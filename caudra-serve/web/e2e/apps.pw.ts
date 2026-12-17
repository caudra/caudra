import { expect, test, type FrameLocator, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, rm, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { boundText, grantText, HEALTH, MCP_SERVICE, reasonText } from "../client/src/apps/text"
import { FORM_BLOCKED } from "../src/app-frame/blocked"
import { startSession } from "./actions"
import { STUB_TOOL } from "./fixtures/mcp-stub"
import { appAction } from "./menus"
import { openServerPage } from "./settings"
import { APPS_DRAFT, APPS_MCP_DRAFT, APPS_MCP_PROMPT, APPS_MCP_REPLY, APPS_PROMPT, APPS_REPUBLISH_PROMPT, APPS_REPUBLISH_REPLY } from "./model"

const exec = promisify(execFile)
const TEST_TIMEOUT_MS = 120_000
const REPLY_TIMEOUT_MS = 60_000
/** Long enough for the server's once-a-second state poll to reach the frame. */
const CHANGE_TIMEOUT_MS = 10_000
const BUMP = "Bump"
const ALLOW_ONCE = "Allow once"
const ALWAYS_ALLOW = "Always allow for this app"
const DECLINE = "Decline"
const OPEN_PAGE = "Open app in new browser tab"
const DENIED = "denied"
const UNKNOWN_TOOL = "unknown_tool"
const LEFT_PAGE = "The app's UI left its page. Reload it to try again."
const REVISED = "Revised"
const DESCRIPTION = "Counts the presses of one button."
const SHORT_DIGEST = 12
/** Long enough for the server's health assessment to read the edited mcp.toml and the events stream to tell it. */
const HEALTH_TIMEOUT_MS = 30_000
const STUB_SERVER = "e2e-stub"
const STUB_SCRIPT = join(import.meta.dirname, "fixtures", "mcp-stub.ts")
const MCP_ROLE = "tracker"
/** The frame's window, as an app's UI sees it. */
type AppWindow = { caudra: { call: (tool: string) => Promise<unknown> } }
const UI_SOURCE = `import { Button, Stack, Text, ToolError, useTool } from "@caudra/app-ui";
import { useState } from "react";

export default function Tally() {
  const { data } = useTool<number>("count");
  const [failure, setFailure] = useState("");
  const bump = () => {
    setFailure("");
    window.caudra.call("bump").catch((error: unknown) => setFailure(error instanceof ToolError ? error.kind : String(error)));
  };
  return (
    <Stack gap={2} className="p-4">
      <Text data-testid="count">Count: {data ?? "…"}</Text>
      <Button onClick={bump}>${BUMP}</Button>
      <Text data-testid="failure">{failure}</Text>
    </Stack>
  );
}
`

function appSource(name: string): string {
  return `export const meta = {
  name: ${JSON.stringify(name)},
  description: ${JSON.stringify(DESCRIPTION)},
  tools: {
    count: { description: "Reads the count.", input: { type: "object", additionalProperties: false }, read_only: true },
    bump: { description: "Adds one to the count.", input: { type: "object", additionalProperties: false }, destructive: true },
  },
};

export async function count(_input: {}, ctx: AppContext) {
  return (await ctx.state.get<number>("count")) ?? 0;
}

export async function bump(_input: {}, ctx: AppContext) {
  const next = ((await ctx.state.get<number>("count")) ?? 0) + 1;
  await ctx.state.put("count", next);
  return next;
}
`
}

function mcpAppSource(name: string): string {
  return `export const meta = {
  name: ${JSON.stringify(name)},
  description: "Echoes text through the tracker's MCP server.",
  tools: {
    look: { description: "Echoes the text.", input: { type: "object", properties: { text: { type: "string" } }, additionalProperties: false } },
  },
  uses: { mcp: { ${MCP_ROLE}: { server: ${JSON.stringify(STUB_SERVER)}, tools: [${JSON.stringify(STUB_TOOL)}] } } },
};

export async function look(input: { text?: string }, ctx: AppContext) {
  return await ctx.mcp.${MCP_ROLE}.call(${JSON.stringify(STUB_TOOL)}, { text: input.text ?? "" });
}
`
}

/** The global mcp.toml with the stub server, turned on or off. */
async function writeStubServer(file: string, enabled: boolean) {
  await writeFile(file, `version = 2\n[mcp.${STUB_SERVER}]\nenabled = ${enabled}\ncommand = ["bun", ${JSON.stringify(STUB_SCRIPT)}]\n`)
}

async function writeDraft(root: string, name: string, ui = UI_SOURCE) {
  const draft = join(root, APPS_DRAFT)
  await mkdir(join(draft, "ui"), { recursive: true })
  await writeFile(join(draft, "app.ts"), appSource(name))
  await writeFile(join(draft, "ui", "index.tsx"), ui)
}

function appView(scope: Page | Locator, name: string) {
  return scope.locator(`[data-testid="app-view"][data-app="${name}"]`)
}

function appFrame(scope: Page | Locator, name: string): FrameLocator {
  return appView(scope, name).locator("iframe").contentFrame()
}

async function bump(page: Page, frame: FrameLocator, name: string, answer: string | null) {
  const called = page.waitForResponse((response) => response.url().endsWith(`/api/apps/${name}/call`) && response.request().method() === "POST")
  await frame.getByRole("button", { name: BUMP }).click()
  const dialog = page.getByTestId("app-confirm")
  if (answer === null) {
    expect((await called).status(), "the server ran the call without holding it for the user").toBe(200)
    await expect(dialog).toHaveCount(0)
    return
  }
  await dialog.getByRole("button", { name: answer, exact: true }).click()
  await expect(dialog).toHaveCount(0)
}

/** What the frame's document reaches of the page around it and of the network. */
function reach(frame: FrameLocator, name: string) {
  return frame.locator("body").evaluate(async (_, name) => {
    const attempt = async (run: () => unknown) => {
      try {
        await run()
        return "reached"
      } catch (error) {
        return error instanceof Error ? error.name : String(error)
      }
    }
    return {
      storage: await attempt(() => localStorage.length),
      pageStorage: await attempt(() => window.parent.localStorage.length),
      fetch: await attempt(() => fetch(`/api/apps/${name}/call`, { method: "POST" })),
    }
  }, name)
}

test("an app the agent publishes opens in a tab whose UI calls its tools, asking before each write until always allowed", async ({ page }, info) => {
  test.setTimeout(TEST_TIMEOUT_MS)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const name = `tally_${info.project.name}`
  const root = join(runtime.project, `apps-${info.project.name}`)
  await mkdir(root)
  await writeDraft(root, name)
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, root)
  await page.getByTestId("prompt").fill(APPS_PROMPT)
  await page.getByTestId("send").click()
  const frame = appFrame(page, name)
  const count = frame.getByTestId("count")
  await expect(count, "apps.open opens the app's tab in front of the chat").toHaveText("Count: 0", { timeout: REPLY_TIMEOUT_MS })

  await bump(page, frame, name, ALLOW_ONCE)
  await expect(count, "the state change reaches the frame, which reads the count again").toHaveText("Count: 1", { timeout: CHANGE_TIMEOUT_MS })

  await bump(page, frame, name, DECLINE)
  await expect(frame.getByTestId("failure")).toHaveText(DENIED)
  await expect(count).toHaveText("Count: 1")

  await bump(page, frame, name, ALWAYS_ALLOW)
  await expect(count).toHaveText("Count: 2", { timeout: CHANGE_TIMEOUT_MS })
  await bump(page, frame, name, null)
  await expect(count, "a remembered approval asks no more").toHaveText("Count: 3", { timeout: CHANGE_TIMEOUT_MS })
  let bumps = 3

  if (info.project.name === "phone") await page.getByTestId("drawer-toggle").filter({ visible: true }).click()
  const launcher = page.getByTestId("apps-launcher").filter({ visible: true })
  await launcher.click()
  await expect(page.getByTestId("apps-list-item").filter({ hasText: name })).toBeVisible()
  await page.keyboard.press("Escape")
  await expect(launcher).toBeFocused()
  if (info.project.name === "phone") await page.getByRole("button", { name: "Close sidebar" }).click()

  expect(await reach(frame, name), "the frame reads no storage of its own or of the page, and fetches nothing").toEqual({
    storage: "SecurityError",
    pageStorage: "SecurityError",
    fetch: "TypeError",
  })
  const submitted = await frame.locator("body").evaluate(() => {
    const form = document.body.appendChild(document.createElement("form"))
    let heard = false
    form.addEventListener("submit", (event) => {
      event.preventDefault()
      heard = true
    })
    form.requestSubmit()
    form.remove()
    return heard
  })
  expect(submitted, "a form's submit event reaches the UI").toBe(true)
  await frame.locator("body").evaluate(() => document.body.appendChild(document.createElement("form")).requestSubmit())
  await expect(appView(page, name).getByTestId("app-error"), "a form that submits to an address is refused, and the panel says why").toContainText(FORM_BLOCKED)
  const forged = await frame.locator("body").evaluate(() =>
    (window as unknown as AppWindow).caudra.call("drop_everything").then(
      () => "ran",
      (error: { kind?: string }) => error.kind
    )
  )
  expect(forged, "a tool the app lacks never reaches the server").toBe(UNKNOWN_TOOL)

  if (info.project.name !== "phone") {
    await page.getByTestId("main-tabs").getByRole("tab").filter({ hasText: name }).click({ button: "right" })
    await page.getByRole("menuitem", { name: "Split right", exact: true }).click()
    await expect(page.getByTestId("center-pane")).toHaveCount(2)
    await bump(page, frame, name, null)
    await expect(count, "the app's UI goes on in its new pane").toHaveText(`Count: ${++bumps}`, { timeout: CHANGE_TIMEOUT_MS })
    await expect(appView(page, name).getByRole("status").filter({ hasText: LEFT_PAGE })).toHaveCount(0)
  }

  const opened = page.context().waitForEvent("page")
  await appView(page, name).getByRole("button", { name: OPEN_PAGE }).click()
  // The app's own page keeps the workspace hidden behind it, with its tabs.
  const own = (await opened).getByTestId("app-page")
  await expect(appFrame(own, name).getByTestId("count"), "the app's own page shows the same state").toHaveText(`Count: ${bumps}`, { timeout: CHANGE_TIMEOUT_MS })
  const ticket = await appView(own, name).locator("iframe").getAttribute("src")

  await writeDraft(root, name, UI_SOURCE.replace(`<Button onClick={bump}>`, `<Text data-testid="revised">${REVISED}</Text>\n      <Button onClick={bump}>`))
  const other = await page.context().newPage()
  await other.goto("/")
  await appAction(other, "New session")
  const republisher = await startSession(other, root, APPS_REPUBLISH_PROMPT)
  await expect(other.getByText(APPS_REPUBLISH_REPLY, { exact: true }).filter({ visible: true }).first()).toBeVisible({ timeout: REPLY_TIMEOUT_MS })
  await expect(appFrame(own, name).getByTestId("revised"), "a new revision mounts a new frame").toHaveText(REVISED, { timeout: CHANGE_TIMEOUT_MS })
  expect(await appView(own, name).locator("iframe").getAttribute("src"), "the new frame has a ticket of its own").not.toBe(ticket)
  await other.close()

  await appFrame(own, name)
    .locator("body")
    .evaluate(() => window.parent.postMessage({ type: "caudra-app", v: 1, kind: "call", id: 99, tool: "bump", input: {} }, "*"))
  await expect(appView(own, name).getByRole("status").filter({ hasText: LEFT_PAGE }), "a frame that speaks outside its port is let go").toBeVisible()
  await expect(appView(own, name).locator("iframe")).toHaveCount(0)
  await own.page().close()

  if (info.project.name === "phone") return
  await openServerPage(page, "apps")
  await page.locator(`[data-testid="app-row"][data-app="${name}"]`).getByText(DESCRIPTION).click()
  await expect.poll(() => new URL(page.url()).pathname, "a press on the card's text opens the app's page").toBe(`/hub/apps/${name}`)
  await page.getByRole("tab", { name: "Source", exact: true }).click()
  const source = page.getByTestId("app-source")
  await expect(page.getByTestId("source-path")).toHaveText("app.ts")
  const revision = (await source.getAttribute("data-revision"))!
  const editor = page.getByRole("textbox", { name: "Editor for app.ts" })
  await editor.click()
  await page.keyboard.press("ControlOrMeta+Home")
  await page.keyboard.press("Shift+ArrowDown")
  await page.keyboard.press("Shift+ArrowDown")
  const cited = `app ${name}@${revision.slice(0, SHORT_DIGEST)}:app.ts:1-2`
  await page.keyboard.press("ControlOrMeta+Shift+L")
  await expect(page.locator("[data-sonner-toast]").filter({ hasText: cited }), "the cite shortcut adds the lines from the app's page").toBeVisible()
  expect(new URL(page.url()).pathname, "and leaves the page where it is").toBe(`/hub/apps/${name}`)
  await editor.locator(".cm-line").first().click({ button: "right", position: { x: 4, y: 4 } })
  await page.getByRole("menuitem", { name: /^Add to session/ }).click()
  const sessions = page.locator('[role="menuitem"][data-session-id]')
  await expect(sessions.first(), "the menu offers the session that published the app last first").toHaveAttribute("data-session-id", republisher.split("/").at(-1)!)
  await sessions.first().click()
  await page.getByRole("button", { name: "Open chat", exact: true }).first().click()
  await expect.poll(() => new URL(page.url()).pathname, "the page adds to the session that published the app last").toBe(republisher)
  await expect(page.getByTestId("context-chip").filter({ visible: true }), "the selected lines join the session's message box, named by app, revision, file, and lines").toContainText(cited)
})

test("an app's MCP role shows its server, needs setup while the server is off, and recovers, all without a reload", async ({ page }, info) => {
  test.setTimeout(TEST_TIMEOUT_MS)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const mcpFile = join(runtime.env.XDG_CONFIG_HOME, runtime.env.CAUDRA_NAMESPACE, "mcp.toml")
  const name = `tracker_${info.project.name}`
  const root = join(runtime.project, `apps-mcp-${info.project.name}`)
  await mkdir(join(root, APPS_MCP_DRAFT), { recursive: true })
  await writeFile(join(root, APPS_MCP_DRAFT, "app.ts"), mcpAppSource(name))
  await writeStubServer(mcpFile, true)
  try {
    const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
    await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
    await startSession(page, root)
    await page.getByTestId("prompt").fill(APPS_MCP_PROMPT)
    await page.getByTestId("send").click()
    await expect(page.getByText(APPS_MCP_REPLY, { exact: true }).filter({ visible: true }).first()).toBeVisible({ timeout: REPLY_TIMEOUT_MS })

    await page.goto(`/hub/apps/${name}`)
    const health = page.getByTestId("app-health").filter({ visible: true })
    const role = page.getByTestId("app-connection").filter({ hasText: MCP_ROLE })
    const reasons = page.getByTestId("app-reasons")
    await expect(role, "the role names the server it is bound to").toContainText(boundText({ service: MCP_SERVICE, connection: STUB_SERVER, label: STUB_SERVER, identity: "", methods: [] }))
    await expect(role, "a server Caudra does not recognise earns nothing by marking a tool read-only").toContainText(grantText({ service: MCP_SERVICE, methods: [`${STUB_TOOL}*`] }))
    await expect(role).toHaveAttribute("data-status", "connected")
    await expect(health).toHaveAttribute("data-health", "ok")

    await writeStubServer(mcpFile, false)
    await expect(health, "turning the server off reaches the open page").toHaveAttribute("data-health", "needs_setup", { timeout: HEALTH_TIMEOUT_MS })
    await expect(health).toHaveText(HEALTH.needs_setup.label)
    await expect(reasons).toContainText(reasonText({ kind: "mcp_server_gone", role: MCP_ROLE, server: STUB_SERVER, cause: "disabled" }).title)
    await expect(role).toHaveAttribute("data-status", "disabled")
    await expect(role.getByTestId("app-connection-fix"), "the role points to where its server is fixed").toHaveAttribute("href", "/hub/mcp")

    await writeStubServer(mcpFile, true)
    await expect(health, "turning it on again heals the app").toHaveAttribute("data-health", "ok", { timeout: HEALTH_TIMEOUT_MS })
    await expect(reasons).toHaveCount(0)
    await expect(role).toHaveAttribute("data-status", "connected")
  } finally {
    await rm(mcpFile, { force: true })
  }
})
