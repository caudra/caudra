import { afterEach, expect, mock, spyOn, test } from "bun:test"
import { act } from "react"
import { integrationsClient } from "@/integrations/client"
import { issueDetailSchema, issueSchema, type IssueDetail } from "@/integrations/schema"
import { button, cleanup, click, CONNECTION, DESCRIPTOR, HOST, mount, REPO, TIME } from "../testing"
import { ADD_TO_TARGET, listTarget } from "#web/test/send-target"
import { IssuePicker } from "./dialog"
import { IssueDetailPane } from "./detail"
import { issueConnections } from "@/integrations/connection"
import { ISSUE_REPOSITORY_REQUIRED, issueText } from "./model"
import { ISSUE_SEARCH_DELAY, IssueSearch } from "./search"

const SESSION = "issue-session"
const ISSUE: IssueDetail = {
  key: "TEAM-1", title: "Reconnect drops the session", url: `https://${HOST}/browse/TEAM-1`, state: "In Progress", done: false, kind: "Bug",
  assignee: CONNECTION.account, updated_at: TIME, labels: ["network"], reporter: null, created_at: TIME,
  body: "Use `Vec<String>` without removing the type.\n\n```rust\nlet values: Vec<String> = vec![];\n```",
  comments_list: [{ id: "comment", author: null, body: "Preserve <T> in the report.", created_at: TIME, updated_at: TIME, url: null, can_edit: false, reactions: [] }],
}
const SECOND = { ...ISSUE, key: "TEAM-2", title: "Second issue", done: true, state: "Done", kind: null, assignee: null }
const CAPABLE = { ...DESCRIPTOR, capabilities: { ...DESCRIPTOR.capabilities, issues: true, issues_need_repository: false } }
const REPOSITORY_CAPABLE = { ...CAPABLE, capabilities: { ...CAPABLE.capabilities, issues_need_repository: true } }
const CATALOG = { integrations: [CAPABLE, { ...DESCRIPTOR, id: "no-issues" }], connections: [CONNECTION, { ...CONNECTION, id: "excluded", integration: "no-issues" }] }
const PROPS = { close: () => {}, busy: false, onBusyChange: () => {} }
const field = () => document.querySelector<HTMLInputElement>('[role="combobox"]')!
async function type(input: HTMLInputElement, value: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, value)
    input.dispatchEvent(new Event("input", { bubbles: true }))
  })
}
afterEach(cleanup)

test("issue schemas preserve nullable fields and reject incomplete details", () => {
  expect(issueDetailSchema.parse(ISSUE)).toEqual(ISSUE)
  expect(issueSchema.parse(SECOND)).toMatchObject({ kind: null, assignee: null, done: true })
  expect(issueSchema.safeParse({ ...ISSUE, done: undefined }).success).toBe(false)
  expect(issueDetailSchema.safeParse({ ...ISSUE, reporter: undefined }).success).toBe(false)
  expect(issueDetailSchema.safeParse({ ...ISSUE, created_at: "yesterday" }).success).toBe(false)
})

test("issue reads encode opaque connections, keys, search and cursor", async () => {
  const paths: string[] = []
  const client = integrationsClient({ token: () => null, fetch: async path => {
    paths.push(path)
    return Response.json(path.includes("/issues?") ? { items: [ISSUE], next_cursor: null } : ISSUE)
  } })
  await client.issues("site/id", { query: "a & b", repo: REPO, cursor: "next?" })
  await client.issue("site/id", "team/project#3", REPO)
  expect(paths).toEqual([
    "/api/integrations/issues?connection=site%2Fid&query=a+%26+b&repo=team%2Fproject&cursor=next%3F",
    "/api/integrations/issues/team%2Fproject%233?connection=site%2Fid&repo=team%2Fproject",
  ])
})

test("picker filters capabilities and remembers the selected connection", async () => {
  expect(issueConnections(CATALOG)).toEqual([CONNECTION])
  const second = { ...CONNECTION, id: "second", host: "second.example.test" }
  const { store } = await mount(<IssuePicker remote={null} {...PROPS} />, async path => Response.json(path === "/api/integrations" ? { ...CATALOG, connections: [...CATALOG.connections, second] } : { items: [], next_cursor: null }))
  const select = document.querySelector("select")!
  expect([...select.options].map(option => option.value)).toEqual([CONNECTION.id, second.id])
  expect(store.getState().issueConnection).toBe(CONNECTION.id)
  await act(async () => { select.value = second.id; select.dispatchEvent(new Event("change", { bubbles: true })) })
  expect(store.getState().issueConnection).toBe(second.id)
})

test.each([null, { host: "wrong.example.test", path: REPO }])("repository-scoped service refuses unmatched remote %p without sending an issue request", async remote => {
  const paths: string[] = []
  await mount(<IssuePicker remote={remote} {...PROPS} />, async path => {
    paths.push(path)
    return Response.json({ integrations: [REPOSITORY_CAPABLE], connections: [CONNECTION] })
  })
  expect(paths).toEqual(["/api/integrations"])
  expect(document.body.textContent).toContain(ISSUE_REPOSITORY_REQUIRED)
})

test("matching remote sends the repository and empty assigned query", async () => {
  const paths: string[] = []
  await mount(<IssuePicker remote={{ host: HOST, path: REPO }} {...PROPS} />, async path => {
    paths.push(path)
    return Response.json(path === "/api/integrations" ? { integrations: [REPOSITORY_CAPABLE], connections: [CONNECTION] } : { items: [], next_cursor: null })
  })
  const query = new URL(paths[1]!, "http://localhost").searchParams
  expect(query.get("query")).toBe("")
  expect(query.get("repo")).toBe(REPO)
})

