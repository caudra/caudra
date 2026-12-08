import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { toast } from "sonner"
import { tabId } from "@/center/model"
import { undoHistory } from "@/lib/undo"
import type { Capabilities, ChangedFile, ChangeRequestDetail, Check, Thread } from "@/integrations/schema"
import { button, cleanup, click, CONNECTION, DESCRIPTOR, DETAIL, HOST, LATER, mount, REPO, TIME } from "../testing"
import { checkText, requestText, textAttachment, threadText } from "./add-to-session"
import { REQUEST_ACTIONS, CONVERT_TO_DRAFT } from "./branch-actions"
import { LARGE_DIFF } from "./files"
import { mergeWarning } from "./merge"
import { DRAFT_DISCARDED, PendingComment, ReviewForm } from "./review"
import ChangeRequestTab from "./tab"
import { ADD_TO_SESSION } from "#web/sessions/send-to-session"
import { ADD_TO_TARGET, listTarget } from "#web/test/send-target"

const TAB = { kind: "change-request" as const, host: HOST, repo: REPO, number: DETAIL.number }
const TAB_ID = tabId(TAB)
const PATH = "src/new.ts"
const OLD_PATH = "src/old.ts"
const BODY = "Check the reconnect path."
const MARKDOWN_BODY = "## Reconnect\n\nCheck **this path** and `resume()`.\n\n<details><summary>Details</summary>Keep the session.</details>\n\n- [ ] Add coverage"
const SUMMARY = "Please address the reconnect case."
const COMMIT_TITLE = "Fix reconnection"
const COMMIT_MESSAGE = "Keep the session alive."
const CONFLICT = "The head changed. Reload before merging."
const REFUSED = "The service refused this review."
const RANGE_HINT = "Shift-click another line on this side to select a range."
const SESSION = "review-session"
const COMMENT = { id: "comment", author: CONNECTION.account, body: BODY, created_at: TIME, updated_at: TIME, url: null, can_edit: false, reactions: [] }
const THREAD: Thread = { id: "thread/one", path: PATH, line: 2, start_line: null, side: "new", resolved: false, outdated: false, can_resolve: true, can_reply: true, comments: [COMMENT] }
const FILE: ChangedFile = { path: PATH, previous_path: OLD_PATH, status: "renamed", additions: 1, deletions: 1, binary: false, revision: null }
const CHECK: Check = { name: "Build", status: "completed", conclusion: "failure", url: `https://${HOST}/checks/1`, started_at: TIME, completed_at: LATER, summary: "Compilation failed." }
type Mutation = { path: string; method: string; body: Record<string, unknown> }

afterEach(() => { cleanup(); toast.dismiss() })

async function setup(options: {
  capabilities?: Partial<Capabilities>
  permissions?: Partial<ChangeRequestDetail["permissions"]>
  detail?: Partial<ChangeRequestDetail>
  threads?: Thread[]
  files?: ChangedFile[]
  tooLarge?: boolean
  write?: (request: Mutation) => Response | Promise<Response> | undefined
} = {}) {
  let detail = { ...DETAIL, ...options.detail, permissions: { ...DETAIL.permissions, ...options.permissions } }
  let threads = options.threads ?? [THREAD]
  const reads: string[] = []
  const writes: Mutation[] = []
  const mounted = await mount(<ChangeRequestTab id={TAB_ID} tab={TAB} />, async (path, init) => {
    const url = new URL(path, "http://localhost")
    if (init?.method && init.method !== "GET") {
      const mutation = { path, method: init.method, body: JSON.parse(String(init.body)) }
      writes.push(mutation)
      const reply = options.write?.(mutation)
      if (reply) return reply
      if (url.pathname.endsWith("/reviews")) return Response.json({ id: "review", author: CONNECTION.account, state: "commented", body: mutation.body.body, submitted_at: LATER })
      if (url.pathname.endsWith("/comments") || url.pathname.endsWith("/replies")) return Response.json({ ...COMMENT, body: mutation.body.body })
      if (url.pathname.endsWith("/resolved")) threads = threads.map(thread => ({ ...thread, resolved: mutation.body.resolved === true }))
      if (url.pathname.endsWith("/state")) detail = { ...detail, ...(mutation.body.state === "draft" || mutation.body.state === "ready" ? { draft: mutation.body.state === "draft" } : { state: mutation.body.state === "open" ? "open" : "closed" }) }
      return new Response(null, { status: 204 })
    }
    reads.push(path)
    if (path === "/api/integrations") return Response.json({ integrations: [{ ...DESCRIPTOR, capabilities: { ...DESCRIPTOR.capabilities, ...options.capabilities } }], connections: [CONNECTION] })
    if (url.pathname.endsWith("/threads")) return Response.json({ items: threads })
    if (url.pathname.endsWith("/files")) return Response.json({ items: options.files ?? [FILE], truncated: false })
    if (url.pathname.endsWith("/file")) return Response.json({ path: url.searchParams.get("path"), old: "const old = 1\nkeep()\nfinish()\n", new: "const next = 2\nkeep()\nfinish()\n", binary: false, too_large: options.tooLarge ?? false })
    if (url.pathname.endsWith("/checks")) return Response.json({ items: [CHECK] })
    return Response.json(detail)
  })
  await act(async () => listTarget(mounted.store, SESSION))
  return { ...mounted, reads, writes }
}

