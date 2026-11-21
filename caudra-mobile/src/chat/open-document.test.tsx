import { beforeEach, expect, jest, test } from "@jest/globals"

import type { MediaItem } from "@/media/model"
import { openDocument } from "~/chat/open-document"

type Document = Exclude<MediaItem, { kind: "image" }>
const mockDeletes = jest.fn<(path: string) => void>()
const mockPreview = jest.fn<(path: string, options: { title: string; mimeType?: string }) => void>()
const mockWrite = jest.fn<() => Promise<void>>()
jest.mock("expo-file-system", () => ({
  Paths: { cache: "cache" },
  Directory: class {
    exists = true
    path: string
    constructor(...parts: (string | { path: string })[]) { this.path = parts.map(p => typeof p === "string" ? p : p.path).join("/") }
    create() {}
    delete() { mockDeletes(this.path) }
  },
  File: class {
    path: string
    constructor(dir: { path: string }, name: string) { this.path = `${dir.path}/${name}` }
    create() {}
    write = mockWrite
    preview(options: { title: string; mimeType?: string }) { mockPreview(this.path, options) }
  },
}))
jest.mock("@/lib/random-id", () => ({ randomId: () => "unique" }))

const ROOT = "cache/chat-previews/server"
const GENERIC = "application/octet-stream"
function document(kind: Document["kind"]): Document {
  const source = { type: "media" as const, sha256: "a".repeat(64), bytes: 0 }
  return { kind, source, title: `../../folder\\..unsafe?name.${kind}`, ...(kind === "pdf" && { pages: 1 }) } as Document
}
function response(type: string) {
  const res = new Response(null, { headers: { "Content-Type": type } })
  res.arrayBuffer = async () => new ArrayBuffer(0)
  return res
}
beforeEach(() => { jest.clearAllMocks() })

test.each<[Document["kind"], string, string | undefined]>([
  ["csv", GENERIC, "text/csv"], ["tsv", GENERIC, "text/tab-separated-values"], ["markdown", GENERIC, "text/markdown"],
  ["pdf", GENERIC, "application/pdf"], ["html", "text/html", "text/plain"], ["svg", "image/svg+xml", "text/plain"],
  ["audio", GENERIC, undefined], ["video", "audio/ogg", undefined], ["audio", "audio/mpeg", "audio/mpeg"], ["video", "video/mp4; codecs=avc1", "video/mp4"],
])("%s uses the correct preview type with header %s", async (kind, header, mimeType) => {
  const item = document(kind)
  await openDocument("server", response(header), item, new AbortController().signal)
  const suffix = kind === "html" || kind === "svg" ? ".txt" : ""
  expect(mockPreview).toHaveBeenCalledWith(`${ROOT}/unique/unsafe_name.${kind}${suffix}`, { title: item.title, mimeType })
  expect(mockDeletes.mock.calls).toEqual([[ROOT]])
  expect(mockDeletes.mock.invocationCallOrder[0]).toBeLessThan(mockPreview.mock.invocationCallOrder[0]!)
})

test("abort during the write removes the partial copy without handing it to a viewer", async () => {
  const controller = new AbortController()
  mockWrite.mockImplementationOnce(async () => controller.abort())
  await expect(openDocument("server", response(GENERIC), document("pdf"), controller.signal)).rejects.toBeDefined()
  expect(mockDeletes.mock.calls).toEqual([[ROOT], [`${ROOT}/unique`]])
  expect(mockPreview).not.toHaveBeenCalled()
})