test("repository-scoped issues match host case and port and preserve nested group paths", async () => {
  const repo = "group/sub/project"
  const paths: string[] = []
  const host = `${HOST}:8443`
  await mount(<IssuePicker remote={{ host: host.toUpperCase(), path: repo }} {...PROPS} />, async path => {
    paths.push(path)
    return Response.json(path === "/api/integrations" ? { integrations: [REPOSITORY_CAPABLE], connections: [{ ...CONNECTION, host }] } : path.includes("/issues?") ? { items: [{ ...ISSUE, key: `${repo}#3` }], next_cursor: null } : { ...ISSUE, key: `${repo}#3` })
  })
  expect(new URL(paths[1]!, "http://localhost").searchParams.get("repo")).toBe(repo)
  expect(document.querySelector('[role="option"]')?.textContent).toContain(`${repo}#3`)
  await click(document.querySelector<HTMLElement>('[role="option"]')!)
  expect(paths.at(-1)).toContain("group%2Fsub%2Fproject%233")
})

test("search debounces, appends cursor pages and opens keyboard selection", async () => {
  const timer = spyOn(globalThis, "setTimeout")
  const clear = spyOn(globalThis, "clearTimeout")
  const queries: URLSearchParams[] = []
  try {
    await mount(<IssueSearch connection={CONNECTION.id} {...PROPS} />, async path => {
      if (!path.includes("/issues?")) return Response.json(SECOND)
      const query = new URL(path, "http://localhost").searchParams
      queries.push(query)
      return Response.json(query.has("cursor") ? { items: [ISSUE, SECOND], next_cursor: null } : { items: [ISSUE], next_cursor: "next" })
    })
    await click(button("Load more"))
    expect(document.querySelectorAll('[role="option"]')).toHaveLength(2)
    expect(queries[1]?.get("cursor")).toBe("next")
    await act(async () => {
      field().dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true }))
    })
    await act(async () => { field().dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true })) })
    expect(document.querySelector("h2")?.textContent).toContain(SECOND.key)
    await type(field(), "old")
    await type(field(), "new")
    expect(queries).toHaveLength(2)
    expect(clear).toHaveBeenCalled()
    const tick = timer.mock.calls.filter(call => call[1] === ISSUE_SEARCH_DELAY).at(-1)![0]
    await act(async () => { if (typeof tick === "function") tick() })
    expect(queries.at(-1)?.get("query")).toBe("new")
    expect(queries.at(-1)?.has("cursor")).toBe(false)
    expect(document.querySelectorAll('[role="option"]')).toHaveLength(1)
    expect(document.querySelector("h2")).toBeNull()
  } finally { cleanup(); timer.mockRestore(); clear.mockRestore() }
})

test("issue details render code safely and add verbatim body and comments to a session", async () => {
  const close = mock()
  const { store } = await mount(<IssueDetailPane connection={CONNECTION.id} issueKey={ISSUE.key} close={close} onBusyChange={() => {}} />, async () => Response.json(ISSUE))
  expect(document.querySelector("pre")?.textContent).toContain("Vec<String>")
  const link = document.querySelector<HTMLAnchorElement>('a[target="_blank"]')!
  expect(link.rel).toBe("noreferrer")
  await act(async () => listTarget(store, SESSION))
  await click(button(ADD_TO_TARGET))
  expect(store.getState().drafts[SESSION]?.attachments).toMatchObject([{ kind: "text", name: ISSUE.key, text: issueText(ISSUE) }])
  expect(issueText(ISSUE)).toContain(ISSUE.body)
  expect(issueText(ISSUE)).toContain(ISSUE.comments_list[0]!.body)
  expect(close).toHaveBeenCalledTimes(1)
})

test("start a session picks a place, starts there and attaches the issue to its returned session", async () => {
  const close = mock()
  const busy = mock()
  const { store, router } = await mount(<IssueDetailPane connection={CONNECTION.id} issueKey={ISSUE.key} close={close} onBusyChange={busy} />, async () => Response.json(ISSUE))
  const create = mock(async () => {
    store.setState({ activeSessionId: SESSION })
    return SESSION
  })
  const path = "/workspace/project"
  store.setState({ connection: "online", followEvents: () => {}, refreshLooked: async () => {}, markLooked: () => {}, projectTree: [], nodeListing: { kind: "listed", nodes: [] }, newSession: create, refreshModels: async () => {},
    addProject: async () => true, listFolders: async () => ({ path, home: path, roots: null, truncated: false, parent: null, folders: [], repository: false }),
  })
  await click(button("Start a session"))
  await act(async () => { await import("#web/sessions/session-starter"); await import("#web/sessions/place-picker") })
  expect(document.querySelector('[data-testid="new-session-flow"]')).not.toBeNull()
  await click(button("Browse folders…"))
  await click(document.querySelector<HTMLButtonElement>('[data-testid="folder-pick"]')!)
  await act(async () => { document.querySelector<HTMLFormElement>('[data-testid="new-session-flow"] form')!.requestSubmit() })
  expect(create).toHaveBeenCalledTimes(1)
  expect(store.getState().drafts[SESSION]?.attachments).toMatchObject([{ kind: "text", text: issueText(ISSUE) }])
  expect(router.state.location.pathname).toBe(`/sessions/${SESSION}`)
  expect(close).toHaveBeenCalledTimes(1)
  expect(busy.mock.calls).toEqual([[true], [false]])
})
