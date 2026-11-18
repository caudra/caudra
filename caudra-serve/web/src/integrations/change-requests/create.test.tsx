import { afterEach, expect, mock, test } from "bun:test"
import { act } from "react"
import { CHANGE_REQUEST_COMPOSE_FEATURE } from "@/acp/meta"
import type { Worktree } from "@/projects/api"
import { tabId } from "@/center/model"
import type { GraphQuery, GitGraph, GitRefs } from "@/workbench/schema"
import { integrationsClient } from "@/integrations/client"
import { capabilitiesSchema, createChangeRequestSchema, repositorySchema } from "@/integrations/schema"
import { button, cleanup, click, CONNECTION, DESCRIPTOR, HOST, mount, REPO, REQUEST } from "../testing"
import { CreateRequestForm, unpublishedBranch, unpushedCommits, type CreationContext } from "./create"
import { baseRevision, branchPrefill, commitPrefill, composeSession, pushRemote, replacementNeeded } from "./create-model"
import { RepoPullRequests } from "./list"

const BRANCH = "add-farewell"
const BASE = "main"
const TITLE = "Add a farewell"
const BODY = "Say goodbye before closing.\n\nKeep `Vec<String>` intact."
const SECOND_TITLE = "Cover the farewell"
const PUSH_FAILED = "The remote refused the push."
const CONFLICT = "A pull request already exists for this branch."
const CREATED = { ...REQUEST, head_ref: BRANCH, title: TITLE, number: 8 }
const INPUT = { head: BRANCH, base: BASE, title: TITLE, body: BODY, draft: false }
const REFS: GitRefs = { branches: [{ name: BASE, target: "base" }], remotes: [], tags: [], current: BRANCH, upstream: { name: `origin/${BRANCH}`, tip: "head", ahead: 0, behind: 0, merge_base: "head" }, remote_names: ["origin"], branch_states: { default: null, branches: [] }, fetched_at: null }
const COMMIT: GitGraph["commits"][number] = { id: "head", summary: TITLE, body: BODY, author: "Alex", email: "alex@example.test", committed: 1, parents: ["base"], refs: [], boundary: false, remote_only: false }
const BASE_COMMIT = { ...COMMIT, id: "base", summary: "Initial commit", body: null, parents: [] }
const graph = (commits: GitGraph["commits"], next: number | null = null): GitGraph => ({ commits, origins: {}, next, head: "head", shallow: false, layout: { rows: [], max_lanes: 0 }, upstream: REFS.upstream })
afterEach(cleanup)

function context(options: { refs?: GitRefs; push?: CreationContext["client"]["push"]; graph?: CreationContext["client"]["graph"]; templates?: CreationContext["client"]["templates"] } = {}): CreationContext {
  return {
    refs: options.refs ?? REFS,
    client: { templates: options.templates ?? (async () => ({ items: [] })), graph: options.graph ?? (async query => graph(query?.source === "ref" && query.ref === BASE ? [BASE_COMMIT] : [COMMIT, BASE_COMMIT])), push: options.push ?? mock(async () => ({ stdout: "", stderr: "", truncated: false })) } as CreationContext["client"],
    git: { running: null, output: null, generation: 0, setOutput: () => {}, run: async (_label, task) => { try { await task(); return true } catch { return false } } },
  }
}
const field = (label: string) => [...document.querySelectorAll("label")].find(element => element.firstChild?.textContent === label)!.querySelector<HTMLInputElement | HTMLTextAreaElement>("input, textarea")!
async function change(element: HTMLInputElement | HTMLTextAreaElement, value: string) {
  await act(async () => {
    const prototype = element instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype
    Object.getOwnPropertyDescriptor(prototype, "value")!.set!.call(element, value)
    element.dispatchEvent(new Event("input", { bubbles: true }))
  })
}
const submit = () => act(async () => { document.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })) })
async function form(ctx = context(), fetch: Parameters<typeof mount>[1] = async () => Response.json(CREATED), capabilities = DESCRIPTOR.capabilities) {
  const close = mock()
  const refresh = mock()
  return { ...await mount(<CreateRequestForm host={HOST} repo={REPO} branch={BRANCH} context={ctx} defaultBranch={BASE} close={close} refresh={refresh} capabilities={capabilities} />, fetch), close, refresh }
}

test("creation schemas include the capability, repository permissions and required fields", () => {
  expect(capabilitiesSchema.parse(DESCRIPTOR.capabilities).create_change_requests).toBe(true)
  expect(repositorySchema.parse({ default_branch: BASE, can_create: true })).toEqual({ default_branch: BASE, can_create: true, clone_urls: null })
  expect(createChangeRequestSchema.parse(INPUT)).toEqual(INPUT)
  for (const key of ["head", "base", "title"]) expect(createChangeRequestSchema.safeParse({ ...INPUT, [key]: " " }).success).toBe(false)
})

