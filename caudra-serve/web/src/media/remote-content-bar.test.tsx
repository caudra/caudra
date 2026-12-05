import { afterEach, expect, mock, spyOn, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { ALWAYS_REMOTE, BLOCK_REMOTE, blockedText, FETCH_BLOCKED, LOAD_REMOTE, REMOTE_ALLOWED_FILE, REMOTE_ALLOWED_VIEW, RemoteContentBar, RemoteContentShield } from "./remote-content-bar"
import { useRemoteContent, type RemoteTarget } from "./remote-content"

const TARGET: RemoteTarget = { worktree: { base: "/api/n/self/worktrees/tree" }, path: "notes/readme.md" }
const REMOTE_CONTENT = "/api/n/self/worktrees/tree/remote-content"
const NO_CONTENT = 204
const HOSTS = ["cdn.example", "fonts.example"]
const mounted: Root[] = []

globalThis.IS_REACT_ACT_ENVIRONMENT = true

type Request = { method: string; path: string; body?: unknown }

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  mock.restore()
})

function node(remembered: boolean) {
  const requests: Request[] = []
  spyOn(globalThis, "fetch").mockImplementation((async (input: RequestInfo | URL, init?: RequestInit) => {
    const method = init?.method ?? "GET"
    requests.push({ method, path: String(input), ...(init?.body !== undefined && { body: JSON.parse(String(init.body)) }) })
    return method === "GET" ? Response.json({ remembered }) : new Response(null, { status: NO_CONTENT })
  }) as typeof fetch)
  return requests
}

function Viewer({ blocked, fetch }: { blocked: number; fetch: number }) {
  const remote = useRemoteContent(TARGET)
  return (
    <>
      <RemoteContentShield remote={remote} />
      <RemoteContentBar blocked={blocked} hosts={HOSTS} fetch={fetch} remote={remote} />
    </>
  )
}

async function mount(blocked: number, fetch = 0) {
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(<Viewer blocked={blocked} fetch={fetch} />))
}

function button(label: string) {
  return [...document.querySelectorAll("button")].find((candidate) => candidate.textContent === label || candidate.getAttribute("aria-label") === label)
}

async function click(label: string) {
  await act(async () => button(label)!.click())
}

test.each([
  [1, [], "Remote content blocked: 1 item. Loading it tells those servers you opened this file."],
  [2, ["a.example"], "Remote content blocked: 2 items from a.example. Loading it tells those servers you opened this file."],
  [9, ["a.example", "b.example", "c.example", "d.example"], "Remote content blocked: 9 items from a.example, b.example (+2 more). Loading it tells those servers you opened this file."]
])("%i blocked from %j reads plainly", (blocked, hosts, text) => {
  expect(blockedText(blocked, hosts)).toBe(text)
})

test("nothing blocked shows no bar and no shield", async () => {
  node(false)
  await mount(0)
  expect(document.body.textContent).toBe("")
})

test("a page that tried to fetch says previews block it", async () => {
  node(false)
  await mount(0, 1)
  expect(document.body.textContent).toBe(FETCH_BLOCKED)
})

test("loading once allows the view without remembering the file", async () => {
  const requests = node(false)
  await mount(2)
  await click(LOAD_REMOTE)
  expect(document.body.textContent).not.toContain(LOAD_REMOTE)
  expect(button(REMOTE_ALLOWED_VIEW)).toBeDefined()
  expect(requests.map(({ method }) => method)).toEqual(["GET"])
})

test("always remembers the file, and blocking again forgets it", async () => {
  const requests = node(false)
  await mount(2)
  await click(ALWAYS_REMOTE)
  expect(requests.at(-1)).toEqual({ method: "PUT", path: REMOTE_CONTENT, body: { path: TARGET.path } })
  await click(REMOTE_ALLOWED_FILE)
  await click(BLOCK_REMOTE)
  expect(requests.at(-1)).toEqual({ method: "DELETE", path: REMOTE_CONTENT, body: { path: TARGET.path } })
  expect(document.body.textContent).toContain(LOAD_REMOTE)
})

test("a file the node remembers loads remote content from the start", async () => {
  const requests = node(true)
  await mount(2)
  expect(requests).toEqual([{ method: "GET", path: `${REMOTE_CONTENT}?path=notes%2Freadme.md` }])
  expect(button(REMOTE_ALLOWED_FILE)).toBeDefined()
  expect(document.body.textContent).not.toContain(LOAD_REMOTE)
})
