import { expect, test, type Page } from "@playwright/test"
import type { ChildProcess } from "node:child_process"
import { mkdir } from "node:fs/promises"
import { join } from "node:path"
import { linkNode, nodeMachine, runtime, signIn, stop } from "./linked-machine"
import { openServerPage } from "./settings"

import { DEFAULT_COLLECTION } from "../client/src/memory/api"
import { actionsFor, bulkSummary, SYNCED_FROM_HUB } from "../client/src/memory/text"

const SYNC_TIMEOUT = 30_000
const DESCRIPTION = "How the team ships."
const FIRST_BODY = "# Releases\n\nTag from main only."
const EDITED_BODY = "# Releases\n\nTag from main after the checks pass."
const MOVED_BODY = "Deploys go out on Tuesdays."

const collectionRow = (page: Page, id: string) => page.locator(`[data-testid="memory-collection"][data-collection="${id}"]`)
const noteRow = (page: Page, name: string) => page.locator(`[data-testid="memory-note"][data-name="${name}"]`)
const TOKENS = /~\d[\d.]*[kM]? tokens?/
const actions = (page: Page, id: string) => collectionRow(page, id).getByRole("button", { name: actionsFor(id) })

async function viewMachine(page: Page, label: string) {
  await page.getByTestId("node-picker").click()
  await page.getByRole("option", { name: label, exact: true }).click()
}

/** Writes a note into the open collection through New note, which opens the note once saved. */
async function newNote(page: Page, name: string, body: string) {
  await page.getByTestId("memory-new-note-open").click()
  const dialog = page.getByTestId("memory-new-note")
  await dialog.getByTestId("memory-new-note-name").fill(name)
  await dialog.getByTestId("memory-new-note-body").fill(body)
  await dialog.getByTestId("memory-new-note-save").click()
  await expect(dialog).toHaveCount(0)
  await expect(page.getByTestId("memory-note-page")).toHaveAttribute("data-name", name)
}

/** Adds `node` to or removes it from the nodes that sync `collection` from the row's menu. */
async function setMember(page: Page, collection: string, node: string, member: boolean) {
  await page.goto("/hub/memory")
  await actions(page, collection).click()
  await page.getByTestId("memory-manage-nodes").click()
  const dialog = page.getByTestId("memory-members")
  const row = dialog.locator(`[data-testid="memory-members-row"][data-node="${node}"]`)
  await expect(row).toHaveAttribute("data-eligible", "true")
  await row.getByRole("checkbox").setChecked(member)
  await expect(dialog.getByTestId(member ? "memory-members-adds" : "memory-members-removes")).toBeVisible()
  await dialog.getByTestId("memory-members-save").click()
  await expect(dialog).toHaveCount(0)
  await expect(page.getByTestId("memory-notice")).toBeVisible()
}