const TREE: Worktree = { id: "tree", root: "/code/app", branch: BRANCH, main: true, sessions: [{ id: "recent", cwd: "/code/app", title: "Recent session", updated_at: 100 }] }
const GENERATED = { title: "Generated title", body: "## Summary\nGenerated body\n\n## Testing\nReview the diff." }
const TEMPLATE = { name: "Default", path: ".forge/Default.md", body: "## Summary\n\n## Testing" }

test("templates prefill the description and multiple templates offer a selection", async () => {
  const second = { name: "Fix", path: ".forge/Fix.md", body: "## Fix" }
  const templates = mock<CreationContext["client"]["templates"]>(async () => ({ items: [TEMPLATE, second] }))
  const locations = { files: [], directories: [".forge"], preferred: "Default.md" }
  await form(context({ templates }), undefined, { ...DESCRIPTOR.capabilities, change_request_templates: locations })
  expect(templates.mock.calls).toEqual([[BASE, locations]])
  expect(field("Description").value).toBe(TEMPLATE.body)
  const select = document.querySelector<HTMLSelectElement>("select")!
  expect([...select.options].map(option => option.text)).toEqual(["Default", "Fix"])
  await act(async () => { select.value = second.path; select.dispatchEvent(new Event("change", { bubbles: true })) })
  expect(field("Description").value).toBe(second.body)
})

test("generation is gated by a worktree session and its advertised feature", async () => {
  const { store } = await form()
  expect(button("Generate").disabled).toBe(true)
  expect(button("Generate").closest("[title]")?.getAttribute("title")).toBe("Open a session in this worktree to generate text")
  await act(async () => store.setState({ serverFeatures: [CHANGE_REQUEST_COMPOSE_FEATURE] }))
  expect(button("Generate").disabled).toBe(true)
})

test("Generate replaces untouched prefills but confirms edits, and Cancel ignores late results", async () => {
  let finish!: (text: typeof GENERATED) => void
  let signal!: AbortSignal
  const ctx = { ...context(), worktree: TREE }
  const { store } = await form(ctx)
  const compose = mock(async (_session, _request, cancellation: AbortSignal) => { signal = cancellation; return new Promise<typeof GENERATED>(resolve => { finish = resolve }) })
  await act(async () => store.setState({ serverFeatures: [CHANGE_REQUEST_COMPOSE_FEATURE], composeChangeRequest: compose }))
  await click(button("Generate"))
  expect(button("Generating…").disabled).toBe(true)
  await act(async () => finish(GENERATED))
  expect(field("Title").value).toBe(GENERATED.title)
  await change(field("Title"), TITLE)
  await click(button("Generate"))
  await act(async () => finish(GENERATED))
  expect(document.body.textContent).toContain("Replace the title and description you wrote?")
  expect(field("Title").value).toBe(TITLE)
  await click(button("Replace")); await click(button("Confirm replace?"))
  expect(field("Title").value).toBe(GENERATED.title)
  await click(button("Generate")); await click(button("Cancel"))
  expect(signal.aborted).toBe(true)
  await act(async () => finish({ title: "Late", body: "Late" }))
  expect(field("Title").value).toBe(GENERATED.title)
  expect(compose.mock.calls[0]?.[1]).toEqual({ base: BASE, head: BRANCH, noun: "pull request" })
})

test("the latest listed worktree session can generate, and replacement depends on changed fields", () => {
  expect(composeSession(TREE, null, {}, {})?.id).toBe("recent")
  expect(composeSession(null, null, {}, {})).toBeNull()
  expect(replacementNeeded(GENERATED, GENERATED)).toBe(false)
  expect(replacementNeeded({ ...GENERATED, title: TITLE }, GENERATED)).toBe(true)
})

test("creation and upstream notices use the descriptor noun", async () => {
  await form(context({ refs: { ...REFS, upstream: null } }), undefined, { ...DESCRIPTOR.capabilities, change_request_noun: "merge request", change_request_sigil: "!" })
  expect(document.querySelector('[role="dialog"]')?.textContent).toContain("Create merge request")
  expect(document.body.textContent).toContain(unpublishedBranch("merge request"))
  expect(document.body.textContent).not.toContain("pull request")
})

