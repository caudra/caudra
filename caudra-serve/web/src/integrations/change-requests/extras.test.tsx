import { afterEach, beforeEach, expect, spyOn, test } from "bun:test"
import { act } from "react"
import { toast } from "sonner"
import { toastsFromNow } from "#web/test/toasts"
import { tabId } from "@/center/model"
import HtmlMarkdown, { TOGGLE_TASK } from "#web/chat/html-markdown"
import { CANCELLED_LABEL, DOING_LABEL } from "#web/chat/task-states"
import { button, cleanup, click, CONNECTION, DESCRIPTOR, DETAIL, HOST, mount, REPO, TIME } from "../testing"
import type { Capabilities, ChangeRequestDetail, Comment, Participant, ReactionGroup } from "@/integrations/schema"
import { COMMENT_DELETE_FAILED, COMMENT_SAVE_FAILED, DESCRIPTION_FAILED, TITLE_FAILED } from "./editing"
import { VIEWED_BATCH_MS } from "./extras-model"
import { REACTION_FAILED } from "./reactions"
import ChangeRequestTab from "./tab"
import { CONFIRM_MS, useInlineConfirm } from "./use-inline-confirm"
import { VIEWED_FAILED } from "./use-viewed"

const TAB = { kind: "change-request" as const, host: HOST, repo: REPO, number: DETAIL.number }
const OWN: Comment = { id: "own", author: CONNECTION.account, body: "Original comment", created_at: TIME, updated_at: TIME, url: null, can_edit: true, reactions: [] }
const GROUP: ReactionGroup = { reaction: "heart", count: 2, viewer_reacted: false, users: ["ada", "grace"] }
const PERSON: Participant = { login: "grace", name: "Grace Hopper", team: false }
const LABEL = { name: "bug", color: "ff0000", description: null }
const CAPS: Partial<Capabilities> = { reactions: true, edit_comments: true, delete_comments: true, edit_change_requests: true, reviewers: true, labels: true, viewed_files: "host" }
const PATHS = ["a.ts", "b.ts", "c.ts"]
const NEW_TITLE = "A new title"
const NEW_BODY = "A new description"
const FAILURE = "The service refused this change"
type Mutation = { path: string; method: string; body: Record<string, unknown> }
const timers: (() => void)[] = []
let shown = toastsFromNow()

beforeEach(() => { shown = toastsFromNow() })
afterEach(() => { cleanup(); toast.dismiss(); for (const restore of timers.splice(0)) restore() })

async function setup(options: { capabilities?: Partial<Capabilities>; detail?: Partial<ChangeRequestDetail>; truncated?: boolean; write?: (mutation: Mutation) => Promise<Response> | Response } = {}) {
  let detail: ChangeRequestDetail = { ...DETAIL, viewer: { ...DETAIL.viewer, can_update: true, can_merge: true, can_triage: true }, reactions: [GROUP], comments_list: [OWN], ...options.detail }
  const writes: Mutation[] = []
  const reads: string[] = []
  const mounted = await mount(<ChangeRequestTab id={tabId(TAB)} tab={TAB} />, async (path, init) => {
    const url = new URL(path, "http://localhost")
    if (init?.method && init.method !== "GET") {
      const mutation = { path: url.pathname, method: init.method, body: init.body ? JSON.parse(String(init.body)) : {} }
      writes.push(mutation)
      if (options.write) return options.write(mutation)
      if (url.pathname.endsWith(`/comments/${OWN.id}`) && init.method === "PATCH") return Response.json({ ...OWN, body: mutation.body.body })
      if (url.pathname.endsWith(String(TAB.number))) detail = { ...detail, ...(typeof mutation.body.title === "string" ? { title: mutation.body.title } : {}), ...(typeof mutation.body.body === "string" ? { body: mutation.body.body } : {}) }
      return new Response(null, { status: 204 })
    }
    reads.push(path)
    if (path === "/api/integrations") return Response.json({ integrations: [{ ...DESCRIPTOR, capabilities: { ...DESCRIPTOR.capabilities, ...CAPS, ...options.capabilities } }], connections: [CONNECTION] })
    if (url.pathname.endsWith("/threads")) return Response.json({ items: [] })
    if (url.pathname.endsWith("/reviewer-candidates")) return Response.json({ items: [PERSON], truncated: options.truncated ?? false })
    if (url.pathname.endsWith("/labels")) return Response.json({ items: [LABEL], truncated: options.truncated ?? false })
    if (url.pathname.endsWith("/files")) return Response.json({ items: PATHS.map(path => ({ path, previous_path: null, status: "modified", additions: 1, deletions: 0, binary: false, revision: "one" })), truncated: false })
    if (url.pathname.endsWith("/file")) return Response.json({ path: url.searchParams.get("path"), old: "", new: "content", binary: false, too_large: false })
    if (url.pathname.endsWith("/viewed")) return Response.json({ items: PATHS.map((path, index) => ({ path, state: index === 1 ? "dismissed" : "unviewed" })) })
    return Response.json(detail)
  })
  return { ...mounted, writes, reads, setDetail: (next: Partial<ChangeRequestDetail>) => { detail = { ...detail, ...next } } }
}

