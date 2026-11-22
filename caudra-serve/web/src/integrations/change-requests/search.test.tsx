import { afterEach, beforeEach, expect, spyOn, test } from "bun:test"
import { act, useState } from "react"
import { tabId } from "@/center/model"
import { nodeIdSchema } from "@/lib/node"
import type { Project } from "@/projects/api"
import { button, cleanup, click, CONNECTION, DESCRIPTOR, HOST, mount, REPO, REQUEST } from "../testing"
import type { ChangeRef, Integrations, SearchEntry, SearchQuery, SearchResult } from "@/integrations/schema"
import { SEARCH_CAP, SEARCH_PREFERENCES, SEARCH_STALE_MS } from "./search-model"
import PullRequestsTab, { CLEAR_SEARCH, REFRESH } from "./search-tab"
import { FILTERS, filtersLabel, RESET_FILTERS } from "#web/components/surfaces/filter-disclosure"
import { RETRY } from "../parts"
import { useOpenPullRequests } from "./open"

const TAB = { kind: "pull-requests" as const, host: HOST, repo: REPO }
const NODE = nodeIdSchema.parse("p".repeat(43))
const ENTRY: SearchEntry = { ...REQUEST, repo: REPO, review_requested: true, mergeable: null }
const PROJECT: Project = { id: "project", root: "/project", name: "Project", sessions: [], worktrees: [{ id: "main", root: "/project", branch: "main", main: true, sessions: [], remote: { host: HOST, path: REPO } }] }
const FAILURE = "The search could not be read"
const NOUN = DESCRIPTOR.capabilities.change_request_noun!
type SearchCall = { host: string; query: SearchQuery; method: string; path: string }

beforeEach(() => { localStorage.removeItem(SEARCH_PREFERENCES) })
afterEach(() => { cleanup(); localStorage.removeItem(SEARCH_PREFERENCES) })
const labelled = <T extends HTMLElement = HTMLInputElement>(name: string) => document.querySelector<T>(`[aria-label="${name}"]`)!
async function change(name: string, value: string) {
  const element = labelled<HTMLInputElement | HTMLSelectElement>(name)
  await act(async () => {
    if (element instanceof HTMLSelectElement) { element.value = value; element.dispatchEvent(new Event("change", { bubbles: true })) }
    else { Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(element, value); element.dispatchEvent(new Event("input", { bubbles: true })) }
  })
}
const enter = () => act(async () => { labelled(`Search ${NOUN}s`).dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true })) })
const openFilters = () => click(document.querySelector<HTMLButtonElement>(`[aria-label^="${FILTERS}"]`)!)
const answer = (entries: SearchEntry[] = [ENTRY], cursor: string | null = null): SearchResult => ({ entries, cursor, errors_by_repo: {} })

async function setup(options: {
  search?: (call: SearchCall) => Response | Promise<Response>; stats?: (items: ChangeRef[]) => Response | Promise<Response>
  projects?: Project[]; nodes?: Record<string, Project[]>; catalog?: Integrations; all?: boolean; visibility?: boolean
} = {}) {
  const calls: SearchCall[] = []
  const stats: { host: string; items: ChangeRef[] }[] = []
  function Scene() {
    const [shown, setShown] = useState(true)
    return <>{options.visibility && <button onClick={() => setShown(value => !value)}>Toggle visibility</button>}<PullRequestsTab tab={options.all ? { kind: "pull-requests" } : TAB} shown={shown} /></>
  }
  const mounted = await mount(<Scene />, async (path, init) => {
    const url = new URL(path, "http://localhost")
    if (path === "/api/integrations") return Response.json(options.catalog ?? { integrations: [DESCRIPTOR], connections: [CONNECTION] })
    if (url.pathname.endsWith("/search")) {
      const call = { host: url.searchParams.get("host")!, query: JSON.parse(String(init?.body)) as SearchQuery, method: init?.method ?? "GET", path: url.pathname }
      calls.push(call)
      return options.search ? options.search(call) : Response.json(answer())
    }
    if (url.pathname.endsWith("/stats")) {
      const { items } = JSON.parse(String(init?.body)) as { items: ChangeRef[] }
      stats.push({ host: url.searchParams.get("host")!, items })
      return options.stats ? options.stats(items) : Response.json({ items: items.map(item => ({ ...item, additions: 14, deletions: 3, changed_files: 2 })) })
    }
    throw new Error(`Unexpected request ${path}`)
  })
  await act(async () => { mounted.store.setState({ projectTree: options.projects ?? [PROJECT], nodeProjects: options.nodes ?? {} }) })
  return { ...mounted, calls, stats }
}

test("search posts to the hub, fetches stats after rows, renders groups and opens the selected request", async () => {
  const { calls, stats, store } = await setup()
  expect(calls[0]).toMatchObject({ host: HOST, method: "POST", path: "/api/integrations/change-requests/search", query: { repos: [REPO], state: "open", involvement: "all", labels: [], cursor: null, limit: 50 } })
  expect(stats).toEqual([{ host: HOST, items: [{ repo: REPO, number: ENTRY.number }] }])
  expect(document.body.textContent).toContain("Authored")
  expect(document.body.textContent).toContain("+14")
  await click(button(`#${ENTRY.number} ${ENTRY.title}`))
  expect(store.getState().center.tabs[tabId({ kind: "change-request", host: HOST, repo: REPO, number: ENTRY.number })]).toBeDefined()
})