test("repository and create calls use hub paths and exact payloads", async () => {
  const requests: { path: string; method: string; body: unknown }[] = []
  const client = integrationsClient({ token: () => null, fetch: async (path, init) => {
    requests.push({ path, method: init?.method ?? "GET", body: init?.body ? JSON.parse(String(init.body)) : null })
    return Response.json(init?.method === "POST" ? CREATED : { default_branch: BASE, can_create: true })
  } })
  await client.repository({ host: HOST, repo: REPO })
  expect(await client.createChangeRequest({ host: HOST, repo: REPO }, INPUT)).toEqual(CREATED)
  expect(requests).toEqual([
    { path: `/api/integrations/repository?host=${HOST}&repo=team%2Fproject`, method: "GET", body: null },
    { path: `/api/integrations/change-requests?host=${HOST}&repo=team%2Fproject`, method: "POST", body: INPUT },
  ])
})

test("one commit prefills its subject and body and a synced branch creates without pushing", async () => {
  const ctx = context()
  const requests: unknown[] = []
  const { store, close, refresh } = await form(ctx, async (_path, init) => { requests.push(JSON.parse(String(init?.body))); return Response.json(CREATED) })
  expect(field("Title").value).toBe(TITLE)
  expect(field("Description").value).toBe(BODY)
  expect(field("Base branch").value).toBe(BASE)
  await change(field("Base branch"), "release")
  await act(async () => { document.querySelector<HTMLInputElement>('[type="checkbox"]')!.click() })
  await submit()
  expect(ctx.client.push).not.toHaveBeenCalled()
  expect(requests).toEqual([{ ...INPUT, base: "release", draft: true }])
  expect(store.getState().center.tabs[tabId({ kind: "change-request", host: HOST, repo: REPO, number: CREATED.number })]).toBeDefined()
  expect(close).toHaveBeenCalledTimes(1)
  expect(refresh).toHaveBeenCalledTimes(1)
})

test("several commits use a humanized branch and oldest-first subject list", async () => {
  const commits = [{ ...COMMIT, id: "second", summary: SECOND_TITLE, parents: [COMMIT.id] }, COMMIT, BASE_COMMIT]
  await form(context({ graph: async query => graph(query?.source === "ref" && query.ref === BASE ? [BASE_COMMIT] : commits) }))
  expect(field("Title").value).toBe("Add farewell")
  expect(field("Description").value).toBe(`- ${TITLE}\n- ${SECOND_TITLE}`)
  expect(commitPrefill("fix/reconnect_path", commits.slice(0, 2)).title).toBe("Fix reconnect path")
})

test("prefill follows paged history and excludes base ancestors, including merge parents", async () => {
  const calls: GraphQuery[] = []
  const merge = { ...COMMIT, id: "merge", summary: SECOND_TITLE, parents: [COMMIT.id, "base"] }
  const result = await branchPrefill({ graph: async (query = {}) => {
    calls.push(query)
    if (query.source === "ref" && query.ref === BASE) return graph([BASE_COMMIT])
    return query.offset ? graph([COMMIT, BASE_COMMIT]) : graph([merge], 1)
  } }, BRANCH, BASE)
  expect(result).toEqual({ title: "Add farewell", body: `- ${TITLE}\n- ${SECOND_TITLE}` })
  expect(calls).toHaveLength(3)
})

test("unreadable commits leave editable fields empty without an error", async () => {
  await form(context({ graph: async () => { throw new Error("History unavailable") } }))
  expect(field("Title").value).toBe("")
  expect(field("Description").value).toBe("")
  expect(document.querySelector('[role="alert"]')).toBeNull()
})

test("prefill uses the repository remote base when available and keeps user edits", async () => {
  expect(baseRevision({ ...REFS, remotes: [{ name: "origin/main", target: "base" }] }, BASE)).toBe("origin/main")
  expect(baseRevision(REFS, BASE)).toBe(BASE)
  let finish!: (value: GitGraph) => void
  await form(context({ graph: async query => query?.source === "ref" && query.ref === BASE ? graph([BASE_COMMIT]) : new Promise(resolve => { finish = resolve }) }))
  await change(field("Title"), SECOND_TITLE)
  await change(field("Description"), SECOND_TITLE)
  await act(async () => finish(graph([COMMIT, BASE_COMMIT])))
  expect(field("Title").value).toBe(SECOND_TITLE)
  expect(field("Description").value).toBe(SECOND_TITLE)
})