const labelled = <T extends HTMLElement = HTMLButtonElement>(label: string) => document.querySelector<T>(`[aria-label="${label}"]`)!
const option = (name: string) => [...document.querySelectorAll<HTMLButtonElement>('[role="option"]')].find(element => element.textContent?.includes(name))!
const focusRead = () => act(async () => { window.dispatchEvent(new Event("focus")) })
const key = (element: HTMLElement, key: string, options: KeyboardEventInit = {}) => act(async () => { element.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true, ...options })) })
async function change(label: string, value: string) {
  const field = labelled<HTMLInputElement | HTMLTextAreaElement>(label)
  await act(async () => {
    Object.getOwnPropertyDescriptor(field instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype, "value")!.set!.call(field, value)
    field.dispatchEvent(new Event("input", { bubbles: true }))
  })
}
function clock(delay: number) {
  const original = globalThis.setTimeout
  const callbacks: (() => void)[] = []
  const ids: ReturnType<typeof setTimeout>[] = []
  const spy = spyOn(globalThis, "setTimeout").mockImplementation(((handler: TimerHandler, timeout?: number, ...args: unknown[]) => {
    if (timeout !== delay || typeof handler !== "function") return original(handler, timeout, ...args)
    const id = original(() => {}, 1_000_000)
    ids.push(id)
    callbacks.push(() => { clearTimeout(id); handler(...args) })
    return id
  }) as typeof setTimeout)
  timers.push(() => { ids.forEach(clearTimeout); spy.mockRestore() })
  return () => act(async () => { callbacks.splice(0).forEach(callback => callback()) })
}
const failed = () => Response.json({ error: FAILURE, reason: "failed", retry_at: null }, { status: 502 })
const hasToast = (text: string) => shown().some(item => "title" in item && item.title === text)

test("extras require descriptor capabilities and keep existing reactions disabled without permission", async () => {
  await setup({ capabilities: Object.fromEntries(Object.keys(CAPS).map(key => [key, key === "viewed_files" ? "none" : false])) })
  for (const label of ["Add a reaction", "Edit title", "Change reviewers", "Change labels"]) expect(labelled(label)).toBeNull()
  expect(button("Edit comment")).toBeUndefined()
  expect(button("Edit description")).toBeUndefined()
  cleanup()
  await setup({ detail: { viewer: DETAIL.viewer, permissions: { ...DETAIL.permissions, comment: false }, comments_list: [{ ...OWN, can_edit: false }] } })
  expect(labelled("Heart, 2").disabled).toBe(true)
  expect(labelled("Add a reaction")).toBeNull()
  expect(labelled("Edit title")).toBeNull()
  expect(labelled("Change reviewers").disabled).toBe(true)
  expect(labelled("Change labels").disabled).toBe(true)
  expect(button("Edit comment")).toBeUndefined()
  expect(button("Delete")).toBeUndefined()
})

test("reactions are optimistic, survive unchanged reads, and drop permanently on a changed server signature", async () => {
  const { writes, setDetail } = await setup()
  await click(labelled("Heart, 2"))
  expect(writes[0]?.body).toEqual({ subject: null, reaction: "heart", on: true })
  expect(labelled("Heart, 3").getAttribute("aria-pressed")).toBe("true")
  await focusRead()
  expect(labelled("Heart, 3")).not.toBeNull()
  setDetail({ reactions: [{ ...GROUP, count: 4 }] })
  await focusRead()
  expect(labelled("Heart, 4")).not.toBeNull()
  setDetail({ reactions: [GROUP] })
  await focusRead()
  expect(labelled("Heart, 2")).not.toBeNull()
})

test("the reaction picker uses the fixed order and failures revert with the specified toast", async () => {
  await setup({ write: failed })
  await click(labelled("Add a reaction"))
  const picker = labelled("Reactions")
  expect([...picker.querySelectorAll("button")].map(button => button.getAttribute("aria-label"))).toEqual(["Thumbs up", "Thumbs down", "Laugh", "Hooray", "Confused", "Heart", "Rocket", "Eyes"])
  await click(labelled("Rocket"))
  expect(labelled("Rocket, 1")).toBeNull()
  expect(hasToast(REACTION_FAILED)).toBe(true)
})

