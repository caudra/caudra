import { afterEach, beforeEach, expect, test } from "bun:test"
import { act, type MouseEvent as ReactMouseEvent } from "react"
import { toast } from "sonner"
import { tabId } from "@/center/model"
import { cleanup, click, CONNECTION, DESCRIPTOR, DETAIL, HOST, mount, REPO, TIME } from "../testing"
import type { Capabilities, ChangeRequestDetail, Check } from "@/integrations/schema"
import { lastMethod, methodStorageKey, rememberMethod } from "./actions-model"
import { APPROVE_WORKFLOWS, REQUEST_ACTIONS, BRANCH_DELETED, BRANCH_UPDATED, DELETE_BRANCH, deleteBranchDetail, deleteBranchTitle, REVERT, REVERT_CHANGES, WORKFLOWS_APPROVED } from "./branch-actions"
import { ChangeRequestList } from "./list"
import { AUTO_MERGE_DISABLED, AUTO_MERGE_ENABLED } from "./merge"
import ChangeRequestTab from "./tab"

const TAB = { kind: "change-request" as const, host: HOST, repo: REPO, number: DETAIL.number }
const NOUN = "change request"
const CAPS: Capabilities = { ...DESCRIPTOR.capabilities, change_request_noun: NOUN, change_request_short_noun: "CR", update_methods: ["merge", "rebase"], auto_merge: true, delete_branch: true, revert: true, approve_workflows: true }
const VIEWER = { ...DETAIL.viewer, can_merge: true, can_update_branch: true, can_delete_branch: true, can_approve_workflows: true }
const CHECK: Check = { name: "Run tests", status: "completed", conclusion: "action_required", url: null, started_at: TIME, completed_at: TIME, summary: null }
const FAILURE = "The head changed"
const REVERT_NUMBER = 99
type Mutation = { path: string; method: string; body: Record<string, unknown>; query: URLSearchParams }
let toastStart = 0

beforeEach(() => { toastStart = toast.getHistory().length; localStorage.removeItem(methodStorageKey(TAB)) })
afterEach(() => { cleanup(); toast.dismiss(); localStorage.removeItem(methodStorageKey(TAB)) })
const hasToast = (title: string) => toast.getHistory().slice(toastStart).some(item => "title" in item && item.title === title)
const exact = (text: string) => [...document.querySelectorAll<HTMLButtonElement>("button")].find(button => button.textContent === text)!
const labelled = (text: string) => document.querySelector<HTMLButtonElement>(`[aria-label="${text}"]`)!
const menuItem = (text: string) => [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find(item => item.textContent?.includes(text))!
const key = (target: HTMLElement, key: string, options: KeyboardEventInit = {}) => act(async () => { target.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true, ...options })) })
const openMenu = (name: string) => key(labelled(name), "ArrowDown")
const dialog = () => document.querySelector<HTMLElement>('[role="alertdialog"]')
const dialogButton = (text: string) => [...dialog()!.querySelectorAll<HTMLButtonElement>("button")].find(button => button.textContent === text)!
const pointer = (target: HTMLElement, type: string) => act(async () => { target.dispatchEvent(new PointerEvent(type, { bubbles: true, button: 0, pointerId: 1, pointerType: "mouse", shiftKey: true })) })
const field = (text: string) => {
  const label = [...document.querySelectorAll<HTMLLabelElement>("label")].find(label => label.textContent === text)!
  return document.getElementById(label.htmlFor) as HTMLSelectElement
}