test.each([null, { ...REFS.upstream!, ahead: 1 }])("push completes before create when upstream is %p", async upstream => {
  let finish!: () => void
  const order: string[] = []
  const push = mock<CreationContext["client"]["push"]>(async () => { order.push("push"); await new Promise<void>(resolve => { finish = resolve }); order.push("pushed"); return { stdout: "", stderr: "", truncated: false } })
  const ctx = context({ refs: { ...REFS, upstream }, push })
  await form(ctx, async () => { order.push("create"); return Response.json(CREATED) })
  expect(document.body.textContent).toContain(upstream ? unpushedCommits(DESCRIPTOR.capabilities.change_request_noun!) : unpublishedBranch(DESCRIPTOR.capabilities.change_request_noun!))
  expect(button("Push and create")).toBeDefined()
  await submit()
  await submit()
  expect(order).toEqual(["push"])
  expect(push.mock.calls).toEqual([[{ remote: "origin", set_upstream: true, force: false }]])
  await act(async () => finish())
  expect(order).toEqual(["push", "pushed", "create"])
})

test("a failed push shows its error and skips creation", async () => {
  const create = mock(async () => Response.json(CREATED))
  await form(context({ refs: { ...REFS, upstream: null }, push: async () => { throw new Error(PUSH_FAILED) } }), create)
  await submit()
  expect(create).not.toHaveBeenCalled()
  expect(document.querySelector('[role="alert"]')?.textContent).toBe(PUSH_FAILED)
  expect(button("Push and create").disabled).toBe(false)
})

test("push uses the tracked remote rather than publishing to a different origin", async () => {
  const refs = { ...REFS, upstream: { ...REFS.upstream!, name: `review/${BRANCH}`, ahead: 1 }, remote_names: ["origin", "review"] }
  const push = mock<CreationContext["client"]["push"]>(async () => ({ stdout: "", stderr: "", truncated: false }))
  await form(context({ refs, push }))
  await submit()
  expect(push.mock.calls).toEqual([[{ remote: "review", set_upstream: true, force: false }]])
  expect(pushRemote({ ...refs, upstream: null })).toBe("origin")
})

test("a conflict keeps the server message and offers the existing branch request", async () => {
  const { store } = await form(context(), async (_path, init) => init?.method === "POST" ? Response.json({ error: CONFLICT, reason: "conflict", retry_at: null }, { status: 409 }) : Response.json({ items: [CREATED], next_cursor: null }))
  await submit()
  expect(document.querySelector('[role="alert"]')?.textContent).toBe(CONFLICT)
  await click(button(`Open existing pull request #${CREATED.number}`))
  expect(store.getState().center.tabs[tabId({ kind: "change-request", host: HOST, repo: REPO, number: CREATED.number })]).toBeDefined()
})

test.each(["capability", "default", "existing", "permission", "allowed"])("creation button gating: %s", async gate => {
  const ctx = context()
  const branch = gate === "default" ? BASE : BRANCH
  ctx.refs = { ...REFS, current: branch }
  const paths: string[] = []
  await mount(<RepoPullRequests host={HOST} repo={REPO} branch={branch} creation={ctx} />, async path => {
    paths.push(path)
    if (path === "/api/integrations") return Response.json({ integrations: [{ ...DESCRIPTOR, capabilities: { ...DESCRIPTOR.capabilities, create_change_requests: gate !== "capability" } }], connections: [CONNECTION] })
    if (path.includes("/repository?")) return Response.json({ default_branch: BASE, can_create: gate !== "permission" })
    return Response.json({ items: gate === "existing" ? [CREATED] : [], next_cursor: null })
  })
  expect(!!button("Create pull request")).toBe(gate === "allowed")
  if (gate === "capability" || gate === "existing") expect(paths.some(path => path.includes("/repository?"))).toBe(false)
})

test("successful creation refreshes the branch chip and closes the form", async () => {
  let created = false
  const paths: string[] = []
  await mount(<RepoPullRequests host={HOST} repo={REPO} branch={BRANCH} creation={context()} />, async (path, init) => {
    paths.push(path)
    if (path === "/api/integrations") return Response.json({ integrations: [DESCRIPTOR], connections: [CONNECTION] })
    if (path.includes("/repository?")) return Response.json({ default_branch: BASE, can_create: true })
    if (init?.method === "POST") { created = true; return Response.json(CREATED, { status: 201 }) }
    return Response.json({ items: created ? [CREATED] : [], next_cursor: null })
  })
  await click(button("Create pull request"))
  await submit()
  expect(document.querySelector('[role="dialog"]')).toBeNull()
  expect(button("Create pull request")).toBeUndefined()
  expect(document.body.textContent).toContain(`#${CREATED.number} ${TITLE}`)
  expect(paths.filter(path => path.includes("branch="))).toHaveLength(2)
})