test("comments edit one at a time, keyboard save sends its id, and reviews never offer editing", async () => {
  const { writes } = await setup({ detail: { comments_list: [OWN, { ...OWN, id: "other" }], reviews: [{ id: "review", author: CONNECTION.account, state: "commented", body: "Review body", submitted_at: TIME, reactions: [GROUP] }] } })
  const buttons = [...document.querySelectorAll<HTMLButtonElement>("button")].filter(button => button.textContent === "Edit comment")
  expect(buttons).toHaveLength(2)
  await click(buttons[0]!)
  await click(buttons[1]!)
  expect(document.querySelectorAll('[aria-label="Edit comment"]')).toHaveLength(1)
  await key(labelled("Edit comment"), "Escape")
  await click(button("Edit comment"))
  await change("Edit comment", NEW_BODY)
  await key(labelled("Edit comment"), "Enter", { ctrlKey: true })
  expect(writes[0]).toMatchObject({ path: `/api/integrations/change-requests/${TAB.number}/comments/own`, method: "PATCH", body: { body: NEW_BODY } })
  expect(labelled("Edit comment")).toBeNull()
  expect(document.body.textContent).toContain(NEW_BODY)
})

test.each([false, true])("comment %s failure keeps content and reports the right toast", async remove => {
  const { writes } = await setup({ write: failed })
  if (remove) { await click(button("Delete")); expect(writes).toHaveLength(0); await click(button("Confirm delete?")) }
  else { await click(button("Edit comment")); await change("Edit comment", NEW_BODY); await click(button("Save")) }
  expect(hasToast(remove ? COMMENT_DELETE_FAILED : COMMENT_SAVE_FAILED)).toBe(true)
  expect(remove ? document.body.textContent : labelled<HTMLTextAreaElement>("Edit comment").value).toContain(remove ? OWN.body : NEW_BODY)
})

test("inline confirmation disarms on timeout, blur, outside pointer and Escape", async () => {
  const tick = clock(CONFIRM_MS)
  let calls = 0
  function Confirm() { const { armed, ...props } = useInlineConfirm(() => calls++); return <button {...props}>{armed ? "Confirm delete?" : "Delete"}</button> }
  await mount(<Confirm />, async () => Response.json({}))
  await click(button("Delete")); await tick(); expect(button("Confirm delete?")).toBeUndefined()
  await click(button("Delete")); await key(document.body, "Escape"); expect(button("Confirm delete?")).toBeUndefined()
  await click(button("Delete")); await act(async () => { document.body.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true })) }); expect(button("Confirm delete?")).toBeUndefined()
  await click(button("Delete")); await act(async () => { button("Confirm delete?").dispatchEvent(new FocusEvent("focusout", { bubbles: true })) }); expect(button("Confirm delete?")).toBeUndefined()
  await click(button("Delete")); await click(button("Confirm delete?")); expect(calls).toBe(1)
})

test("reviewers toggle add and withdraw", async () => {
  const { writes } = await setup()
  await click(labelled("Change reviewers"))
  await click(option(PERSON.login))
  expect(writes.at(-1)?.body).toEqual({ add: [{ login: PERSON.login, team: false }], remove: [] })
  expect(hasToast(`Review requested from ${PERSON.login}`)).toBe(true)
  await click(option(PERSON.login))
  expect(writes.at(-1)?.body).toEqual({ add: [], remove: [{ login: PERSON.login, team: false }] })
  expect(hasToast(`Removed review request for ${PERSON.login}`)).toBe(true)
})

test("labels toggle without success toasts", async () => {
  const { writes } = await setup()
  await click(labelled("Change labels"))
  const toggleToasts = toastsFromNow()
  await click(option(LABEL.name))
  expect(writes.at(-1)?.body).toEqual({ add: [LABEL.name], remove: [] })
  await click(option(LABEL.name))
  expect(writes.at(-1)?.body).toEqual({ add: [], remove: [LABEL.name] })
  expect(toggleToasts()).toEqual([])
})

test("applied labels missing from the repository page stay first and can be removed", async () => {
  const applied = { name: "enhancement", color: "0000ff", description: null }
  const { writes } = await setup({ detail: { labels: [applied] } })
  await click(labelled("Change labels"))
  expect([...document.querySelectorAll('[role="option"]')].map(row => row.textContent)).toEqual([applied.name, LABEL.name])
  expect(option(applied.name).getAttribute("aria-selected")).toBe("true")
  await click(option(applied.name))
  expect(writes.at(-1)?.body).toEqual({ add: [], remove: [applied.name] })
})