async function setup(options: { detail?: Partial<ChangeRequestDetail>; capabilities?: Partial<Capabilities>; checks?: Check[]; write?: (mutation: Mutation) => Response | Promise<Response> } = {}) {
  let detail: ChangeRequestDetail = { ...DETAIL, viewer: VIEWER, ...options.detail }
  const writes: Mutation[] = []
  const reads: string[] = []
  const mounted = await mount(<ChangeRequestTab id={tabId(TAB)} tab={TAB} />, async (path, init) => {
    const url = new URL(path, "http://localhost")
    if (init?.method && init.method !== "GET") {
      const mutation = { path: url.pathname, method: init.method, body: init.body ? JSON.parse(String(init.body)) : {}, query: url.searchParams }
      writes.push(mutation)
      if (options.write) return options.write(mutation)
      if (url.pathname.endsWith("/auto-merge")) detail = { ...detail, auto_merge: mutation.body.method ? { method: mutation.body.method as "merge", enabled_by: null } : null }
      if (url.pathname.endsWith("/state")) detail = { ...detail, ...(mutation.body.state === "closed" ? { state: "closed" } : mutation.body.state === "open" ? { state: "open" } : { draft: mutation.body.state === "draft" }) }
      if (url.pathname.endsWith("/revert")) return Response.json({ ...DETAIL, number: REVERT_NUMBER })
      if (url.pathname.endsWith("/reviews")) return Response.json({ id: "review", author: CONNECTION.account, state: "commented", body: "", submitted_at: TIME })
      return new Response(null, { status: 204 })
    }
    reads.push(path)
    if (path === "/api/integrations") return Response.json({ integrations: [{ ...DESCRIPTOR, capabilities: { ...CAPS, ...options.capabilities } }], connections: [CONNECTION] })
    if (url.pathname.endsWith("/threads")) return Response.json({ items: [] })
    if (url.pathname.endsWith("/checks")) return Response.json({ items: options.checks ?? [] })
    return Response.json(detail)
  })
  return { ...mounted, reads, writes }
}

test.each(["capability", "permission"])("branch controls require the %s", async gate => {
  await setup({ detail: { state: "merged", behind_by: 2, ...(gate === "permission" ? { viewer: DETAIL.viewer } : {}) }, capabilities: gate === "capability" ? { delete_branch: false, revert: false, approve_workflows: false, update_methods: [] } : {}, checks: [CHECK] })
  expect(labelled(REQUEST_ACTIONS)).toBeNull()
  expect(exact(APPROVE_WORKFLOWS)).toBeUndefined()
  cleanup()
  await setup({ detail: { behind_by: 2, ...(gate === "permission" ? { viewer: DETAIL.viewer } : {}) }, capabilities: gate === "capability" ? { update_methods: [] } : {} })
  expect(exact("Update branch")).toBeUndefined()
  expect(exact("Update with rebase")).toBeUndefined()
})

test.each(["merge", "rebase"])("branch update %s sends the displayed head and refreshes", async method => {
  const { writes, reads } = await setup({ detail: { behind_by: 1 }, capabilities: { update_methods: [method as "merge" | "rebase"] } })
  expect(document.body.textContent).toContain(`This branch is out of date with ${DETAIL.base_ref} by 1 commit`)
  const before = reads.length
  await click(exact(method === "merge" ? "Update branch" : "Update with rebase"))
  expect(writes[0]?.body).toEqual({ method, expected_head_sha: DETAIL.head_sha })
  expect(reads.length).toBeGreaterThan(before)
  expect(hasToast(BRANCH_UPDATED)).toBe(true)
})

test("close asks first, then a closed request can delete its branch with the expected head", async () => {
  const { writes } = await setup()
  await openMenu(REQUEST_ACTIONS)
  expect(menuItem(DELETE_BRANCH)).toBeUndefined()
  await click(menuItem(`Close ${NOUN}`))
  expect(writes).toHaveLength(0)
  await click(dialogButton(`Close ${NOUN}`))
  await openMenu(REQUEST_ACTIONS)
  expect(menuItem(`Close ${NOUN}`)).toBeUndefined()
  await click(menuItem(`${DELETE_BRANCH} ${DETAIL.head_ref}`))
  expect(dialog()?.textContent).toContain(deleteBranchTitle(DETAIL.head_ref))
  expect(dialog()?.textContent).toContain(deleteBranchDetail(DETAIL.head_ref, REPO))
  expect(writes).toHaveLength(1)
  await click(dialogButton(DELETE_BRANCH))
  expect(writes[1]?.method).toBe("DELETE")
  expect(writes[1]?.query.get("expected_head_sha")).toBe(DETAIL.head_sha)
  expect(hasToast(BRANCH_DELETED)).toBe(true)
  expect(labelled(REQUEST_ACTIONS)).toBeNull()
})

