import { expect, test } from "bun:test"

import type { RevisionSource } from "@/media/model"
import { mintPage, pageFile, releasePage, remembersRemote, updateDraft, type PageFile } from "./page-client"

const CAPABILITY = "c".repeat(43)
const TREE = { id: "tree", root: "/project" }
const FILE: PageFile = { worktree: { base: "/api/n/self/worktrees/tree" }, path: "site/my page.html" }
const PAGE_URL = `/f/self/worktrees/tree/page/${CAPABILITY}/_/site/my%20page.html`
const REMOTE = { allowed: false, remembered: false }
const FOREIGN_PAGE = "The preview address belongs to another file."

type Sent = { path: string; init?: RequestInit }

function server(reply: unknown) {
  const sent: Sent[] = []
  const send = async (path: string, init?: RequestInit) => {
    sent.push({ path, init })
    return Response.json(reply)
  }
  return { sent, send }
}

test("a file shown in the chat resolves against the session's worktree", () => {
  expect(pageFile({ type: "file", path: "/project/site/my page.html" }, TREE)).toEqual(FILE)
  expect(pageFile({ type: "file", path: "site/index.html", worktreeId: "other", instance: "two" }, TREE)).toEqual({
    worktree: { base: "/api/n/self/worktrees/other", instance: "two" },
    path: "site/index.html"
  })
  expect(() => pageFile({ type: "file", path: "/elsewhere/index.html" }, TREE)).toThrow()
})

test("one side of a diff names the revision it reads", () => {
  const source: RevisionSource = { type: "revision", worktreeId: "tree", path: "index.html", target: "commit", revision: "HEAD", side: "old" }
  expect(pageFile(source, null).revision).toEqual({ target: "commit", revision: "HEAD", base: undefined, from: undefined, side: "old" })
})

test("mints a page for the file with the draft and remote choice", async () => {
  const { sent, send } = server({ url: PAGE_URL, capability: CAPABILITY, remote: REMOTE })
  const page = await mintPage(FILE, { draft: "<p>draft</p>", remote: "once" }, undefined, send)
  expect(page).toEqual({ url: PAGE_URL, capability: CAPABILITY, remote: REMOTE, worktree: FILE.worktree })
  expect(sent[0].path).toBe("/api/n/self/worktrees/tree/pages")
  expect(JSON.parse(String(sent[0].init?.body))).toEqual({ path: FILE.path, draft: "<p>draft</p>", remote: "once" })
})

test("a page on an instance carries the instance in its route and address", async () => {
  const file = { ...FILE, worktree: { ...FILE.worktree, instance: "two" } }
  const { sent, send } = server({ url: PAGE_URL.replace("/_/", "/two/"), capability: CAPABILITY, remote: REMOTE })
  await mintPage(file, { remote: "default" }, undefined, send)
  expect(sent[0].path).toBe("/api/n/self/worktrees/tree/pages?instance=two")
})

test.each([
  ["another file", PAGE_URL.replace("my%20page", "other")],
  ["another worktree", PAGE_URL.replace("/tree/", "/other/")],
  ["another instance", PAGE_URL.replace("/_/", "/two/")],
  ["a climbing path", PAGE_URL.replace("site/", "site/../site/")]
])("refuses a page address of %s", async (_, url) => {
  const { send } = server({ url, capability: CAPABILITY, remote: REMOTE })
  await expect(mintPage(FILE, { remote: "default" }, undefined, send)).rejects.toThrow(FOREIGN_PAGE)
})

test("drafts, releases and remembered choices go to the page's own routes", async () => {
  const page = { url: PAGE_URL, capability: CAPABILITY, remote: REMOTE, worktree: FILE.worktree }
  const { sent, send } = server({ remembered: true })
  await updateDraft(page, "<p>next</p>", undefined, send)
  releasePage(page, send)
  expect(await remembersRemote(FILE, undefined, send)).toBe(true)
  expect(sent.map(({ path, init }) => [init?.method ?? "GET", path])).toEqual([
    ["PUT", `/api/n/self/worktrees/tree/pages/${CAPABILITY}/draft`],
    ["DELETE", `/api/n/self/worktrees/tree/pages/${CAPABILITY}`],
    ["GET", "/api/n/self/worktrees/tree/remote-content?path=site%2Fmy+page.html"]
  ])
  expect(sent[0].init?.body).toBe("<p>next</p>")
})
