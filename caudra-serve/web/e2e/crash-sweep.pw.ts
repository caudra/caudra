import { mkdir, writeFile } from "node:fs/promises"
import { join } from "node:path"

import { DEFAULT_COLLECTION } from "../client/src/memory/api"
import { SELF_NODE } from "../client/src/lib/node"
import { ALL_SPACES } from "../client/src/spaces/api"
import { SIDEBAR_RAIL_PX } from "../src/lib/layout"
import type { AppRouter } from "../src/router"
import { linkNode, nodeMachine, runtime, signIn, stop } from "./linked-machine"
import { APPS_DRAFT, APPS_PROMPT, SMOKE_PROMPT, WEB_ASK_NOTE_PROMPT } from "./model"
import { isPhone, openServerPage, sidebar } from "./settings"
import { chat, deleteSpaces, newSpace, repositories } from "./spaces"
import { expect, test, type Locator, type Page } from "./test"

const TEST_TIMEOUT_MS = 1_200_000
const REPLY_TIMEOUT_MS = 60_000
/** Long enough for what an address or a click shows to load and settle, as a loop takes a few frames. */
const SETTLE_MS = 250
/** Long enough for a button to take a click, and for what it opens to load. */
const POPUP_TIMEOUT_MS = 1_000
const TRIGGERS = "[aria-haspopup]:visible:enabled, [role=combobox]:visible:enabled"
const POPUPS = "[role=menu], [role=listbox], [role=dialog]"
const MAX_NESTED_POPUPS = 3
/** Longer than any tooltip or card waits to show. */
const HOVER_MS = 700
const HOVER_POPUPS = "[data-slot=tooltip-content], [data-slot=hover-card-content]"
const CONTROLS = "button:visible, a:visible"
const TOGGLE_SIDEBAR = "ControlOrMeta+b"
const APP_SOURCE = (name: string) => `export const meta = {
  name: ${JSON.stringify(name)},
  description: "Shows that it opened.",
  tools: { count: { description: "Reads the count.", input: { type: "object", additionalProperties: false }, read_only: true } },
};
export async function count() { return 0; }
`
const APP_UI = `import { Text } from "@caudra/app-ui";
export default function Sweep() { return <Text>Opened</Text>; }
`

interface Seeded { space: string; session: string; node: string; app: string; note: string }

/** An address for every route. The compiler asks for one when the router gets another. */
const addresses = ({ space, session, node, app, note }: Seeded): Record<keyof AppRouter["routesByPath"], string> => ({
  "/": "/",
  "/sessions/$sessionId": session,
  "/new": "/new?prompt=Sweep",
  "/app/$name": `/app/${app}`,
  "/usage": "/usage",
  "/spaces": "/spaces",
  "/spaces/$space/$": `/spaces/${space}/none`,
  "/spaces/$space/memory": `/spaces/${space}/memory`,
  "/spaces/$space/agents": `/spaces/${space}/agents`,
  "/spaces/$space/computers": `/spaces/${space}/computers`,
  "/spaces/$space/apps": `/spaces/${space}/apps`,
  "/spaces/$space/secrets": `/spaces/${space}/secrets`,
  "/spaces/$space/limits": `/spaces/${space}/limits`,
  "/spaces/$space/activity": `/spaces/${space}/activity`,
  "/hub/spaces": "/hub/spaces",
  "/hub/secrets": "/hub/secrets",
  "/hub/memory": "/hub/memory",
  "/hub/memory/$collection": `/hub/memory/${DEFAULT_COLLECTION}`,
  "/hub/memory/$collection/notes/$name": `/hub/memory/${DEFAULT_COLLECTION}/notes/${note}`,
  "/hub/messaging": "/hub/messaging",
  "/hub/apps": "/hub/apps",
  "/hub/apps/$name": `/hub/apps/${app}`,
  "/hub/computers": "/hub/computers",
  "/hub/computers/$node/$name": `/hub/computers/${SELF_NODE}/none`,
  "/hub/computers/$node/templates/$template": `/hub/computers/${SELF_NODE}/templates/none`,
  "/hub/providers": "/hub/providers",
  "/hub/mcp": "/hub/mcp",
  "/hub/env": "/hub/env",
  "/hub/library": "/hub/library",
  "/hub/projects": "/hub/projects",
  "/hub/devices": "/hub/devices",
  "/hub/integrations": "/hub/integrations",
  "/hub/connect": "/hub/connect",
  "/hub/push": "/hub/push",
  "/hub/session-hosts": "/hub/session-hosts",
  "/nodes": "/nodes",
  "/nodes/$node": `/nodes/${node}`,
  "/nodes/$node/": `/nodes/${node}/`,
  "/nodes/$node/overview": `/nodes/${node}/overview`,
  "/nodes/$node/usage": `/nodes/${node}/usage`,
  "/nodes/$node/providers": `/nodes/${node}/providers`,
  "/nodes/$node/models": `/nodes/${node}/models`,
  "/nodes/$node/mcp": `/nodes/${node}/mcp`,
  "/nodes/$node/env": `/nodes/${node}/env`,
  "/nodes/$node/library": `/nodes/${node}/library`,
  "/nodes/$node/memory": `/nodes/${node}/memory`,
  "/nodes/$node/memory/$collection": `/nodes/${SELF_NODE}/memory/${DEFAULT_COLLECTION}`,
  "/nodes/$node/memory/$collection/notes/$name": `/nodes/${SELF_NODE}/memory/${DEFAULT_COLLECTION}/notes/${note}`,
  "/nodes/$node/settings": `/nodes/${node}/settings`,
  "/nodes/$node/settings/$section": `/nodes/${node}/settings/models`,
})

