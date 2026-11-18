import { afterEach, expect, spyOn, test } from "bun:test"
import { MEDIA_UNAVAILABLE } from "#web/media/remote"
import { DEVICE_TOKEN } from "@/store/shell"
import type { ChangedFile } from "@/integrations/schema"
import { integrationBinarySource } from "./binary-source"

const REQUEST = { host: "forge.example.test", repo: "team/project", number: 7 }
const FILE: ChangedFile = { path: "assets/logo.png", previous_path: null, status: "modified", additions: 0, deletions: 0, binary: true, revision: "head" }
const REVISIONS = { path: FILE.path, old: null, new: null, old_size: 4, new_size: 8, binary: true, too_large: false }
const TICKET = "/remote-media/revision.seal"
const RENEWED = "/remote-media/renewed.seal"
const TOKEN = "binary-test-device"
const signal = () => new AbortController().signal
const spies: { mockRestore(): void }[] = []
afterEach(() => { for (const spy of spies.splice(0)) spy.mockRestore(); localStorage.removeItem(DEVICE_TOKEN) })
const mockFetch = (send: (input: RequestInfo | URL, init?: RequestInit) => Promise<Response>) => {
  const fetch = spyOn(globalThis, "fetch").mockImplementation(Object.assign(send, { preconnect: globalThis.fetch.preconnect }))
  spies.push(fetch)
  return fetch
}

test.each(["added", "removed", "modified", "renamed", "copied"] as const)("%s sides use status, not null text contents", status => {
  const source = integrationBinarySource(REQUEST, { ...FILE, status }, REVISIONS)
  expect(source.side("old")).toEqual(status === "added" ? null : { size: 4, kind: "image/png" })
  expect(source.side("new")).toEqual(status === "removed" ? null : { size: 8, kind: "image/png" })
  expect(source.firstDifference).toBeNull()
})

test("unknown sizes remain unknown and empty sides have size zero", () => {
  expect(integrationBinarySource(REQUEST, FILE, null).side("old")?.size).toBeNull()
  expect(integrationBinarySource(REQUEST, FILE, { ...REVISIONS, old_size: 0 }).side("old")?.size).toBe(0)
})

test.each([["drawing.svg", "image/svg+xml"], ["report.pdf", "application/pdf"], ["data.bin", "application/octet-stream"], ["song.mp3", "audio/mpeg"], ["clip.mov", "video/quicktime"]])("%s uses its preview content type without inventing a MediaSource", (path, kind) => {
  const source = integrationBinarySource(REQUEST, { ...FILE, path }, REVISIONS)
  expect(source.side("new")?.kind).toBe(kind)
  expect(source.media).toBeUndefined()
})

test("mints authenticated tickets once per side, probes without credentials and expires the cache", async () => {
  localStorage.setItem(DEVICE_TOKEN, TOKEN)
  let now = 0
  spies.push(spyOn(Date, "now").mockImplementation(() => now))
  const calls: { path: string; init?: RequestInit }[] = []
  mockFetch(async (input, init) => {
    const path = String(input)
    calls.push({ path, init })
    return path === "/api/remote-media/tickets" ? Response.json({ ticket: TICKET }) : new Response(new Uint8Array([1]), { status: 206 })
  })
  const source = integrationBinarySource(REQUEST, FILE, REVISIONS)
  expect(await source.url("old", signal())).toBe(TICKET)
  await source.url("old", signal())
  await source.url("new", signal())
  const minted = () => calls.filter(call => call.path === "/api/remote-media/tickets")
  expect(minted()).toHaveLength(2)
  expect(JSON.parse(String(minted()[0]!.init?.body))).toEqual({ source: { kind: "revision", ...REQUEST, path: FILE.path, side: "old" } })
  expect(new Headers(minted()[0]!.init?.headers).get("Authorization")).toBe(`Bearer ${TOKEN}`)
  for (const call of calls.filter(call => call.path === TICKET)) {
    expect(new Headers(call.init?.headers).get("Authorization")).toBeNull()
    expect(new Headers(call.init?.headers).get("Range")).toBe("bytes=0-0")
  }
  now = 6 * 60 * 1000
  await source.url("old", signal())
  expect(minted()).toHaveLength(3)
  await integrationBinarySource(REQUEST, { ...FILE, revision: "next-head" }, REVISIONS).url("old", signal())
  expect(minted()).toHaveLength(4)
})

test.each([200, 206])("range reads accept %s and slice only full responses", async status => {
  const bytes = new Uint8Array([0x89, 0x50, 0x4e, 0x47])
  mockFetch(async (input, init) => {
    if (String(input) === "/api/remote-media/tickets") return Response.json({ ticket: TICKET })
    expect(new Headers(init?.headers).get("Range")).toBe("bytes=1-2")
    return new Response(status === 200 ? bytes : bytes.slice(1, 3), { status })
  })
  const source = integrationBinarySource(REQUEST, FILE, REVISIONS)
  expect(await source.read!("new", 1, 2, signal())).toEqual(bytes.slice(1, 3))
})

test.each([false, true])("remints once on 404, even if the renewed ticket also fails: %s", async fails => {
  let mints = 0
  mockFetch(async input => {
    if (String(input) === "/api/remote-media/tickets") return Response.json({ ticket: ++mints === 1 ? TICKET : RENEWED })
    return new Response(null, { status: String(input) === TICKET || fails ? 404 : 200 })
  })
  const result = integrationBinarySource(REQUEST, FILE, REVISIONS).url("new", signal())
  if (fails) await expect(result).rejects.toThrow(MEDIA_UNAVAILABLE)
  else expect(await result).toBe(RENEWED)
  expect(mints).toBe(2)
})

test("refuses off-origin tickets before fetching their bytes", async () => {
  const fetch = spyOn(globalThis, "fetch").mockResolvedValue(Response.json({ ticket: "https://other.example/bytes" }))
  spies.push(fetch)
  await expect(integrationBinarySource(REQUEST, FILE, REVISIONS).url("new", signal())).rejects.toThrow()
  expect(fetch).toHaveBeenCalledTimes(1)
})

test("absent sides and aborted loads never mint tickets", async () => {
  const fetch = spyOn(globalThis, "fetch")
  spies.push(fetch)
  await expect(integrationBinarySource(REQUEST, { ...FILE, status: "added" }, null).url("old", signal())).rejects.toThrow(MEDIA_UNAVAILABLE)
  const controller = new AbortController()
  controller.abort()
  await expect(integrationBinarySource(REQUEST, FILE, null).url("new", controller.signal)).rejects.toThrow()
  expect(fetch).not.toHaveBeenCalled()
})