test("the opener scopes and deduplicates a center tab by normalized host and repository", async () => {
  function Open() { const open = useOpenPullRequests(); return <button onClick={() => open({ host: HOST.toUpperCase(), repo: REPO })}>Open list</button> }
  const { store } = await mount(<Open />, async () => Response.json({}))
  await click(button("Open list")); await click(button("Open list"))
  expect(Object.values(store.getState().center.tabs).filter(tab => tab.kind === "pull-requests")).toEqual([TAB])
})

test("project and node remotes share host searches, preserving host ports", async () => {
  const port = `${HOST}:8443`
  const peer = { ...PROJECT, id: "peer", worktrees: [{ ...PROJECT.worktrees![0]!, remote: { host: HOST.toUpperCase(), path: "team/second" } }, { ...PROJECT.worktrees![0]!, remote: { host: port, path: REPO } }] }
  const { calls } = await setup({ all: true, nodes: { [NODE]: [peer] }, catalog: { integrations: [DESCRIPTOR], connections: [CONNECTION, { ...CONNECTION, id: "port", host: port }] }, search: ({ query }) => Response.json(answer([{ ...ENTRY, repo: query.repos[0]! }])) })
  expect(calls.map(call => [call.host, call.query.repos])).toEqual([[HOST, [REPO, "team/second"]], [port, [REPO]]])
  await change("Repository scope", JSON.stringify({ host: port }))
  expect(calls.at(-1)?.host).toBe(port)
})

test("text filters and menu choices send the parsed query and persist preferences", async () => {
  const { calls } = await setup()
  await change(`Search ${NOUN}s`, 'label:bug -label:wontfix author:ada fix')
  await enter()
  expect(calls.at(-1)?.query).toMatchObject({ labels: ["bug"], exclude_labels: ["wontfix"], author: "ada", text: "fix" })
  expect(labelled(filtersLabel(2))).not.toBeNull()
  await openFilters()
  await change("Draft", "false")
  expect(labelled<HTMLInputElement>(`Search ${NOUN}s`).value).toContain("draft:false")
  expect(calls.at(-1)?.query.draft).toBe(false)
  await act(async () => { labelled<HTMLElement>("Involvement").querySelectorAll<HTMLButtonElement>("button")[1]!.click() })
  await change("Sort", "newest")
  expect(JSON.parse(localStorage.getItem(SEARCH_PREFERENCES)!)).toMatchObject({ involvement: "reviewing", sort: "newest" })
  await click(button(RESET_FILTERS))
  expect(labelled<HTMLInputElement>(`Search ${NOUN}s`).value).toBe("-label:wontfix fix")
  expect(JSON.parse(localStorage.getItem(SEARCH_PREFERENCES)!)).toMatchObject({ involvement: "all", sort: "newest" })
})

test.each(["Author", "Labels"])("the loaded %s picker rewrites the matching qualifier", async name => {
  const { calls } = await setup({ search: () => Response.json(answer([{ ...ENTRY, labels: [{ name: "bug", color: null, description: null }] }])) })
  await openFilters()
  await click([...document.querySelectorAll<HTMLButtonElement>("button")].find(button => button.textContent === name)!)
  await click(document.querySelector<HTMLButtonElement>('[role="option"]')!)
  expect(calls.at(-1)?.query).toMatchObject(name === "Author" ? { author: ENTRY.author!.login } : { labels: ["bug"] })
})

test("repository partitions are searched in batches and their stats are requested in groups of 100", async () => {
  const project = { ...PROJECT, worktrees: Array.from({ length: 201 }, (_, index) => ({ ...PROJECT.worktrees![0]!, id: String(index), remote: { host: HOST, path: `team/repo${String(index).padStart(3, "0")}` } })) }
  const { calls, stats } = await setup({ all: true, projects: [project], search: ({ query }) => Response.json(answer(query.repos.slice(0, query.limit).map(repo => ({ ...ENTRY, repo })))) })
  expect(calls.map(call => call.query.repos.length)).toEqual([100, 100, 1])
  expect(stats.map(batch => batch.items.length)).toEqual([100, 1])
})

test("loading placeholders give way to an empty result with clear and refresh", async () => {
  let finish!: (value: Response) => void
  const pending = new Promise<Response>(resolve => { finish = resolve })
  await setup({ search: () => pending })
  expect(labelled(`Loading ${NOUN}s…`)).not.toBeNull()
  await act(async () => { finish(Response.json(answer([]))) })
  expect(document.body.textContent).toContain(`No ${NOUN}s match this search.`)
  expect(button(CLEAR_SEARCH)).toBeDefined()
  expect(labelled(REFRESH)).not.toBeNull()
})