const field = (label: string) => {
  const element = [...document.querySelectorAll<HTMLLabelElement>("label")].find(element => element.textContent === label)!
  return document.getElementById(element.htmlFor) as HTMLInputElement | HTMLTextAreaElement | HTMLSelectElement
}
async function change(element: HTMLInputElement | HTMLTextAreaElement | HTMLSelectElement, value: string) {
  await act(async () => {
    const prototype = element instanceof HTMLSelectElement ? HTMLSelectElement.prototype : element instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype
    Object.getOwnPropertyDescriptor(prototype, "value")!.set!.call(element, value)
    element.dispatchEvent(new Event(element instanceof HTMLSelectElement ? "change" : "input", { bubbles: true }))
  })
}
const menuItem = (label: string) => [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find(item => item.textContent === label)!
const openActions = () => act(async () => { document.querySelector(`[aria-label="${REQUEST_ACTIONS}"]`)!.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })) })
const confirm = (label: string) => [...document.querySelectorAll<HTMLButtonElement>('[role="alertdialog"] button')].find(button => button.textContent === label)!
const submit = (button: HTMLButtonElement) => act(async () => { button.form!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })) })
const showFile = async () => { await click(button("Files")); await click(button(PATH)) }
const lineButton = (side: "old" | "new", line: number) => document.querySelector<HTMLButtonElement>(`[aria-label="Comment on line ${line} (${side} side)"]`)!
const selectLine = (side: "old" | "new", line: number, extend = false) => act(async () => { lineButton(side, line).dispatchEvent(new MouseEvent("click", { bubbles: true, shiftKey: extend })) })

test.each(["capability", "permission"])("write controls stay hidden without the %s", async gate => {
  await setup(gate === "capability" ? { capabilities: { review: false, merge_methods: [], drafts: false, change_requests: false, resolve_threads: false } }
    : { permissions: { comment: false, review: false, merge: false, close: false, resolve: false } })
  expect(button("Post comment")).toBeUndefined()
  expect(button("Submit review")).toBeUndefined()
  expect(button("Merge pull request")).toBeUndefined()
  expect(button("Close pull request")).toBeUndefined()
  expect(button("Convert to draft")).toBeUndefined()
  await showFile()
  expect(button("Add draft comment")).toBeUndefined()
  expect(button("Reply")).toBeUndefined()
  expect(button("Resolve thread")).toBeUndefined()
})

test("conversation writes refresh the detail and review threads", async () => {
  const { reads, writes } = await setup()
  const before = reads.length
  await change(field("Conversation comment"), BODY)
  await submit(button("Post comment"))
  expect(writes[0]).toEqual({ path: `/api/integrations/change-requests/${DETAIL.number}/comments?host=${HOST}&repo=team%2Fproject`, method: "POST", body: { body: BODY } })
  expect(reads.slice(before).some(path => path.includes("/threads?"))).toBe(true)
  expect(reads.slice(before).some(path => path.includes(`/${DETAIL.number}?`))).toBe(true)
  expect(field("Conversation comment").value).toBe("")
})

