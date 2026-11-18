import { afterEach, expect, mock, spyOn, test } from "bun:test"
import { act } from "react"
import { tabId } from "@/center/model"
import { ChangeRequestChip } from "./chip"
import { ChangeRequestList, RepoPullRequests } from "./list"
import { conversationItems, newestChangeRequest } from "./model"
import ChangeRequestTab from "./tab"
import { BINARY_DIFF } from "./files"
import { NO_PREVIEW } from "#web/binary/diff"
import { button, cleanup, click, CONNECTION, DESCRIPTOR, DETAIL, HOST, LATER, mount, REPO, REQUEST, TIME } from "../testing"

afterEach(cleanup)
const NEWEST = { ...REQUEST, number: 13, title: "New request", created_at: LATER, updated_at: LATER }

test("branch chip chooses creation time, not response order or update time", async () => {
  const items = [REQUEST, NEWEST, { ...REQUEST, number: 11, updated_at: "2026-11-12T00:00:00Z" }]
  expect(newestChangeRequest(items)?.number).toBe(13)
  expect(newestChangeRequest([])).toBeNull()
  let path = ""
  const { store } = await mount(<ChangeRequestChip host={HOST} repo={REPO} branch={REQUEST.head_ref} />, async url => { path = url; return Response.json({ items, next_cursor: null }) })
  expect(path).toContain(`branch=${REQUEST.head_ref}`)
  expect(path).toContain("state=all")
  expect(document.body.textContent).toContain("#13 New request")
  expect(document.body.textContent).not.toContain("#12")
  await click(button("#13"))
  const tab = { kind: "change-request" as const, host: HOST, repo: REPO, number: 13 }
  expect(store.getState().center.tabs[tabId(tab)]).toEqual(tab)
})

test("merges reviews with comments by time and leaves unsubmitted reviews last", () => {
  const comments = [
    { id: "later", author: null, body: "Later", created_at: LATER, updated_at: LATER, url: null, can_edit: false, reactions: [] },
    { id: "first", author: null, body: "First", created_at: TIME, updated_at: TIME, url: null, can_edit: false, reactions: [] },
  ]
  const reviews = [
    { id: "pending", author: null, state: "pending" as const, body: "Draft", submitted_at: null, reactions: [] },
    { id: "between", author: null, state: "approved" as const, body: "Approved", submitted_at: "2026-11-11T00:00:00Z", reactions: [] },
  ]
  expect(conversationItems(comments, reviews).map(item => item.id)).toEqual(["comment:first", "review:between", "comment:later", "review:pending"])
})

test("an unconnected host offers settings without fetching pull requests", async () => {
  const open = mock()
  const paths: string[] = []
  await mount(<RepoPullRequests host={HOST} repo={REPO} branch="main" />, async path => {
    paths.push(path)
    return Response.json({ integrations: [DESCRIPTOR], connections: [{ ...CONNECTION, host: "another.example.test" }] })
  }, open)
  expect(paths).toEqual(["/api/integrations"])
  await click(button(`Connect ${HOST}`))
  expect(open).toHaveBeenCalledTimes(1)
})

test("rate-limited errors show the server sentence and retry time", async () => {
  const message = "Too many requests."
  await mount(<ChangeRequestChip host={HOST} repo={REPO} branch="main" />, async () => Response.json({ error: message, reason: "rate_limited", retry_at: LATER }, { status: 429 }))
  expect(document.querySelector('[role="alert"]')?.textContent).toContain(message)
  expect(document.querySelector("time")?.dateTime).toBe(LATER)
})

test("list appends cursor pages, deduplicates and resets when the filter changes", async () => {
  const queries: URLSearchParams[] = []
  await mount(<ChangeRequestList host={HOST} repo={REPO} capabilities={DESCRIPTOR.capabilities} />, async path => {
    const query = new URL(path, "http://localhost").searchParams
    queries.push(query)
    return Response.json(query.get("state") === "closed" ? { items: [], next_cursor: null } : query.has("cursor") ? { items: [REQUEST, NEWEST], next_cursor: null } : { items: [REQUEST], next_cursor: "next-page" })
  })
  await click(button("Load more"))
  expect(document.querySelectorAll("li")).toHaveLength(2)
  expect(queries[1]?.get("cursor")).toBe("next-page")
  await act(async () => {
    const select = document.querySelector("select")!
    select.value = "closed"
    select.dispatchEvent(new Event("change", { bubbles: true }))
  })
  expect(queries[2]?.get("state")).toBe("closed")
  expect(queries[2]?.has("cursor")).toBe(false)
  expect(document.querySelectorAll("li")).toHaveLength(0)
  expect(document.body.textContent).toContain("No pull requests.")
})

