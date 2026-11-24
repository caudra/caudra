import { expect, test } from "bun:test"

import { Refused } from "@/lib/api"
import { SignedOut } from "@/store/shell"
import { frameTicket, mediaError, UNAVAILABLE } from "./client"
import { framePath } from "@/lib/node"
import { frameTicketUrl, mediaUrl } from "@/media/schema"

const HASH = "a".repeat(64)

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