test("auto-merge uses repository methods, remembers the method, and can be disabled", async () => {
  rememberMethod(TAB, "squash")
  const { writes } = await setup({ detail: { auto_merge_allowed: true, checks: "pending", merge_methods: ["rebase", "squash"] } })
  expect(field("Merge method").value).toBe("squash")
  expect([...field("Merge method").options].map(option => option.value)).toEqual(["rebase", "squash"])
  await click(exact("Enable auto-merge"))
  expect(writes[0]?.body).toEqual({ method: "squash", expected_head_sha: DETAIL.head_sha })
  expect(exact("Auto-merge (squash and merge)")).toBeDefined()
  expect(hasToast(AUTO_MERGE_ENABLED)).toBe(true)
  expect(lastMethod(TAB)).toBe("squash")
  await openMenu("Merge options")
  expect(menuItem("Merge now")).toBeDefined()
  await click(menuItem("Disable auto-merge"))
  expect(writes[1]?.body).toEqual({ method: null, expected_head_sha: DETAIL.head_sha })
  expect(hasToast(AUTO_MERGE_DISABLED)).toBe(true)
})

test("merge queues cannot merge directly even with passing checks", async () => {
  const { writes } = await setup({ detail: { merge_queue: true, checks: "success" } })
  expect(exact(`Merge ${NOUN}`)).toBeUndefined()
  await openMenu("Merge options")
  expect(menuItem("Merge now")).toBeUndefined()
  await click(menuItem("Enable auto-merge"))
  expect(writes[0]?.path).toEndWith("/auto-merge")
})

test("auto-merge cannot be enabled without the viewer permission", async () => {
  await setup({ detail: { auto_merge_allowed: true, checks: "pending", viewer: DETAIL.viewer } })
  expect(exact("Enable auto-merge").disabled).toBe(true)
})

test("an armed auto-merge can still be disabled after a conflict or method removal", async () => {
  const { writes } = await setup({ detail: { auto_merge: { method: "squash", enabled_by: null }, mergeable: "conflicted", merge_methods: [] } })
  expect(exact("Resolve conflicts before merging").disabled).toBe(true)
  await openMenu("Merge options")
  expect(menuItem("Merge now")).toBeUndefined()
  await click(menuItem("Disable auto-merge"))
  expect(writes[0]?.body).toEqual({ method: null, expected_head_sha: DETAIL.head_sha })
})

test("revert is confirmed and the success action opens the returned request", async () => {
  const { writes, store } = await setup({ detail: { state: "merged" } })
  await openMenu(REQUEST_ACTIONS)
  await click(menuItem(REVERT_CHANGES))
  expect(writes).toHaveLength(0)
  await click(dialogButton(REVERT))
  expect(writes[0]?.path).toEndWith("/revert")
  const notice = toast.getHistory().slice(toastStart).find(item => "title" in item && item.title === `Revert ${NOUN} opened`)!
  const action = "action" in notice ? notice.action : null
  expect(action && typeof action === "object" && "onClick" in action).toBe(true)
  if (action && typeof action === "object" && "onClick" in action) await act(async () => { action.onClick(new MouseEvent("click") as unknown as ReactMouseEvent<HTMLButtonElement>) })
  expect(store.getState().center.tabs[tabId({ ...TAB, number: REVERT_NUMBER })]).toBeDefined()
})

test("action-required checks show approval count, confirm and send the expected head", async () => {
  const { writes } = await setup({ checks: [CHECK, { ...CHECK, name: "Build" }] })
  expect(document.body.textContent).toContain("2 workflows awaiting approval")
  await click(exact(APPROVE_WORKFLOWS))
  expect(writes).toHaveLength(0)
  await click(exact("Confirm approve?"))
  expect(writes[0]?.body).toEqual({ expected_head_sha: DETAIL.head_sha })
  expect(hasToast(WORKFLOWS_APPROVED)).toBe(true)
})

test("a branch conflict shows the error and does not claim success", async () => {
  const { reads } = await setup({ detail: { behind_by: 2 }, write: () => Response.json({ reason: "conflict", error: FAILURE, retry_at: null }, { status: 409 }) })
  const before = reads.length
  await click(exact("Update branch"))
  expect(document.querySelector('[role="alert"]')?.textContent).toBe(FAILURE)
  expect(hasToast(BRANCH_UPDATED)).toBe(false)
  expect(reads.length).toBeGreaterThan(before)
})

test("review verdicts constrain saved drafts as well as the select options", async () => {
  const { store, writes } = await setup({ detail: { verdicts: ["approve", "comment"] } })
  await act(async () => { store.getState().setReviewDraft(tabId(TAB), { verdict: "request_changes", body: "Please review", comments: [] }) })
  expect([...field("Verdict").options].map(option => option.value)).toEqual(["approve", "comment"])
  expect(field("Verdict").value).toBe("comment")
  await act(async () => { exact("Submit review").form!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })) })
  expect(writes[0]?.body.verdict).toBe("comment")
})

