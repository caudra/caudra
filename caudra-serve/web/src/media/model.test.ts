import { expect, test } from "bun:test"

import { Refused } from "@/lib/api"
import { nodeIdSchema } from "@/lib/node"
import { SignedOut } from "@/store/shell"
import { frameTicket, mediaError, UNAVAILABLE } from "./client"
import { sourceUrl } from "./source"
import {
  documentMedia,
  markdownImagePath,
  mediaKey,
  outputMedia,
  previewLink,
  promptMedia,
  worktreeImageUrl
} from "./model"
import type { MediaSource } from "./model"
import { frameTicketUrl, mediaUrl } from "./schema"

const HASH = "a".repeat(64)
const MEDIA = { sha256: HASH, bytes: 42, width: 640, height: 480 }
const TREE = { id: "tree 1", root: "/project" }
const CWD = "/project/docs"
const NODE = nodeIdSchema.parse("a".repeat(43))
const INSTANCE = "first-instance"
const OTHER_INSTANCE = "second-instance"

test("stored image, saved image, and HTML select their content hashes", () => {
  const image = outputMedia({
    Image: { source: { type: "media", media_type: "image/png", ...MEDIA }, text: "Chart" }
  })[0]
  expect(mediaKey(image)).toBe(`::${HASH}`)
  expect(
    outputMedia({ SavedImage: { path: "/changed.png", text: "Chart", media: MEDIA } })[0].source
  ).toEqual({ type: "media", ...MEDIA })
  expect(
    outputMedia({ HtmlRender: { title: null, media: MEDIA, bytes: MEDIA.bytes } })[0]
  ).toMatchObject({ kind: "html", source: { sha256: HASH } })
})

test("inline images remain available and unknown document bytes are explicit", () => {
  expect(promptMedia({ type: "image", data: "aGVsbG8=", mimeType: "image/png" })[0]).toMatchObject({
    source: { type: "base64" }
  })
  expect(
    documentMedia([{ url: "attachment:report", filename: "report.pdf", page_count: 2 }])[0]
  ).toMatchObject({ kind: "pdf", source: null })
  expect(
    promptMedia({
      type: "image",
      data: "",
      mimeType: "image/png",
      _meta: { caudra: { media: { ...MEDIA, sha256: "invalid" } } }
    })
  ).toEqual([])
})

test("media links are validated and contain no token", () => {
  expect(mediaUrl(HASH)).toBe(`/api/n/self/media/${HASH}`)
  expect(frameTicketUrl(HASH)).toBe(`/api/n/self/media/${HASH}/frame-ticket`)
  expect(previewLink("/sessions/session", HASH)).toBe(
    `/sessions/session?panel=preview&media=${HASH}`
  )
  expect(() => mediaUrl("../secret")).toThrow()
  expect(() => previewLink("/sessions/session", "A".repeat(64))).toThrow()
})

test("media and worktree URLs retain their selected instance", () => {
  expect(mediaUrl(HASH, NODE, INSTANCE)).toBe(`/api/n/${NODE}/media/${HASH}?instance=${INSTANCE}`)
  expect(frameTicketUrl(HASH, NODE, INSTANCE)).toBe(`/api/n/${NODE}/media/${HASH}/frame-ticket?instance=${INSTANCE}`)
  expect(worktreeImageUrl("image.png", TREE, NODE, INSTANCE)).toBe(`/api/n/${NODE}/worktrees/tree%201/read?path=image.png&instance=${INSTANCE}`)
})

test.each<MediaSource>([
  { type: "file", path: "image.png", worktreeId: TREE.id, includeIgnored: true },
  { type: "media", ...MEDIA },
  { type: "revision", path: "image.png", worktreeId: TREE.id, target: "working", side: "new" }
])("source routing takes precedence over the worktree and context for $type", (source) => {
  const tree = { ...TREE, node: NODE, instance: INSTANCE }
  expect(sourceUrl(source, null, NODE, OTHER_INSTANCE)).toEndWith(`instance=${OTHER_INSTANCE}`)
  expect(sourceUrl(source, tree, undefined, OTHER_INSTANCE)).toEndWith(`instance=${INSTANCE}`)
  expect(sourceUrl({ ...source, node: NODE, instance: OTHER_INSTANCE }, tree)).toEndWith(`instance=${OTHER_INSTANCE}`)
  expect(sourceUrl({ ...source, node: NODE, instance: INSTANCE })).toStartWith(`/api/n/${NODE}/`)
})