async function seedNote(page: Page, note: string) {
  await page.goto(`/hub/memory/${DEFAULT_COLLECTION}`)
  await page.getByTestId("memory-new-note-open").click()
  await page.getByTestId("memory-new-note-name").fill(note)
  await page.getByTestId("memory-new-note-body").fill("# Sweep")
  await page.getByTestId("memory-new-note-save").click()
  await expect(page.getByTestId("memory-note-page")).toBeVisible()
}

async function seedApp(page: Page, root: string, name: string) {
  const ui = join(root, APPS_DRAFT, "ui")
  await mkdir(ui, { recursive: true })
  await writeFile(join(root, APPS_DRAFT, "app.ts"), APP_SOURCE(name))
  await writeFile(join(ui, "index.tsx"), APP_UI)
  await chat(page, root, APPS_PROMPT)
  await expect(page.locator(`[data-testid="app-view"][data-app="${name}"]`)).toBeVisible({ timeout: REPLY_TIMEOUT_MS })
}

/** Opens and closes each menu, list and dialog whose button shows in `scope`, and answers how many opened. A button that
 * another part covers, or that leaves with what it was in, is passed over. */
async function openEach(page: Page, scope: Locator): Promise<number> {
  const triggers = scope.locator(TRIGGERS)
  const popups = page.locator(POPUPS).filter({ visible: true })
  const before = await popups.count()
  let opened = 0
  for (let index = 0; index < await triggers.count(); index++) {
    await triggers.nth(index).click({ timeout: POPUP_TIMEOUT_MS }).catch(() => undefined)
    if (!await popups.nth(before).waitFor({ timeout: POPUP_TIMEOUT_MS }).then(() => true, () => false)) continue
    opened++
    await page.waitForTimeout(SETTLE_MS)
    for (let presses = 0; presses < MAX_NESTED_POPUPS && await popups.count() > before; presses++) {
      await page.keyboard.press("Escape")
      await popups.nth(before).waitFor({ state: "detached", timeout: POPUP_TIMEOUT_MS }).catch(() => undefined)
    }
  }
  return opened
}

/** Points at each control in `scope` for as long as its tooltip or card takes to show, and answers how many showed. */
async function hoverEach(page: Page, scope: Locator): Promise<number> {
  const controls = scope.locator(CONTROLS)
  let shown = 0
  for (let index = 0; index < await controls.count(); index++) {
    await controls.nth(index).hover({ timeout: POPUP_TIMEOUT_MS }).catch(() => undefined)
    await page.waitForTimeout(HOVER_MS)
    if (await page.locator(HOVER_POPUPS).filter({ visible: true }).count() > 0) shown++
  }
  return shown
}

test("no route and nothing it opens crashes the page", async ({ page }, info) => {
  test.setTimeout(TEST_TIMEOUT_MS)
  const hub = await runtime()
  const app = `sweep_${info.project.name}`
  const note = `sweep-${info.project.name}.md`
  const [first, second, third] = (await repositories(hub, info, "sweep-app", "sweep-site", "sweep-core")) as [string, string, string]
  await signIn(page, hub)
  const parent = await newSpace(page, { name: "Sweep", parent: ALL_SPACES })
  const space = await newSpace(page, { name: "Nested", parent })
  await seedApp(page, first, app)
  await chat(page, second, SMOKE_PROMPT)
  const session = await chat(page, third, WEB_ASK_NOTE_PROMPT)
  await openServerPage(page, "nodes")
  const linked = await linkNode(page, hub, await nodeMachine(hub, `sweep-${info.project.name}`), `sweep box ${info.project.name}`)
  try {
    await seedNote(page, note)
    const routes = Object.entries(addresses({ space, session, node: linked.id, app, note }))
    const content = page.locator("main, [data-testid=app-page]").filter({ visible: true }).first()
    const settled = async () => {
      await expect(content).toBeVisible()
      await page.waitForTimeout(SETTLE_MS)
      await expect(page.getByTestId("region-error").or(page.getByTestId("app-error"))).toHaveCount(0)
    }
    const visitEach = async (how: string, visit: (address: string) => Promise<unknown>, inspect?: () => Promise<unknown>) => {
      for (const [route, address] of routes) {
        await test.step(`${route} ${how}`, async () => {
          await visit(address)
          await settled()
          await inspect?.()
          await settled()
        })
      }
    }
    const byReload = (address: string) => page.goto(address)
    const byLink = (address: string) => page.evaluate((to) => history.pushState({}, "", to), address)

    await visitEach("by reload, opening each trigger", byReload, () => openEach(page, content))
    await visitEach("by link", byLink)
    await page.goto("/spaces")
    const phone = isPhone(page)
    await sidebar(page)
    const bar = phone ? page.getByRole("dialog", { name: "Sidebar", exact: true }) : page.locator("#sidebar")
    expect(await openEach(page, bar), "menus of the sidebar opened").toBeGreaterThan(1)
    if (!phone) {
      expect(await hoverEach(page, content), "tooltips and cards of the overview showed").toBeGreaterThan(0)
      expect(await hoverEach(page, bar), "tooltips and cards of the sidebar showed").toBeGreaterThan(0)
      await page.keyboard.press(TOGGLE_SIDEBAR)
      await expect.poll(async () => (await bar.boundingBox())!.width).toBeLessThanOrEqual(SIDEBAR_RAIL_PX)
      expect(await openEach(page, bar), "menus of the collapsed sidebar opened").toBeGreaterThan(1)
      expect(await hoverEach(page, bar), "tooltips and cards of the collapsed sidebar showed").toBeGreaterThan(0)
      await visitEach("by link with the sidebar collapsed", byLink)
    }
    await settled()
  } finally {
    await stop(linked.node)
    await deleteSpaces(page)
  }
})