test("empty verdicts and checks without action-required status offer no writes", async () => {
  await setup({ detail: { verdicts: [] }, checks: [{ ...CHECK, conclusion: "success" }] })
  expect(exact("Submit review").disabled).toBe(true)
  expect(exact(APPROVE_WORKFLOWS)).toBeUndefined()
})

async function listSetup(refuse = false, capabilities = CAPS) {
  const writes: number[] = []
  const actions: { path: string; body: Record<string, unknown> }[] = []
  const rows = [1, 2, 3].map(number => ({ ...DETAIL, number, draft: number === 2, state: number === 3 ? "closed" as const : "open" as const }))
  await mount(<ChangeRequestList host={HOST} repo={REPO} capabilities={capabilities} />, async (path, init) => {
    const url = new URL(path, "http://localhost")
    const number = Number(url.pathname.split("/").at(init?.method ? -2 : -1))
    if (init?.method) { writes.push(number); actions.push({ path: url.pathname, body: JSON.parse(String(init.body)) }); return new Response(null, { status: 204 }) }
    if (Number.isFinite(number)) return Response.json({ ...rows.find(row => row.number === number), permissions: { ...DETAIL.permissions, close: !refuse || number !== 2 } })
    return Response.json({ items: rows, next_cursor: null })
  })
  const row = (number: number) => [...document.querySelectorAll<HTMLLIElement>("li")].find(row => row.textContent?.includes(`#${number} `))!
  const close = (number: number) => [...row(number).querySelectorAll<HTMLButtonElement>("button")].find(button => button.textContent === "Close")!
  return { writes, actions, row, close }
}

test("Shift alone reveals state-specific row actions and Escape cancels a sweep", async () => {
  const { writes, row, close } = await listSetup()
  expect(exact("Close")).toBeUndefined()
  await key(document.body, "Shift", { shiftKey: true, ctrlKey: true })
  expect(exact("Close")).toBeUndefined()
  await key(document.body, "Shift", { shiftKey: true })
  expect(row(1).textContent).toContain("Merge")
  expect(row(2).textContent).toContain("Ready for review")
  expect(row(3).textContent).toContain("Reopen")
  await pointer(close(1), "pointerdown")
  await pointer(row(2), "pointerover")
  expect(document.body.textContent).toContain("2 selected to close")
  await key(document.body, "Escape")
  await pointer(document.body, "pointerup")
  expect(writes).toEqual([])
})

test.each([false, true])("sweep release closes visited rows with permission checks, partial=%s", async refuse => {
  const { writes, row, close } = await listSetup(refuse)
  await key(document.body, "Shift", { shiftKey: true })
  await pointer(close(1), "pointerdown")
  await pointer(row(2), "pointerover")
  await pointer(row(3), "pointerover")
  expect(writes).toEqual([])
  await pointer(document.body, "pointerup")
  expect(writes).toEqual(refuse ? [1] : [1, 2])
  expect(hasToast(refuse ? `Closed 1 of 2 ${NOUN}s` : `Closed 2 ${NOUN}s`)).toBe(true)
})

test("row merge confirms before writing and ready/reopen read current permissions", async () => {
  const { writes, actions } = await listSetup()
  await key(document.body, "Shift", { shiftKey: true })
  await click(exact("Merge"))
  expect(writes).toHaveLength(0)
  await click(exact("Confirm merge?"))
  expect(actions[0]).toEqual({ path: "/api/integrations/change-requests/1/merge", body: { method: "merge", title: null, message: null, expected_head_sha: DETAIL.head_sha } })
  await click(exact("Ready for review"))
  expect(actions[1]?.body).toEqual({ state: "ready" })
  await click(exact("Reopen"))
  expect(actions[2]?.body).toEqual({ state: "open" })
})

test("row quick actions stay hidden without the change-request capability", async () => {
  await listSetup(false, { ...CAPS, change_requests: false })
  await key(document.body, "Shift", { shiftKey: true })
  for (const label of ["Close", "Merge", "Ready for review", "Reopen"]) expect(exact(label)).toBeUndefined()
})