test("the hub's memory page creates a collection, edits and moves notes, and shares it with a node that mirrors it read-only", async ({ page }, info) => {
  test.setTimeout(300_000)
  const hub = await runtime()
  const team = `e2e-team-${info.project.name}`
  const first = `releases-${info.project.name}.md`
  const moved = `deploys-${info.project.name}.md`
  const boxLabel = `memory box ${info.project.name}`
  const machine = await nodeMachine(hub, `memory-${info.project.name}`)
  const project = `local-${info.project.name}`
  for (const env of [hub.env, machine.env]) {
    await mkdir(join(env.XDG_STATE_HOME!, env.CAUDRA_NAMESPACE!, "projects", `${project}-0123456789abcdef`, "memories"), { recursive: true, mode: 0o700 })
  }
  let box: ChildProcess | undefined
  try {
    await signIn(page, hub)
    await openServerPage(page, "nodes")
    const linked = await linkNode(page, hub, machine, boxLabel)
    box = linked.node

    await test.step("Local keeps the same project and note separate on the hub and node", async () => {
      const local = page.getByTestId("memory-tab-local")
      const openProject = page.getByTestId("memory-local").getByRole("link", { name: project, exact: true })
      const name = "machine.md"
      await page.goto("/hub/memory")
      await page.getByTestId("memory-tab-shared").press("ArrowLeft")
      await expect(local).toHaveAttribute("aria-selected", "true")
      await openProject.click()
      await newNote(page, name, FIRST_BODY)
      await page.getByTestId("memory-note-back").click()
      await page.getByTestId("memory-back").click()
      await expect(local).toHaveAttribute("aria-selected", "true")
      await viewMachine(page, boxLabel)
      await expect(page.getByTestId("node-memory")).toBeVisible()
      await page.reload()
      await expect(local).toHaveAttribute("aria-selected", "true")
      await expect(page.getByTestId("memory-new-collection-open")).toHaveCount(0)
      await openProject.click()
      await newNote(page, name, MOVED_BODY)
      await page.getByTestId("memory-note-edit").click()
      await expect(page.getByTestId("memory-note-page")).toContainText(boxLabel)
      await page.getByTestId("memory-note-body").fill(EDITED_BODY)
      await page.getByTestId("memory-note-save").click()
      await expect(page.getByTestId("memory-note-text")).toContainText("after the checks pass")
      await viewMachine(page, "This hub")
      await expect(page).toHaveURL(/\/hub\/memory\?tab=local$/)
      await page.goBack()
      await expect(page.getByTestId("memory-note-text")).toContainText("after the checks pass")
      await page.goForward()
      await expect(local).toHaveAttribute("aria-selected", "true")
      await openProject.click()
      await noteRow(page, name).getByTestId("memory-note-link").click()
      await expect(page.getByTestId("memory-note-text")).toContainText("Tag from main only.")
    })

    await test.step("a new collection lists beside default", async () => {
      await page.goto("/hub/memory")
      await actions(page, DEFAULT_COLLECTION).click()
      await expect(page.getByTestId("memory-manage-nodes")).toBeVisible()
      await expect(page.getByTestId("memory-delete-collection")).toHaveCount(0)
      await page.keyboard.press("Escape")
      await page.getByTestId("memory-new-collection-open").click()
      const dialog = page.getByTestId("memory-new-collection")
      await dialog.getByTestId("memory-new-name").fill(team)
      await dialog.getByTestId("memory-field-description").fill(DESCRIPTION)
      await dialog.getByTestId("memory-new-save").click()
      await expect(dialog).toHaveCount(0)
      await expect(page.getByTestId("memory-notice")).toBeVisible()
      await expect(collectionRow(page, team).getByTestId("memory-collection-description")).toHaveText(DESCRIPTION)
    })

    await test.step("a note is written, shown as Markdown, and edited", async () => {
      await collectionRow(page, team).getByTestId("memory-collection-link").click()
      await expect(page.getByTestId("memory-collection-page")).toHaveAttribute("data-collection", team)
      await newNote(page, first, FIRST_BODY)
      await expect(page.getByTestId("memory-note-text").getByRole("heading", { name: "Releases" })).toBeVisible()
      await page.getByTestId("memory-note-edit").click()
      await page.getByTestId("memory-note-body").fill(EDITED_BODY)
      await page.getByTestId("memory-note-save").click()
      await expect(page.getByTestId("memory-note-text")).toContainText("after the checks pass")
      await page.reload()
      await expect(page.getByTestId("memory-note-text")).toContainText("after the checks pass")
      await expect(page.getByTestId("memory-note-meta")).toContainText(TOKENS)
    })

    await test.step("the quick search finds the note by its text, marks the hit, and opens it", async () => {
      await page.goto("/hub/memory")
      await expect(collectionRow(page, team).getByTestId("memory-collection-meta")).toContainText(TOKENS)
      await page.locator("body").press("/")
      const field = page.getByTestId("memory-search-field")
      await expect(field).toBeFocused()
      await field.fill("checks pass")
      const result = page.locator('[data-testid="memory-search-result"][data-kind="note"]').filter({ hasText: first })
      await expect(result.locator("mark").first()).toBeVisible()
      await expect(result.getByTestId("memory-search-note-collection")).toHaveText(team)
      await field.press("Escape")
      await expect(page.getByTestId("memory-search-results")).toHaveCount(0)
      await expect(field).toBeFocused()
      await field.press("ArrowDown")
      await result.click()
      await expect(page.getByTestId("memory-note-page")).toHaveAttribute("data-name", first)
    })

    await test.step("a note in default moves into the collection from the selection bar", async () => {
      await page.goto(`/hub/memory/${DEFAULT_COLLECTION}`)
      await newNote(page, moved, MOVED_BODY)
      await page.getByTestId("memory-note-back").click()
      await page.getByTestId("memory-note-filter").fill(moved)
      await noteRow(page, moved).getByTestId("memory-note-select").check()
      await page.getByTestId("memory-selection-bar").getByTestId("memory-bulk-move").click()
      const dialog = page.getByTestId("memory-move")
      await dialog.getByTestId("memory-move-target").click()
      await page.getByRole("option", { name: team, exact: true }).click()
      await expect(dialog.getByTestId("memory-move-review")).toBeVisible()
      await expect(dialog.getByTestId("memory-move-collisions")).toHaveCount(0)
      await dialog.getByTestId("memory-move-confirm").click()
      await expect(dialog).toHaveCount(0)
      await expect(page.getByTestId("memory-bulk-results")).toContainText(bulkSummary(["moved"]))
      await expect(noteRow(page, moved)).toHaveCount(0)
      await page.goto(`/hub/memory/${team}`)
      await expect(noteRow(page, first)).toBeVisible()
      await expect(noteRow(page, moved)).toBeVisible()
      await page.getByTestId("memory-note-filter").fill("tuesdays")
      await expect(noteRow(page, moved).getByTestId("memory-note-match").locator("mark")).toHaveText(/tuesdays/i)
      await expect(noteRow(page, first)).toHaveCount(0)
    })

    await test.step("the activity view names the note moved", async () => {
      await page.goto("/hub/memory")
      await page.getByTestId("memory-activity-open").click()
      await expect(page).toHaveURL(/\/hub\/memory\?view=activity$/)
      await expect(page.getByTestId("memory-activity-page")).toBeVisible()
      const movedEntry = page.locator(`[data-testid="memory-activity-entry"][data-action="moved"][data-name="${moved}"]`)
      await expect(movedEntry).toBeVisible()
      await page.getByTestId("memory-activity-action").click()
      await page.getByRole("option", { name: "Created", exact: true }).click()
      await expect(movedEntry).toHaveCount(0)
      await expect(page.locator(`[data-testid="memory-activity-entry"][data-action="created"][data-name="${first}"]`)).toBeVisible()
    })

    await test.step("the node mirrors a shared collection and shows it read-only", async () => {
      await setMember(page, team, linked.id, true)
      await expect(collectionRow(page, team).locator(`[data-testid="memory-member"][data-node="${linked.id}"]`)).toBeVisible()
      await viewMachine(page, boxLabel)
      await expect(page.getByTestId("node-memory")).toBeVisible()
      await expect(page.getByTestId("memory-tab-shared")).toHaveAttribute("aria-selected", "true")
      await expect(async () => {
        await page.reload()
        await expect(collectionRow(page, team).getByTestId("memory-mirrored")).toHaveText(SYNCED_FROM_HUB, { timeout: 2_000 })
      }).toPass({ timeout: SYNC_TIMEOUT })
      await expect(actions(page, team)).toHaveCount(0)
      await collectionRow(page, team).getByTestId("memory-collection-link").click()
      await expect(page.getByTestId("memory-mirrored-notice")).toBeVisible()
      await expect(page.getByTestId("memory-settings")).toContainText(DESCRIPTION)
      await expect(page.getByTestId("memory-rules-edit")).toHaveCount(0)
      await expect(async () => {
        await page.reload()
        await expect(noteRow(page, moved)).toBeVisible({ timeout: 2_000 })
        await expect(noteRow(page, first)).toBeVisible({ timeout: 2_000 })
      }).toPass({ timeout: SYNC_TIMEOUT })
      await noteRow(page, first).getByTestId("memory-note-link").click()
      await expect(page.getByTestId("memory-note-text")).toContainText("after the checks pass")
    })

    await test.step("a node removed deletes its copy, and the collection is deleted with its notes", async () => {
      await setMember(page, team, linked.id, false)
      await page.goto(`/nodes/${linked.id}/memory`)
      await expect(page.getByTestId("node-memory")).toBeVisible()
      await expect(page.getByTestId("memory-tab-local")).toHaveAttribute("aria-selected", "true")
      await page.getByTestId("memory-tab-shared").click()
      await expect(async () => {
        await page.reload()
        await expect(page.getByTestId("memory-shared")).toBeVisible({ timeout: 2_000 })
        await expect(collectionRow(page, team)).toHaveCount(0, { timeout: 2_000 })
      }).toPass({ timeout: SYNC_TIMEOUT })

      await page.goto("/hub/memory")
      await actions(page, team).click()
      await page.getByTestId("memory-delete-collection").click()
      const confirm = page.getByTestId("memory-delete-confirm")
      await expect(confirm).toBeDisabled()
      await page.getByTestId("memory-delete-notes-too").check()
      await confirm.click()
      await expect(collectionRow(page, team)).toHaveCount(0)
      await expect(collectionRow(page, DEFAULT_COLLECTION)).toBeVisible()
    })

    await test.step("an offline node never falls back to the hub's notes", async () => {
      await viewMachine(page, boxLabel)
      await expect(page.getByTestId("node-memory")).toBeVisible()
      await stop(box)
      box = undefined
      await expect(page.getByTestId("memory-unavailable")).toContainText("Reconnect")
      await expect(page.getByTestId("memory-collection")).toHaveCount(0)
      await viewMachine(page, "This hub")
      await expect(collectionRow(page, DEFAULT_COLLECTION)).toBeVisible()
    })
  } finally {
    await stop(box)
  }
})