test("draft comments survive section changes, support undo, and submit as one review", async () => {
  const { store, writes } = await setup()
  const otherId = tabId({ ...TAB, number: TAB.number + 1 })
  act(() => store.getState().setReviewDraft(otherId, { verdict: "approve", body: SUMMARY, comments: [] }))
  await showFile()
  await selectLine("old", 2)
  await selectLine("old", 3, true)
  await change(field("Comment"), BODY)
  await submit(button("Add draft comment"))
  expect(writes).toHaveLength(0)
  expect(store.getState().reviewDrafts[TAB_ID]?.comments).toHaveLength(1)
  expect(document.querySelector('.dv [data-draft-id]')?.textContent).toContain(BODY)
  await click(button("Conversation"))
  await change(field("Verdict"), "request_changes")
  await change(field("Review summary"), SUMMARY)
  await click(button("Discard draft"))
  expect(store.getState().reviewDrafts[TAB_ID]?.comments).toHaveLength(0)
  expect(toast.getHistory().some(item => "title" in item && item.title === DRAFT_DISCARDED)).toBe(true)
  await act(async () => { await undoHistory.undo() })
  expect(store.getState().reviewDrafts[TAB_ID]?.comments).toHaveLength(1)
  await submit(button("Submit review"))
  expect(writes[0]?.body).toEqual({ verdict: "request_changes", body: SUMMARY, comments: [{ path: PATH, line: 3, start_line: 2, side: "old", body: BODY }] })
  expect(store.getState().reviewDrafts[TAB_ID]).toBeUndefined()
  expect(store.getState().reviewDrafts[otherId]?.body).toBe(SUMMARY)
})

test("pending line comments and review drafts render document Markdown", async () => {
  await import("#web/chat/html-markdown")
  const comment = { id: "draft", path: PATH, side: "new" as const, line: 2, start_line: null, body: MARKDOWN_BODY }
  const { store } = await mount(<><PendingComment comment={comment} /><ReviewForm tabId={TAB_ID} request={TAB} write={{ busy: false, run: async () => true }} /></>, async () => Response.json({}))
  await act(async () => { store.getState().setReviewDraft(TAB_ID, { verdict: "comment", body: "", comments: [comment] }) })
  const pending = document.querySelector("[data-draft-id]")!
  const review = button("Submit review").form!
  for (const container of [pending, review]) {
    const markdown = container.querySelector('[data-density="document"]')!
    expect(markdown).not.toBeNull()
    expect(markdown.querySelector("h2")?.textContent).toBe("Reconnect")
    expect(markdown.querySelector("strong")?.textContent).toBe("this path")
    expect(markdown.querySelector("code")?.textContent).toBe("resume()")
    expect(markdown.querySelector("details summary")?.textContent).toBe("Details")
    expect(markdown.querySelector<HTMLInputElement>('input[type="checkbox"]')?.disabled).toBe(true)
  }
  expect(store.getState().reviewDrafts[TAB_ID]?.comments[0]?.body).toBe(MARKDOWN_BODY)
})

test("a reversed range is normalized and switching sides starts a new range without losing text", async () => {
  const { store } = await setup()
  await showFile()
  await selectLine("new", 3)
  await change(field("Comment"), BODY)
  await selectLine("new", 1, true)
  expect(button("Add draft comment").form?.textContent).toContain(`${PATH}:1-3 (new side)`)
  await selectLine("old", 2, true)
  expect(field("Comment").value).toBe(BODY)
  await submit(button("Add draft comment"))
  expect(store.getState().reviewDrafts[TAB_ID]?.comments).toMatchObject([{ line: 2, start_line: null, side: "old", body: BODY }])
})

test.each([
  [false, "old"], [false, "new"], [true, "old"], [true, "new"],
] as const)("gutter shift-click follows comment_ranges=%p on the %s side", async (comment_ranges, side) => {
  const { store, writes } = await setup({ capabilities: { comment_ranges } })
  await showFile()
  await selectLine(side, 3)
  await change(field("Comment"), BODY)
  await selectLine(side, 1, true)
  const form = button("Add draft comment").form!
  expect(form.textContent?.includes(RANGE_HINT)).toBe(comment_ranges)
  expect(form.textContent).toContain(`${PATH}:${comment_ranges ? "1-3" : "1"} (${side} side)`)
  expect(field("Comment").value).toBe(BODY)
  await submit(button("Add draft comment"))
  const comment = { path: PATH, side, line: comment_ranges ? 3 : 1, start_line: comment_ranges ? 1 : null, body: BODY }
  expect(store.getState().reviewDrafts[TAB_ID]?.comments).toMatchObject([comment])
  await click(button("Conversation"))
  await submit(button("Submit review"))
  expect(writes[0]?.body).toEqual({ verdict: "comment", body: "", comments: [comment] })
})

