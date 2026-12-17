import { afterEach, expect, mock, spyOn, test } from "bun:test"

import { Refused } from "@/lib/api"
import { clip } from "@/lib/clip"
import { SignedOut } from "@/store/shell"
import { changedSince, downloadFile, frameTicket, MAX_ERROR_CHARS, MAX_REFUSAL_BYTES, mediaError, mediaRequest, rangedUrl, svgFrameTicket, UNAVAILABLE } from "./client"
import { framePath } from "@/lib/node"
import type { FileSource } from "@/media/model"
import { frameTicketUrl, mediaUrl } from "@/media/schema"

const HASH = "a".repeat(64)
const VERSION = "c".repeat(32)
const STREAMED: FileSource = { type: "file", path: "big report.pdf", worktreeId: "tree" }
const PREVIEW = "/api/n/self/worktrees/tree/preview?path=big+report.pdf"
const DOWNLOAD = `/f/self/worktrees/tree/download?path=big+report.pdf&ticket=${"x".repeat(43)}`
const SERVER_ERROR = 500
const SERVER_ERROR_TEXT = "Internal Server Error"

afterEach(() => mock.restore())

test.each(["frame", "svg-frame"])("%s checks the presenting session first on both requests", async kind => {
  const path = `${mediaUrl(HASH)}/${kind}`
  const url = `${framePath(path)}?ticket=${"x".repeat(43)}`
  const send = async (target: string) => {
    expect(target).toBe(`${path}-ticket?in_session=example`)
    return Response.json({ url })
  }
  const signal = new AbortController().signal
  const frame = kind === "frame" ? await frameTicket(HASH, signal, send, undefined, "example") :
    await svgFrameTicket({ type: "media", sha256: HASH, bytes: 42 }, signal, null, send, undefined, "example")
  expect(frame).toBe(`${url}&in_session=example`)
})

test("every frame mount and reload obtains a new ticket", async () => {
  const requests: RequestInit[] = []
  const urls = ["x".repeat(43), "y".repeat(43)].map(
    (ticket) => `${framePath(mediaUrl(HASH))}/frame?ticket=${ticket}`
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
  `/f/self/media/${"b".repeat(64)}/frame?ticket=${"x".repeat(43)}`,
  `${mediaUrl(HASH)}/frame?ticket=${"x".repeat(43)}`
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

test("a read that failed at length shows only the start of why", () => {
  const why = "x".repeat(MAX_ERROR_CHARS * 2)

  expect(mediaError(new Error(why))).toBe(clip(why, MAX_ERROR_CHARS))
})

test("a read the server refused at length is read no further and shows its status", async () => {
  spyOn(globalThis, "fetch").mockResolvedValue(new Response("x".repeat(MAX_REFUSAL_BYTES + 1), { status: SERVER_ERROR, statusText: SERVER_ERROR_TEXT }))
  const refused = await mediaRequest(mediaUrl(HASH)).catch((error: unknown) => error)

  expect(mediaError(refused)).toBe(`${SERVER_ERROR} ${SERVER_ERROR_TEXT}`)
})

test.each<[string, unknown, boolean]>([
  ["a refused request", new Refused("Changed", 412), true],
  ["a PDF range", Object.assign(new Error("Unexpected server response (412)"), { status: 412 }), true],
  ["a missing file", new Refused("Not found", 404), false],
  ["a network failure", new Error("Network unavailable"), false],
])("%s tells whether the file left the version it was read at", (_, error, changed) => {
  expect(changedSince(error)).toBe(changed)
})

test("a viewer reads a worktree file in ranges at the version its source names, or else at the one a probe finds", async () => {
  const fetch = spyOn(globalThis, "fetch").mockResolvedValue(new Response(null, { headers: { ETag: `"${VERSION}"` } }))
  const signal = new AbortController().signal
  expect(await rangedUrl({ ...STREAMED, version: VERSION }, signal)).toBe(`${PREVIEW}&v=${VERSION}`)
  expect(fetch).not.toHaveBeenCalled()
  expect(await rangedUrl(STREAMED, signal)).toBe(`${PREVIEW}&v=${VERSION}`)
  expect(fetch.mock.calls.map(([path, init]) => [path, init?.method])).toEqual([[PREVIEW, "HEAD"]])
})

test("a worktree file the server does not stream is read as it is", async () => {
  spyOn(globalThis, "fetch").mockResolvedValue(new Response(null, { status: 415 }))
  expect(await rangedUrl(STREAMED, new AbortController().signal)).toBe(PREVIEW.replace("/preview?", "/read?"))
})

test("a worktree file downloads through a ticket for the file as it is, whatever version a viewer streams", async () => {
  const fetch = spyOn(globalThis, "fetch").mockResolvedValue(Response.json({ url: DOWNLOAD, expiresAt: new Date().toISOString() }))
  const click = spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(() => {})
  await downloadFile({ ...STREAMED, version: VERSION }, null)
  const [path, init] = fetch.mock.calls[0]
  expect(path).toBe("/api/n/self/worktrees/tree/download-ticket")
  expect(JSON.parse(init!.body as string)).toEqual({ path: STREAMED.path })
  expect(click.mock.contexts[0]).toMatchObject({ href: expect.stringContaining(DOWNLOAD) })
})
