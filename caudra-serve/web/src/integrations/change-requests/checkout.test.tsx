import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import type { Project, Worktree } from "@/projects/api"
import { nodeIdSchema } from "@/lib/node"
import { button, cleanup, click, HOST, mount, REPO } from "../testing"
import type { CheckoutSource } from "@/integrations/schema"
import { CheckoutRequest } from "./checkout"
import { checkoutPlan, checkoutRemote, checkoutTarget } from "./checkout-model"

const TREE: Worktree = { id: "tree", root: "/code/app", branch: "main", main: true, sessions: [], remote: { host: HOST, path: REPO } }
const SOURCE: CheckoutSource = { fetch_ref: "refs/pull/12/head", head_ref: "fix/reconnect", head_sha: "abc", same_repository: false }
const REQUEST = { host: HOST, repo: REPO, number: 12 }
const project = (id: string, tree: Worktree): Project => ({ id, name: id, root: tree.root, sessions: [], worktrees: [tree] })
const originalFetch = globalThis.fetch
afterEach(() => { globalThis.fetch = originalFetch; cleanup() })

test.each(["fix/reconnect", "../../x.lock", "--flags @{x}", "世界", "x".repeat(200)])("fork checkout bounds and sanitizes %s under refs/heads/pr", head_ref => {
  const plan = checkoutPlan({ ...SOURCE, head_ref }, 12, "review")
  expect(plan.branch).toMatch(/^pr\/12-[A-Za-z0-9-]{1,80}$/)
  expect(plan.refspec).toBe(`${SOURCE.fetch_ref}:refs/heads/${plan.branch}`)
  expect(plan.upstream).toBeUndefined()
  expect(plan.base).toBe(plan.branch)
})

test("same-repository checkout fetches to and tracks the selected remote", () => {
  expect(checkoutPlan({ ...SOURCE, same_repository: true }, 12, "review")).toEqual({ branch: "fix/reconnect", upstream: "review/fix/reconnect", base: "review/fix/reconnect", refspec: "refs/heads/fix/reconnect:refs/remotes/review/fix/reconnect" })
})

test("remote matching ignores host case, keeps ports and paths, and takes the first matching name", () => {
  const remotes = [{ name: "wrong", host: `${HOST}:443`, path: REPO }, { name: "review", host: HOST.toUpperCase(), path: REPO }, { name: "origin", host: HOST, path: REPO }]
  expect(checkoutRemote({ ...TREE, remotes }, REQUEST, ["origin", "review"])).toBe("review")
  expect(checkoutRemote({ ...TREE, remotes }, { ...REQUEST, repo: "other/repo" }, ["origin"])).toBeNull()
  expect(checkoutRemote({ ...TREE, remotes: [] }, REQUEST, ["origin"])).toBeNull()
})

test.each([[], ["origin"], ["origin", "review"]].map(names => ({ names })))("older nodes permit checkout only with a single remote: %j", ({ names }) => {
  expect(checkoutRemote(TREE, REQUEST, names)).toBe(names.length === 1 ? names[0]! : null)
})

test("matching projects prefer the current worktree and retain node identity", () => {
  const remote = { ...TREE, node: nodeIdSchema.parse("r".repeat(43)), instance: "i-1" }
  const projects = [project("first", TREE), project("second", remote)]
  expect(checkoutTarget(projects, REQUEST, remote)?.project.id).toBe("second")
  expect(checkoutTarget(projects, { ...REQUEST, repo: "other/repo" }, TREE)).toBeNull()
  expect(checkoutTarget([project("secondary", { ...TREE, remote: null, remotes: [{ name: "review", host: HOST, path: REPO }] })], REQUEST, null)?.project.id).toBe("secondary")
})

test("checkout without a matching project is disabled with the required explanation", async () => {
  await mount(<CheckoutRequest request={REQUEST} />, async () => Response.json({}))
  expect(button("Check out").disabled).toBe(true)
  expect(button("Check out").closest("[title]")?.getAttribute("title")).toBe(`Open a project whose remote is ${HOST}/${REPO} to check this out`)
})

test.each([true, false])("checkout sends the selected remote and refspec before showing the node's 409 inline (same repository=%s)", async same_repository => {
  const refusal = "Branch already tracks another upstream"
  const requests: { path: string; body: unknown }[] = []
  const fetch: Parameters<typeof mount>[1] = async (path, init) => {
    if (init?.method === "POST") requests.push({ path, body: JSON.parse(String(init.body)) })
    if (path.includes("checkout-source")) return Response.json({ ...SOURCE, same_repository })
    if (path.endsWith("git/refs")) return Response.json({ branches: [], remotes: [], tags: [], current: "main", upstream: null, remote_names: ["origin", "review"] })
    if (path.endsWith("git/fetch")) return Response.json({ stdout: "", stderr: "", truncated: false })
    return new Response(refusal, { status: 409 })
  }
  globalThis.fetch = fetch as typeof globalThis.fetch
  const { store } = await mount(<CheckoutRequest request={REQUEST} />, fetch)
  await act(async () => store.setState({ projectTree: [project("project", { ...TREE, remotes: [{ name: "review", host: HOST, path: REPO }] })] }))
  await act(async () => button("Check out").dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })))
  const item = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find(item => item.textContent?.startsWith("In a new worktree"))!
  await click(item)
  const plan = checkoutPlan({ ...SOURCE, same_repository }, REQUEST.number, "review")
  expect(requests).toEqual([
    { path: "/api/n/self/worktrees/tree/git/fetch", body: { remote: "review", refspec: plan.refspec } },
    { path: "/api/n/self/projects/project/worktrees", body: { branch: plan.branch, base: plan.base, ...(plan.upstream ? { upstream: plan.upstream } : {}) } },
  ])
  expect(document.querySelector('[role="alert"]')?.textContent).toBe(refusal)
  expect(button("Checking out…")).toBeUndefined()
})