test("current threads sit at their line while outdated and missing lines stay below the diff", async () => {
  await setup({ threads: [THREAD, { ...THREAD, id: "outdated", outdated: true }, { ...THREAD, id: "missing", line: 99 }] })
  await showFile()
  const inline = document.querySelector('[data-line-widget="thread/one"]')!
  expect(inline.getAttribute("data-side")).toBe("new")
  expect(inline.getAttribute("data-line")).toBe("2")
  expect(inline.querySelector("details")?.dataset.threadId).toBe(THREAD.id)
  for (const id of ["outdated", "missing"]) expect(document.querySelector(`[data-thread-id="${id}"]`)?.closest(".dv")).toBeNull()
})

test("failed review keeps its draft and disables duplicate submits while pending", async () => {
  let finish!: (response: Response) => void
  const { store, writes } = await setup({ write: () => new Promise<Response>(resolve => { finish = resolve }) })
  await change(field("Review summary"), SUMMARY)
  await submit(button("Submit review"))
  expect(button("Submit review").disabled).toBe(true)
  await submit(button("Submit review"))
  expect(writes).toHaveLength(1)
  await act(async () => finish(Response.json({ error: REFUSED, reason: "forbidden", retry_at: null }, { status: 403 })))
  expect(document.querySelector('[role="alert"]')?.textContent).toBe(REFUSED)
  expect(store.getState().reviewDrafts[TAB_ID]?.body).toBe(SUMMARY)
  expect(button("Submit review").disabled).toBe(false)
})

test("thread replies and resolve changes use encoded ids and refresh", async () => {
  const { writes, reads } = await setup()
  await showFile()
  await change(field("Reply to thread"), BODY)
  await submit(button("Reply"))
  expect(writes[0]).toEqual({ path: `/api/integrations/change-requests/${DETAIL.number}/threads/thread%2Fone/replies?host=${HOST}&repo=team%2Fproject`, method: "POST", body: { body: BODY } })
  await click(button("Resolve thread"))
  expect(writes[1]?.method).toBe("PUT")
  expect(writes[1]?.path).toContain("/thread%2Fone/resolved?")
  expect(writes[1]?.body).toEqual({ resolved: true })
  await click(button("Unresolve thread"))
  expect(writes[2]?.body).toEqual({ resolved: false })
  expect(reads.filter(path => path.includes("/threads?"))).toHaveLength(4)
})

test.each([[false, false], [false, true], [true, false]])("per-thread reply=%p and resolve=%p leave no empty footer", async (can_reply, can_resolve) => {
  await setup({ threads: [{ ...THREAD, outdated: true, can_reply, can_resolve }] })
  await showFile()
  const thread = document.querySelector("details")!
  expect(thread.open).toBe(false)
  expect(thread.querySelector("summary")?.textContent).toContain("Outdated")
  expect(thread.querySelector("summary")?.textContent).toContain(`${PATH}:2 (new side)`)
  expect(!!button("Reply")).toBe(can_reply)
  expect(!!button("Resolve thread")).toBe(can_resolve)
  const actions = thread.querySelector(`[role="group"][aria-label="${ADD_TO_SESSION}"]`)!.parentElement!
  expect([...actions.children].map(child => child.textContent)).toEqual(can_resolve ? [ADD_TO_TARGET, "Resolve thread"] : [ADD_TO_TARGET])
})

test("file revisions load on expansion and show renames with a real diff", async () => {
  const { reads } = await setup()
  await click(button("Files"))
  expect(reads.some(path => path.includes("/file?"))).toBe(false)
  expect(button(PATH).textContent).toContain(`${OLD_PATH} → ${PATH}`)
  await click(button(PATH))
  expect(reads.filter(path => path.includes("/file?"))).toHaveLength(1)
  expect(document.querySelector(`[aria-label="Diff for ${PATH}"]`)).not.toBeNull()
})

test.each(["binary", "too_large"])("%s revisions do not show a text diff", async kind => {
  const { reads } = await setup({ files: [{ ...FILE, binary: kind === "binary" }], tooLarge: kind === "too_large" })
  await showFile()
  if (kind === "binary") await act(async () => { await import("#web/binary/hex") })
  expect(document.body.textContent).toContain(kind === "binary" ? "Before" : LARGE_DIFF)
  expect(document.querySelector(`[aria-label="Diff for ${PATH}"]`)).toBeNull()
  expect(reads.some(path => path.includes("/file?"))).toBe(true)
})