test.each(["reviewer", "label"])("a failed %s write leaves selection alone", async kind => {
  const { writes } = await setup({ write: failed })
  await click(labelled(kind === "reviewer" ? "Change reviewers" : "Change labels"))
  const row = option(kind === "reviewer" ? PERSON.login : LABEL.name)
  await click(row)
  expect(writes).toHaveLength(1)
  expect(row.getAttribute("aria-selected")).toBe("false")
  expect(hasToast(kind === "reviewer" ? `Could not request a review from ${PERSON.login}` : `Could not add label ${LABEL.name}`)).toBe(true)
})

test("author edit permission alone does not grant reviewer write access", async () => {
  await setup({ detail: { viewer: { ...DETAIL.viewer, can_update: true, is_author: true } } })
  expect(labelled("Change reviewers").disabled).toBe(true)
  expect(labelled("Edit title").disabled).toBe(false)
})

test.each([false, true])("reviewer search calls the host only when truncated=%s", async truncated => {
  const tick = clock(250)
  const { reads } = await setup({ truncated })
  await click(labelled("Change reviewers"))
  await change("Search people with access", "grace")
  await tick()
  const queries = reads.filter(path => path.includes("reviewer-candidates")).map(path => new URL(path, "http://localhost").searchParams.get("query"))
  expect(queries).toEqual(truncated ? ["", "grace"] : [""])
})

test("title and description edits use separate fields and ignore repeat and composition", async () => {
  const { writes } = await setup()
  await click(labelled("Edit title"))
  await change("Title", " ")
  await key(labelled("Title"), "Enter")
  expect(writes).toHaveLength(0)
  await click(labelled("Edit title")); await change("Title", NEW_TITLE); await key(labelled("Title"), "Enter")
  expect(writes.at(-1)?.body).toEqual({ title: NEW_TITLE, body: null })
  await click(button("Edit description")); await change("Description", NEW_BODY)
  await key(labelled("Description"), "Enter", { ctrlKey: true, isComposing: true })
  await key(labelled("Description"), "Enter", { ctrlKey: true, repeat: true })
  expect(writes).toHaveLength(1)
  await click(button("Preview")); expect(document.body.textContent).toContain(NEW_BODY)
  await click(button("Write")); await key(labelled("Description"), "Enter", { metaKey: true })
  expect(writes.at(-1)?.body).toEqual({ title: null, body: NEW_BODY })
})

test.each(["title", "description"])("%s failures keep the editor open", async field => {
  await setup({ write: failed })
  if (field === "title") { await click(labelled("Edit title")); await change("Title", NEW_TITLE); await key(labelled("Title"), "Enter") }
  else { await click(button("Edit description")); await change("Description", NEW_BODY); await click(button("Save")) }
  expect(hasToast(field === "title" ? TITLE_FAILED : DESCRIPTION_FAILED)).toBe(true)
  expect(labelled(field === "title" ? "Title" : "Description")).not.toBeNull()
})

test("rendered task checkboxes map nested and repeated tasks to source offsets and exclude code fences", async () => {
  const text = "\\(math\\)\n\n```md\n- [ ] example\n```\n\n- [ ] same\n  - [x] same\n- [ ] same\n"
  const offsets: number[] = []
  await mount(<HtmlMarkdown text={text} prefix="task" onTaskToggle={offset => offsets.push(offset)} />, async () => Response.json({}))
  const inputs = [...document.querySelectorAll<HTMLInputElement>('input[type="checkbox"]')]
  expect(inputs).toHaveLength(3)
  expect(inputs.every(input => !input.disabled)).toBe(true)
  for (const input of inputs) await click(input)
  expect(offsets).toEqual([text.indexOf("[ ] same"), text.indexOf("[x] same"), text.lastIndexOf("[ ] same")])
})

test("doing and cancelled tasks show their state and never toggle, while open and done ones keep their offsets", async () => {
  const text = "- [o] doing\n- [ ] open\n  - [-] cancelled\n- [x] done\n"
  const offsets: number[] = []
  await mount(<HtmlMarkdown text={text} prefix="task" onTaskToggle={offset => offsets.push(offset)} />, async () => Response.json({}))
  const inputs = [...document.querySelectorAll<HTMLInputElement>('input[type="checkbox"]')]
  expect(inputs.map(input => [input.indeterminate, input.disabled, input.getAttribute("aria-label")])).toEqual([
    [true, true, DOING_LABEL], [false, false, TOGGLE_TASK], [false, true, CANCELLED_LABEL], [false, false, TOGGLE_TASK],
  ])
  for (const input of inputs) await click(input)
  expect(offsets).toEqual([text.indexOf("[ ] open"), text.indexOf("[x] done")])
})