test.each<MediaSource>([
  { type: "file", path: "image.png", worktreeId: TREE.id },
  { type: "media", ...MEDIA }
])("media keys separate identical $type sources on different targets", (source) => {
  const item = { kind: "image" as const, title: "Image", source }
  const key = mediaKey(item)
  expect(mediaKey({ ...item, source: { ...source, node: NODE } })).not.toBe(key)
  expect(mediaKey({ ...item, source: { ...source, instance: INSTANCE } })).not.toBe(key)
  expect(mediaKey({ ...item, source: { ...source, instance: INSTANCE } })).not.toBe(mediaKey({ ...item, source: { ...source, instance: OTHER_INSTANCE } }))
})

test.each([
  ["audio", "audio/wav", "audio"],
  ["image", "image/svg+xml", "svg"]
] as const)("stored %s attachments select the %s viewer", (type, mimeType, kind) => {
  expect(
    promptMedia({ type, mimeType, data: "", _meta: { caudra: { media: MEDIA } } })[0]
  ).toMatchObject({ kind, source: { type: "media", sha256: HASH } })
})

test.each([
  "../secret.png",
  "/elsewhere/image.png",
  "nested/../../secret.png",
  "nested\\image.png"
])("legacy file %s cannot escape its worktree", (path) => {
  expect(worktreeImageUrl(path, TREE)).toBeNull()
})

test("legacy image paths use the scoped authenticated file endpoint", () => {
  expect(worktreeImageUrl("/project/images/my image.png", TREE)).toBe(
    "/api/n/self/worktrees/tree%201/read?path=images%2Fmy+image.png"
  )
  expect(worktreeImageUrl("image.png", null)).toBeNull()
})

test.each([
  ["chart.png", "/project/docs/chart.png"],
  ["./images/my%20chart.png", "/project/docs/images/my chart.png"],
  ["../chart.png?raw=1#top", "/project/chart.png"],
  ["/project/out/chart.png", "/project/out/chart.png"],
  ["/elsewhere/../project/chart.png", "/project/chart.png"]
])("Markdown image %s resolves against the session directory", (src, path) => {
  expect(markdownImagePath(src, CWD)).toBe(path)
})

test.each([
  ["", CWD],
  ["https://example.com/chart.png", CWD],
  ["//example.com/chart.png", CWD],
  ["data:image/png;base64,AAAA", CWD],
  ["file:///project/chart.png", CWD],
  ["../../../chart.png", CWD],
  ["%E0%A4%A.png", CWD],
  ["chart.png", null]
])("Markdown image %s names no local file", (src, cwd) => {
  expect(markdownImagePath(src, cwd)).toBeNull()
})

test("every frame mount and reload obtains a new ticket", async () => {
  const requests: RequestInit[] = []
  const urls = ["x".repeat(43), "y".repeat(43)].map(
    (ticket) => `${mediaUrl(HASH)}/frame?ticket=${ticket}`
  )
  const send = async (path: string, init?: RequestInit) => {
    expect(path).toBe(frameTicketUrl(HASH))
    requests.push(init!)
    return Response.json({ url: urls[requests.length - 1] })
  }
  const signal = new AbortController().signal
  expect(await frameTicket(HASH, signal, send)).toBe(urls[0])
  expect(await frameTicket(HASH, signal, send)).toBe(urls[1])
  expect(requests).toEqual([
    { method: "POST", signal },
    { method: "POST", signal }
  ])
})

test.each([
  "https://outside.test/frame",
  `/api/n/self/media/${"b".repeat(64)}/frame?ticket=${"x".repeat(43)}`
])("ticket response %s cannot navigate to another resource", async (url) => {
  await expect(
    frameTicket(HASH, new AbortController().signal, async () => Response.json({ url }))
  ).rejects.toThrow()
})

test.each([404, 410])("missing media status %s has a stable placeholder", (status) => {
  expect(mediaError(new Refused("Not found", status))).toBe(UNAVAILABLE)
  expect(mediaError(Object.assign(new Error("PDF missing"), { status }))).toBe(UNAVAILABLE)
})

test("expired sign-in and failed reads are not called missing media", () => {
  expect(mediaError(new SignedOut())).toBe("Sign in to view this media.")
  expect(mediaError(new Error("Network unavailable"))).toBe("Network unavailable")
})