test("merge confirms the selected method and sends edited text with the loaded head SHA", async () => {
  const { writes } = await setup()
  expect([...field("Merge method").querySelectorAll("option")].map(option => option.value)).toEqual(DESCRIPTOR.capabilities.merge_methods)
  await change(field("Merge method"), "squash")
  await click(button("Merge pull request"))
  await change(field("Commit title"), COMMIT_TITLE)
  await change(field("Commit message"), COMMIT_MESSAGE)
  expect(writes).toHaveLength(0)
  expect(document.querySelector('[role="alertdialog"]')?.textContent).toContain(mergeWarning(DESCRIPTOR.capabilities.change_request_noun!))
  await click(confirm("Merge"))
  expect(writes[0]?.body).toEqual({ method: "squash", title: COMMIT_TITLE, message: COMMIT_MESSAGE, expected_head_sha: DETAIL.head_sha })
})

test("rebase sends null text and a merge conflict shows the reason and reloads", async () => {
  const { reads, writes } = await setup({ capabilities: { merge_methods: ["rebase"] }, write: () => Response.json({ error: CONFLICT, reason: "conflict", retry_at: null }, { status: 409 }) })
  const before = reads.length
  await click(button("Merge pull request"))
  await click(confirm("Merge"))
  expect(writes[0]?.body).toEqual({ method: "rebase", title: null, message: null, expected_head_sha: DETAIL.head_sha })
  expect(document.querySelector('[role="alert"]')?.textContent).toBe(CONFLICT)
  expect(reads.slice(before).some(path => path.includes(`/${DETAIL.number}?`))).toBe(true)
  expect(reads.slice(before).some(path => path.includes("/threads?"))).toBe(true)
})

test("close confirms, reopen and draft transitions use the state route", async () => {
  const { writes } = await setup()
  await openActions()
  await click(menuItem("Close pull request"))
  expect(writes).toHaveLength(0)
  await click(confirm("Close pull request"))
  await click(button("Reopen pull request"))
  await openActions()
  await click(menuItem(CONVERT_TO_DRAFT))
  expect(button("Merge pull request")).toBeUndefined()
  await click(button("Ready for review"))
  expect(writes.map(write => write.body)).toEqual([{ state: "closed" }, { state: "open" }, { state: "draft" }, { state: "ready" }])
  expect(writes.every(write => write.method === "PUT" && write.path.includes("/state?"))).toBe(true)
})

test("the text added to a session includes actionable context and keeps the body verbatim", () => {
  const body = "Return `Vec<String>` and <b>fix</b> the reconnect."
  const pr = textAttachment("Pull request", requestText({ ...DETAIL, body }))
  expect(pr.kind).toBe("text")
  if (pr.kind !== "text") throw new Error("Expected a text attachment")
  expect(pr.text).toContain(DETAIL.url)
  expect(pr.text).toContain(`Branch: ${DETAIL.head_ref} into ${DETAIL.base_ref}`)
  expect(pr.text).toContain(`State: ${DETAIL.state}`)
  expect(pr.text).toContain(body)
  expect(pr.size).toBe(new TextEncoder().encode(pr.text).length)
  const thread = threadText(THREAD, DETAIL.url)
  expect(thread).toContain(`${PATH}:2`)
  expect(thread).toContain(BODY)
  expect(thread).toContain(CONNECTION.account!.login)
  const check = checkText(CHECK)
  expect(check).toContain(CHECK.name)
  expect(check).toContain(CHECK.url!)
  expect(check).toContain(CHECK.summary!)
  expect(check).toContain("Conclusion: failure")
})

test("all three Add to session actions attach text to the session", async () => {
  const { store } = await setup()
  await click(button(ADD_TO_TARGET))
  await showFile()
  await click(document.querySelector<HTMLButtonElement>('details [data-slot="button"]')!)
  await click(button("Checks"))
  const buttons = [...document.querySelectorAll<HTMLButtonElement>("button")].filter(button => button.textContent === ADD_TO_TARGET)
  await click(buttons.at(-1)!)
  const attachments = store.getState().drafts[SESSION]?.attachments ?? []
  expect(attachments).toHaveLength(3)
  expect(attachments.map(item => item.kind)).toEqual(["text", "text", "text"])
  expect(attachments.map(item => item.kind === "text" ? item.text : "")).toEqual([
    requestText(DETAIL, DESCRIPTOR.capabilities), threadText(THREAD, DETAIL.url), checkText(CHECK),
  ])
})
