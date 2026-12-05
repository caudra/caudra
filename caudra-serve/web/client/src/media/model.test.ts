import { expect, test } from "bun:test"

import { nodeIdSchema } from "@/lib/node"
import { baseName } from "@/lib/paths"
import { sourceUrl } from "./source"
import {
  documentMedia,
  fileMedia,
  markdownImagePath,
  mediaKey,
  outputMedia,
  previewKind,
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

test("a sheet call shows the workbook version it left, named for its file, with its cells", () => {
  const path = "/project/books/budget.xlsx"
  const preview = { sheet: "Q1", range: "A1:B1", rows: [["Item", "Cost"]] }
  expect(outputMedia({ Sheet: { action: "set", path, media: MEDIA, sheets: ["Q1"], preview, text: "" } })).toEqual([
    { kind: "sheet", title: "budget.xlsx", source: { type: "media", ...MEDIA }, path, preview }
  ])
})

test("a drawing call shows the drawing version it read or left, named for its file, framed where it asked", () => {
  const path = "/project/flows/flow.excalidraw"
  const camera = { x: -40, y: 0, width: 800, height: 600 }
  expect(outputMedia({ Drawing: { action: "add", path, media: MEDIA, added: ["a"], camera, text: "" } })).toEqual([
    { kind: "drawing", title: "flow.excalidraw", source: { type: "media", ...MEDIA }, path, camera }
  ])
})

test("a typst preview shows each page image it rendered, named for its file and page", () => {
  const png = { type: "media" as const, media_type: "image/png", ...MEDIA }
  const svg = { type: "media" as const, media_type: "image/svg+xml", ...MEDIA }
  const output = { action: "preview" as const, path: "/project/report.typ", pages: 5, shown: [2, 5], previews: [png, svg], errors: 0, warnings: 0, text: "" }
  expect(outputMedia({ Typst: output })).toEqual([
    { kind: "image", title: "report.typ, page 2", source: png },
    { kind: "svg", title: "report.typ, page 5", source: svg }
  ])
})

test("a pdf render shows each page image it drew, named for its file and page", () => {
  const png = { type: "media" as const, media_type: "image/png", ...MEDIA }
  const output = { action: "render" as const, path: "/project/paper.pdf", pages: 1, shown: [3], previews: [png], text: "" }
  expect(outputMedia({ Pdf: output })).toEqual([{ kind: "image", title: "paper.pdf, page 3", source: png }])
})

test.each([
  [{ filename: "books/Budget.XLSX" }, "sheet"],
  [{ contentType: "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" }, "sheet"],
  [{ filename: "flows/Flow.Excalidraw" }, "drawing"],
  [{ contentType: "application/vnd.excalidraw+json" }, "drawing"],
  [{ filename: "books/budget.ods" }, null]
] as const)("%o previews as %p", (hint, kind) => {
  expect(previewKind(hint)).toBe(kind)
})

test.each(["/project/site/index.html", "/project/site/Legacy.HTM"])("%s opens as a worktree page", (path) => {
  const source = { type: "file", path, worktreeId: TREE.id }
  expect(fileMedia(path, { worktreeId: TREE.id })).toMatchObject({ kind: "html", title: baseName(path), source })
})

test("a written or read HTML file shows the file, not a stored page", () => {
  const path = "/project/site/index.html"
  const written = outputMedia({ WriteCode: { path, byte_count: 1, lines: [] } })
  const read = outputMedia({ ReadCode: { path, start_line: 1, lines: [], total_lines: 0, instructions: null } })
  for (const media of [written, read]) expect(media).toEqual([{ kind: "html", title: "index.html", source: { type: "file", path } }])
})

test("a page an agent declared HTML stays HTML whatever its name", () => {
  expect(previewKind({ declared: "html", filename: "notes.md" })).toBe("html")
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
  { type: "file", path: "image.png", worktreeId: TREE.id },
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
