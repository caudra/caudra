import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { SELF_NODE } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import { projectsApi, type Project, type Worktree } from "@/projects/api"
import { workbenchClient } from "@/workbench/client"
import { button, cleanup, click, CONNECTION, DESCRIPTOR, HOST, mount, REPO } from "../testing"
import { FOLDER_NAME, MORE_OPTIONS } from "./clone"
import { orderedOwners, publishConnections, publishFailure, repositoryConnections } from "./model"
import { BROWSE, CloneForm, CloningProjects, CloneFromService, PARENT_DIRECTORY } from "./clone"
import { PUBLISH_TO, PublishRepository } from "./publish"

const TREE: Worktree = { id: "tree", root: "/code/app", branch: "main", main: true, sessions: [], remote: null }
const PROJECT: Project = { id: "project", name: "app", root: TREE.root, sessions: [], worktrees: [TREE] }
const DATA = { connections: [CONNECTION], integrations: [{ ...DESCRIPTOR, capabilities: { ...DESCRIPTOR.capabilities, repositories: true } }] }
const REPOSITORY = { path: REPO, description: null, private: true, url: `https://${HOST}/${REPO}`, clone_urls: { https: `https://${HOST}/${REPO}.git`, ssh: null }, default_branch: "main", updated_at: null }
const CLONE = { id: "clone-id", https_url: REPOSITORY.clone_urls.https, ssh_url: null, parent: "/code", name: "app" }
const PICKED = "/code/clones"
const FAILURE = "The remote refused the push"
const CANCELLED = "Clone cancelled"
const REFS = { branches: [], remotes: [], tags: [], current: "main", upstream: null, remote_names: [] }
const OWNER = { id: "me", login: "alex", name: null, kind: "user" as const }
const STORAGE = { getItem: () => "device-token", setItem: () => {}, removeItem: () => {} }
const originalFetch = globalThis.fetch
afterEach(() => { globalThis.fetch = originalFetch; cleanup() })

test("repository capability gates clone and publish, and owners sort user first", () => {
  expect(repositoryConnections({ ...DATA, integrations: [DESCRIPTOR] })).toEqual([])
  expect(publishConnections(DATA, null)).toHaveLength(1)
  expect(publishConnections(DATA, { host: HOST.toUpperCase(), path: REPO })).toEqual([])
  expect(publishConnections(DATA, { host: "other.example.test", path: REPO })).toHaveLength(1)
  expect(orderedOwners([{ ...OWNER, id: "group", login: "a-team", kind: "group" }, OWNER])[0]).toEqual(OWNER)
  expect(publishFailure(REPO, "origin", FAILURE)).toBe(`Created ${REPO} and added it as remote "origin", but the push failed: ${FAILURE}`)
})

test("clone and publish buttons stay absent without the repository capability", async () => {
  await mount(<><CloneFromService onClick={() => {}} /><PublishRepository tree={TREE} /></>, async () => Response.json({ ...DATA, integrations: [DESCRIPTOR] }))
  expect(button("Clone from a service")).toBeUndefined()
  expect(button(PUBLISH_TO)).toBeUndefined()
})

test.each([[], ["origin"]].map(remotes => ({ remotes })))("publish uses a private user-owned repository, retains partial success and retries only the push: %j", async ({ remotes }) => {
    const requests: { path: string; body: unknown }[] = []
    let created = 0
    const remote = remotes.length ? DESCRIPTOR.id : "origin"
    const fetch: Parameters<typeof mount>[1] = async (path, init) => {
      const url = new URL(path, "http://localhost")
      if (init?.method === "POST") requests.push({ path: url.pathname, body: JSON.parse(String(init.body)) })
      if (url.pathname === "/api/integrations") return Response.json(DATA)
      if (url.pathname.endsWith("/owners")) return Response.json({ items: [OWNER] })
      if (url.pathname.endsWith("/repositories")) { created++; return Response.json(REPOSITORY) }
      if (url.pathname.endsWith("/git/refs")) return Response.json({ ...REFS, remote_names: remotes })
      if (url.pathname.endsWith("/git/publish")) return Response.json({ remote, pushed: false, output: FAILURE })
      if (url.pathname.endsWith("/git/push")) return Response.json({ stdout: "", stderr: "", truncated: false })
      return Response.json([])
    }
    globalThis.fetch = fetch as typeof globalThis.fetch
    await mount(<PublishRepository tree={TREE} />, fetch)
    await click(button(`${PUBLISH_TO} ${DESCRIPTOR.name}`))
    await act(async () => { document.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })) })
    expect(document.querySelector('[role="alert"]')?.textContent).toBe(publishFailure(REPO, remote, FAILURE))
    expect(requests[0]?.body).toEqual({ owner: OWNER.id, name: "app", private: true, description: null })
    expect(requests[1]?.body).toEqual({ https_url: REPOSITORY.clone_urls.https, ssh_url: null, remote })
    await click(button("Retry push"))
    expect(created).toBe(1)
    expect(requests[2]).toEqual({ path: `/api/n/self/worktrees/${TREE.id}/git/push`, body: { remote, set_upstream: true } })
    expect(document.querySelector('[role="dialog"]')).toBeNull()
})