test("detail updates the tab title, renders remote images as links, and refreshes on focus", async () => {
  const tab = { kind: "change-request" as const, host: HOST, repo: REPO, number: REQUEST.number }
  let reads = 0
  const { store } = await mount(<ChangeRequestTab id={tabId(tab)} tab={tab} />, async path => {
    if (path === "/api/integrations") return Response.json({ integrations: [DESCRIPTOR], connections: [CONNECTION] })
    if (path.includes("/threads?")) return Response.json({ items: [] })
    reads++
    return Response.json({ ...DETAIL, body: `![Screenshot](https://${HOST}/image.png)` })
  })
  expect(store.getState().changeRequestTitles[tabId(tab)]).toBe(REQUEST.title)
  expect(document.querySelector("img")).toBeNull()
  expect(document.body.textContent).toContain("Remote image: Screenshot")
  expect(document.querySelector("h1")?.textContent).toBe(`#${REQUEST.number} ${REQUEST.title}`)
  await act(async () => { window.dispatchEvent(new Event("focus")) })
  expect(reads).toBe(2)
})

test("checks and file sections fetch independently and show their details", async () => {
  const tab = { kind: "change-request" as const, host: HOST, repo: REPO, number: REQUEST.number }
  await mount(<ChangeRequestTab id={tabId(tab)} tab={tab} />, async path => Response.json(path === "/api/integrations" ? { integrations: [DESCRIPTOR], connections: [CONNECTION] } : path.includes("/threads?") ? { items: [] } : path.includes("/checks?")
    ? { items: [{ name: "Build", status: "completed", conclusion: "failure", url: null, started_at: TIME, completed_at: LATER, summary: "Compilation failed." }] }
    : path.includes("/files?") ? { items: [{ path: "src/main.ts", previous_path: null, status: "modified", additions: 4, deletions: 2, binary: false }], truncated: true }
    : DETAIL))
  await click(button("Checks"))
  expect(document.body.textContent).toContain("Compilation failed.")
  await click(button("Files"))
  expect(document.body.textContent).toContain("src/main.ts")
  expect(document.body.textContent).toContain("+4")
  expect(document.body.textContent).toContain("The file list is truncated.")
})

test.each([false, true])("binary files fetch revisions and retain the sentence only on failure: %s", async fails => {
  const path = "assets/manual.pdf"
  const tab = { kind: "change-request" as const, host: HOST, repo: REPO, number: REQUEST.number }
  let reads = 0
  await mount(<ChangeRequestTab id={tabId(tab)} tab={tab} />, async url => {
    if (url === "/api/integrations") return Response.json({ integrations: [DESCRIPTOR], connections: [CONNECTION] })
    if (url.includes("/threads?")) return Response.json({ items: [] })
    if (url.includes("/files?")) return Response.json({ items: [{ path, previous_path: null, status: "modified", additions: 0, deletions: 0, binary: true }], truncated: false })
    if (url.includes("/file?")) {
      reads++
      return fails ? Response.json({ error: "File unavailable", reason: "not_found", retry_at: null }, { status: 404 })
        : Response.json({ path, old: null, new: null, old_size: 1024, new_size: 2048, binary: true, too_large: false })
    }
    return Response.json(DETAIL)
  })
  await click(button("Files"))
  expect(reads).toBe(0)
  await click(button(path))
  expect(reads).toBe(1)
  expect(document.body.textContent).toContain(fails ? BINARY_DIFF : NO_PREVIEW)
  if (!fails) {
    expect(document.body.textContent).toContain("1 kB")
    expect(document.body.textContent).toContain("2 kB")
    expect(button("Hex")).toBeDefined()
  }
})

test("polls every minute only while visible and removes the timer on unmount", async () => {
  const interval = spyOn(globalThis, "setInterval")
  const clear = spyOn(globalThis, "clearInterval")
  const hidden = Object.getOwnPropertyDescriptor(document, "hidden")
  const tab = { kind: "change-request" as const, host: HOST, repo: REPO, number: REQUEST.number }
  let reads = 0
  try {
    await mount(<ChangeRequestTab id={tabId(tab)} tab={tab} />, async path => {
      if (path === "/api/integrations") return Response.json({ integrations: [DESCRIPTOR], connections: [CONNECTION] })
      if (path.includes("/threads?")) return Response.json({ items: [] })
      reads++
      return Response.json(DETAIL)
    })
    const call = interval.mock.calls.find(call => call[1] === 60_000)
    expect(call).toBeDefined()
    const tick = call![0]
    await act(async () => { if (typeof tick === "function") tick() })
    expect(reads).toBe(2)
    await act(async () => {
      Object.defineProperty(document, "hidden", { configurable: true, value: true })
      document.dispatchEvent(new Event("visibilitychange"))
    })
    expect(clear).toHaveBeenCalled()
    await act(async () => { window.dispatchEvent(new Event("focus")) })
    expect(reads).toBe(2)
    await act(async () => {
      Object.defineProperty(document, "hidden", { configurable: true, value: false })
      document.dispatchEvent(new Event("visibilitychange"))
    })
    expect(reads).toBe(3)
    cleanup()
    const cleared = clear.mock.calls.length
    expect(cleared).toBeGreaterThanOrEqual(2)
    await act(async () => { window.dispatchEvent(new Event("focus")) })
    expect(reads).toBe(3)
  } finally {
    cleanup()
    interval.mockRestore()
    clear.mockRestore()
    if (hidden) Object.defineProperty(document, "hidden", hidden)
    else Reflect.deleteProperty(document, "hidden")
  }
})