test("repository errors have a retry banner and failed refreshes retain the last rows", async () => {
  let fail = false
  const { calls } = await setup({ search: () => fail ? Response.json({ error: FAILURE, reason: "unsupported", retry_at: null }, { status: 422 }) : Response.json({ ...answer(), errors_by_repo: { "team/hidden": { error: FAILURE, reason: "forbidden", retry_at: null } } }) })
  expect(document.querySelector("details")?.textContent).toContain(`team/hidden: ${FAILURE}`)
  await click(button(RETRY))
  expect(calls).toHaveLength(2)
  fail = true
  await click(labelled(REFRESH))
  expect(calls).toHaveLength(3)
  expect(button(`#${ENTRY.number} ${ENTRY.title}`)).toBeDefined()
  expect(document.querySelector('[role="alert"]')?.textContent).toBe(`${FAILURE} Showing the last ${NOUN}s loaded.`)
})

test("load more carries each host cursor, deduplicates rows, and stops at 500", async () => {
  let offset = 0
  const { calls, stats } = await setup({ search: ({ query }) => {
    const start = query.cursor ? Number(query.cursor) : 0
    const entries = Array.from({ length: query.limit }, (_, index) => ({ ...ENTRY, number: start + index + 1 }))
    offset = start + entries.length
    return Response.json(answer(entries, String(offset)))
  } })
  while (offset < SEARCH_CAP) await click(button(`Load more ${NOUN}s`))
  expect(calls[1]?.query.cursor).toBe("50")
  expect(document.querySelectorAll("li")).toHaveLength(SEARCH_CAP)
  expect(button(`Load more ${NOUN}s`)).toBeUndefined()
  expect(document.body.textContent).toContain(`Narrow your search to find more ${NOUN}s`)
  expect(stats.every(batch => batch.items.length <= 100)).toBe(true)
})

test("each host advances its own cursor independently", async () => {
  const host = "second.example.test"
  const project = { ...PROJECT, worktrees: [{ ...PROJECT.worktrees![0]!, remote: { host, path: REPO } }] }
  const { calls } = await setup({ all: true, projects: [PROJECT, project], catalog: { integrations: [DESCRIPTOR], connections: [CONNECTION, { ...CONNECTION, host, id: "second" }] }, search: call => Response.json(answer([{ ...ENTRY, number: call.query.cursor ? 20 : 12 }], call.query.cursor ? null : `next:${call.host}`)) })
  await click(button(`Load more ${NOUN}s`))
  expect(calls.slice(2).map(call => call.query.cursor)).toEqual([`next:${HOST}`, `next:${host}`])
  expect(document.querySelectorAll("li")).toHaveLength(4)
})

test("duplicate entries across pages are replaced, not repeated", async () => {
  await setup({ search: ({ query }) => Response.json(answer([{ ...ENTRY, title: query.cursor ? "Updated title" : ENTRY.title }], query.cursor ? null : "next")) })
  await click(button(`Load more ${NOUN}s`))
  expect(document.querySelectorAll("li")).toHaveLength(1)
  expect(document.body.textContent).toContain("Updated title")
})

test("focus refresh waits until stale and does not read a hidden tab", async () => {
  let now = Date.now()
  const clock = spyOn(Date, "now").mockImplementation(() => now)
  try {
    const { calls } = await setup({ visibility: true })
    await act(async () => { window.dispatchEvent(new Event("focus")) })
    expect(calls).toHaveLength(1)
    await click(button("Toggle visibility"))
    now += SEARCH_STALE_MS
    await act(async () => { window.dispatchEvent(new Event("focus")) })
    expect(calls).toHaveLength(1)
    await click(button("Toggle visibility"))
    expect(calls).toHaveLength(2)
  } finally { clock.mockRestore() }
})

test("a late query response cannot replace newer results", async () => {
  let finish!: (response: Response) => void
  const old = new Promise<Response>(resolve => { finish = resolve })
  await setup({ search: ({ query }) => query.labels.length ? Response.json(answer([{ ...ENTRY, title: "New result" }])) : old })
  await change(`Search ${NOUN}s`, "label:bug"); await enter()
  expect(document.body.textContent).toContain("New result")
  await act(async () => { finish(Response.json(answer())) })
  expect(document.body.textContent).not.toContain(ENTRY.title)
})

test("late stats cannot overwrite counts from a newer search", async () => {
  let finish!: (response: Response) => void
  const old = new Promise<Response>(resolve => { finish = resolve })
  let reads = 0
  await setup({ stats: items => ++reads === 1 ? old : Response.json({ items: items.map(item => ({ ...item, additions: 22, deletions: 1, changed_files: 1 })) }) })
  await change(`Search ${NOUN}s`, "label:bug"); await enter()
  expect(document.body.textContent).toContain("+22")
  await act(async () => { finish(Response.json({ items: [{ repo: REPO, number: ENTRY.number, additions: 999, deletions: 1, changed_files: 1 }] })) })
  expect(document.body.textContent).toContain("+22")
  expect(document.body.textContent).not.toContain("+999")
})

test("unknown or unconnected repository scopes do not send searches", async () => {
  const { calls } = await setup({ catalog: { integrations: [DESCRIPTOR], connections: [] } })
  expect(calls).toHaveLength(0)
  expect(document.body.textContent).toContain("No repositories on connected hosts")
})