test("browse fills the parent directory with the folder chosen, and only the picker closes", async () => {
  const listed: (string | null)[] = []
  await mount(<CloneForm node={SELF_NODE} parent="/code" close={() => {}} />, async (path) => {
    const url = new URL(path, "http://localhost")
    if (url.pathname === "/api/integrations") return Response.json(DATA)
    if (url.pathname.endsWith("/folders")) {
      listed.push(url.searchParams.get("path"))
      return Response.json({ path: PICKED, parent: "/code", repository: false, folders: [], truncated: false, home: null, roots: null })
    }
    return Response.json({ items: [], next_cursor: null })
  })
  const labelled = (text: string) => [...document.querySelectorAll("label")].find(label => label.textContent?.startsWith(text))
  expect(labelled("Machine")).toBeUndefined()
  expect(labelled(FOLDER_NAME)).toBeUndefined()
  await click(button(MORE_OPTIONS))
  expect(labelled(FOLDER_NAME)).toBeDefined()
  await click(button(BROWSE))
  await click(document.querySelector<HTMLElement>('[data-testid="folder-pick"]')!)
  expect(listed).toEqual(["/code"])
  expect(document.querySelector('[data-testid="folder-picker"]')).toBeNull()
  const label = [...document.querySelectorAll("label")].find(label => label.textContent === PARENT_DIRECTORY)!
  expect((document.getElementById(label.htmlFor) as HTMLInputElement).value).toBe(PICKED)
  expect(document.querySelector('[role="dialog"]')).not.toBeNull()
})

test("clone rows support cancellation and retry without losing the destination", async () => {
  let finish!: (response: Response) => void
  let attempts = 0
  const { store } = await mount(<CloningProjects node={SELF_NODE} />, async (path, init) => {
    if (path.endsWith("/clone") && init?.method === "POST") { attempts++; return new Promise(resolve => { finish = resolve }) }
    if (init?.method === "DELETE") { finish(new Response(CANCELLED, { status: 409 })); return new Response(null, { status: 204 }) }
    if (path.endsWith("/projects")) return Response.json([PROJECT])
    return Response.json({ sessions: [], nextCursor: null })
  })
  let cloning!: Promise<void>
  await act(async () => { cloning = store.getState().cloneProject(CLONE) })
  expect(document.body.textContent).toContain("Cloning…")
  await click(button("Cancel")); await cloning
  expect(document.querySelector('[role="alert"]')?.textContent).toBe(CANCELLED)
  await click(button("Retry"))
  expect(attempts).toBe(2)
  expect(store.getState().clones[CLONE.id]?.request).toEqual(CLONE)
  await act(async () => finish(Response.json(PROJECT)))
  expect(store.getState().group?.root).toBe(TREE.root)
  expect(document.querySelector('[data-testid="cloning-project"]')).toBeNull()
})

test("node clients route clone, cancellation, upstream, templates and dirty switch through the selected instance", async () => {
  const calls: { url: URL; init?: RequestInit }[] = []
  const node = testNodeId("node")
  const fetch = async (path: string, init?: RequestInit) => {
    calls.push({ url: new URL(path, "http://localhost"), init })
    if (path.includes("change-request-templates")) return Response.json({ items: [] })
    if (path.includes("git/switch")) return Response.json({ stdout: "", stderr: "", truncated: false })
    return Response.json(PROJECT)
  }
  const api = projectsApi(fetch, STORAGE, node, "instance")
  await api.clone(CLONE); await api.cancelClone(CLONE.id); await api.createWorktree(PROJECT.id, "fix", "review/fix", "review/fix")
  const client = workbenchClient(TREE.id, { fetch, token: () => "device-token", node, instance: "instance" })
  await client.templates("main", { files: ["template.md"], directories: [], preferred: null })
  await client.switchBranch("review/fix", "merge request !12")
  expect(calls.every(call => call.url.pathname.startsWith(`/api/n/${node}/`) && call.url.searchParams.get("instance") === "instance")).toBe(true)
  expect(JSON.parse(String(calls[2]?.init?.body))).toEqual({ branch: "fix", base: "review/fix", upstream: "review/fix" })
  expect(calls[3]?.url.searchParams.get("files")).toBe('["template.md"]')
  expect(JSON.parse(String(calls[4]?.init?.body))).toEqual({ branch: "review/fix", refuse_dirty: "merge request !12" })
})