test("description tasks save through the edit pipeline", async () => {
  const body = "- [ ] first\n  - [x] nested\n"
  const { writes } = await setup({ detail: { body } })
  await click(document.querySelector<HTMLInputElement>('input[type="checkbox"]')!)
  expect(writes.at(-1)?.body).toEqual({ title: null, body: "- [x] first\n  - [x] nested\n" })
})

test("description task drafts survive reads during save and yield to the first read after it finishes", async () => {
  let finish!: (response: Response) => void
  const pending = new Promise<Response>(resolve => { finish = resolve })
  const body = "- [ ] first\n"
  const { setDetail } = await setup({ detail: { body }, write: () => pending })
  await click(document.querySelector<HTMLInputElement>('input[type="checkbox"]')!)
  await focusRead()
  expect(document.querySelector<HTMLInputElement>('input[type="checkbox"]')!.checked).toBe(true)
  setDetail({ body: "An authoritative read" })
  await act(async () => { finish(new Response(null, { status: 204 })) })
  expect(document.body.textContent).toContain("An authoritative read")
  expect(document.querySelector('input[type="checkbox"]')).toBeNull()
})

test("viewed capability none never reads or displays viewed marks", async () => {
  const { reads } = await setup({ capabilities: { viewed_files: "none" } })
  await click(button("Files"))
  expect(labelled(`Viewed ${PATHS[0]}`)).toBeNull()
  expect(reads.some(path => path.includes("/viewed?"))).toBe(false)
})

test("a newer viewed toggle survives an earlier batch failure", async () => {
  const tick = clock(VIEWED_BATCH_MS)
  let finish!: (response: Response) => void
  const pending = new Promise<Response>(resolve => { finish = resolve })
  let count = 0
  const { writes } = await setup({ write: () => ++count === 1 ? pending : new Response(null, { status: 204 }) })
  await click(button("Files"))
  await click(labelled(`Viewed ${PATHS[0]}`))
  await tick()
  await click(labelled(`Viewed ${PATHS[0]}`))
  await act(async () => { finish(failed()) })
  expect(document.body.textContent).toContain("0 / 3 viewed")
  await tick()
  expect(writes.map(write => write.body)).toEqual([{ paths: [PATHS[0]], viewed: true }, { paths: [PATHS[0]], viewed: false }])
})

test.each([false, true])("viewed batches ranges, collapses files and reverts on failure=%s", async fail => {
  const tick = clock(VIEWED_BATCH_MS)
  const { writes } = await setup(fail ? { write: failed } : {})
  await click(button("Files"))
  expect(document.body.textContent).toContain("Changed")
  await click(button(PATHS[0]!))
  expect(button(PATHS[0]!).getAttribute("aria-expanded")).toBe("true")
  await click(labelled(`Viewed ${PATHS[0]}`))
  await act(async () => { labelled(`Viewed ${PATHS[2]}`).dispatchEvent(new MouseEvent("click", { bubbles: true, shiftKey: true })) })
  expect(document.body.textContent).toContain("3 / 3 viewed")
  expect(button(PATHS[0]!).getAttribute("aria-expanded")).toBe("false")
  expect(writes).toHaveLength(0)
  await tick()
  expect(writes.at(-1)?.body).toEqual({ paths: PATHS, viewed: true })
  expect(document.body.textContent).toContain(fail ? "0 / 3 viewed" : "3 / 3 viewed")
  expect(hasToast(VIEWED_FAILED)).toBe(fail)
})

test.each([["heading", () => button(PATHS[1]!)], ["box", () => labelled(`Viewed ${PATHS[1]}`)]] as const)("a file folded by its %s stays in sight", async (_, control) => {
  const scrolled: string[] = []
  const spy = spyOn(Element.prototype, "scrollIntoView").mockImplementation(function (this: Element) { scrolled.push(this.textContent ?? "") })
  timers.push(() => spy.mockRestore())
  await setup()
  await click(button("Files"))
  await click(button(PATHS[1]!))
  expect(scrolled).toEqual([])
  await click(control())
  expect(scrolled.map(text => PATHS.filter(path => text.includes(path)))).toEqual([[PATHS[1]!]])
})
