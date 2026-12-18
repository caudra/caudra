import { afterEach, expect, mock, spyOn, test } from "bun:test"

import { testNodeId } from "@/test/ids"
import { fetchImage, type ImageRead } from "./client"
import { SESSION_FIELD } from "@/media/source"
import { imageKey, imageStore, readImage, type ImageLoad } from "./image-store"
import type { ImageSource } from "@/media/model"

const PNG = "image/png"
const FIRST_TAG = '"first"'
const SECOND_TAG = '"second"'
const SESSION = "0123456789abcdef0123456789abcdef"
const HASH = "a".repeat(64)
const FILE: ImageSource = { type: "file", path: "chart.png", worktreeId: "tree" }
const STORED: ImageSource = { type: "media", sha256: HASH, bytes: 5 }
const NODE = testNodeId("node")
const OTHER_NODE = testNodeId("other_node")
const restore: (() => void)[] = []

afterEach(() => {
  for (const undo of restore.splice(0)) undo()
})

const bytes = (size: number) => new Blob([new Uint8Array(size)], { type: PNG })
const loaded = (blob: Blob, etag: string | null = null): ImageLoad => mock(async () => ({ blob, etag }))
const settle = () => new Promise((resolve) => setTimeout(resolve, 0))

/** A load that waits until the test resolves it, and the signal it was given. */
function pending() {
  let finish!: (read: ImageRead) => void
  let signal!: AbortSignal
  const load: ImageLoad = (given) => {
    signal = given
    return new Promise((resolve) => (finish = resolve))
  }
  return { load, finish: (read: ImageRead) => finish(read), signal: () => signal }
}

/** Answers each image request with the next reply, and records what it sent. */
function serve(...replies: (() => Response)[]) {
  const fetch = spyOn(globalThis, "fetch").mockImplementation((async () => replies.shift()!()) as unknown as typeof globalThis.fetch)
  restore.push(() => fetch.mockRestore())
  return fetch
}

const png = (body: string, etag: string) => () => new Response(new Blob([body], { type: PNG }), { headers: { ETag: etag } })
const notModified = () => new Response(null, { status: 304 })

test("readers of one image share its read", async () => {
  const store = imageStore()
  const blob = bytes(4)
  const load = loaded(blob)

  const reads = await Promise.all([store.read("a", load), store.read("a", load), store.read("a", load)])

  expect(load).toHaveBeenCalledTimes(1)
  expect(reads).toEqual([blob, blob, blob])
  expect(store.peek("a")).toBe(blob)
  expect(store.url("a")).toBe(store.url("a"))
})

test("a kept image answers without reading again", async () => {
  const store = imageStore()
  const load = loaded(bytes(4))
  await store.read("a", load)

  await store.read("a", load)
  expect(load).toHaveBeenCalledTimes(1)
})

test.each([
  ["count", { maxImages: 2 }, 1],
  ["bytes", { maxBytes: 10 }, 4]
])("past its %s limit the least recently read image leaves first", async (_, limits, size) => {
  const store = imageStore(limits)
  await store.read("a", loaded(bytes(size)))
  await store.read("b", loaded(bytes(size)))
  await store.read("a", loaded(bytes(size)))

  await store.read("c", loaded(bytes(size)))
  expect(store.peek("a")).toBeDefined()
  expect(store.peek("b")).toBeUndefined()
  expect(store.peek("c")).toBeDefined()
})

test("an image a view holds stays past the limit until it lets go", async () => {
  const store = imageStore({ maxImages: 1 })
  await store.read("a", loaded(bytes(1)))
  const release = store.hold("a")

  await store.read("b", loaded(bytes(1)))
  expect(store.peek("a")).toBeDefined()
  release()
  expect(store.peek("a")).toBeUndefined()
  expect(store.peek("b")).toBeDefined()
})

test("an image larger than the byte limit is still kept while it is the newest", async () => {
  const store = imageStore({ maxBytes: 2 })
  await store.read("a", loaded(bytes(8)))

  expect(store.peek("a")).toBeDefined()
})

test("a reader that gives up leaves the read to the others, and the last one stops it", async () => {
  const store = imageStore()
  const { load, finish, signal } = pending()
  const first = new AbortController()
  const second = new AbortController()
  const firstRead = store.read("a", load, { signal: first.signal })
  const secondRead = store.read("a", load, { signal: second.signal })

  first.abort()
  await expect(firstRead).rejects.toThrow()
  expect(signal().aborted).toBe(false)
  second.abort()
  await expect(secondRead).rejects.toThrow()
  expect(signal().aborted).toBe(true)
  finish({ blob: bytes(1), etag: null })
})

test("a reader that gave up before it asks starts no read", async () => {
  const store = imageStore()
  const load = loaded(bytes(1))
  const read = store.read("a", load, { signal: AbortSignal.abort() })

  await expect(read).rejects.toThrow()
  expect(load).not.toHaveBeenCalled()
})

test("a read stopped before it lands starts afresh for the next reader", async () => {
  const store = imageStore()
  const stopped = new AbortController()
  const read = store.read("a", pending().load, { signal: stopped.signal })
  stopped.abort()
  await expect(read).rejects.toThrow()

  const blob = bytes(2)
  expect(await store.read("a", loaded(blob))).toBe(blob)
})

test("a read that lands after clearing keeps nothing", async () => {
  const store = imageStore()
  const { load, finish } = pending()
  const read = store.read("a", load)

  store.clear()
  finish({ blob: bytes(1), etag: null })
  await expect(read).rejects.toThrow()
  expect(store.peek("a")).toBeUndefined()
})

test("a read abandoned by its last reader neither keeps its bytes nor overwrites the next read's", async () => {
  const store = imageStore()
  const old = pending()
  const stopped = new AbortController()
  const abandoned = store.read("a", old.load, { signal: stopped.signal })
  stopped.abort()
  await expect(abandoned).rejects.toThrow()
  const fresh = pending()
  const next = store.read("a", fresh.load)

  old.finish({ blob: bytes(1), etag: null })
  await settle()
  expect(store.peek("a")).toBeUndefined()
  const blob = bytes(2)
  fresh.finish({ blob, etag: null })
  expect(await next).toBe(blob)
  expect(store.peek("a")).toBe(blob)
})

test("inline bytes stop decoding once the reader gives up in the same task", async () => {
  const stopped = new AbortController()
  const read = fetchImage({ type: "base64", data: btoa("x"), media_type: PNG }, stopped.signal, {})
  stopped.abort()

  await expect(read).rejects.toThrow()
})

test.each([
  ["file", { type: "file", path: "chart.png", worktreeId: "tree" }],
  ["revision", { type: "revision", worktreeId: "tree", path: "chart.png", target: "working", side: "new" }]
] satisfies [string, ImageSource][])("a %s on another node is another image", (_, source) => {
  expect(imageKey(source, { node: NODE })).not.toBe(imageKey(source, { node: OTHER_NODE }))
})

test("a file shows its kept copy at once and swaps it once the server sends new bytes", async () => {
  const store = imageStore()
  const fetch = serve(png("one", FIRST_TAG), png("two", SECOND_TAG))
  const key = imageKey(FILE)
  const first = await readImage(FILE, {}, undefined, store)
  const swapped = mock(() => undefined)
  store.subscribe(key, swapped)

  expect(await readImage(FILE, {}, undefined, store)).toBe(first)
  await settle()
  expect(new Headers(fetch.mock.calls[1][1]?.headers).get("If-None-Match")).toBe(FIRST_TAG)
  expect(await store.peek(key)!.text()).toBe("two")
  expect(swapped).toHaveBeenCalledTimes(1)
})

test("a file the server says is unchanged keeps its copy", async () => {
  const store = imageStore()
  serve(png("one", FIRST_TAG), notModified)
  const first = await readImage(FILE, {}, undefined, store)

  await readImage(FILE, {}, undefined, store)
  await settle()
  expect(store.peek(imageKey(FILE))).toBe(first)
})

test("a stored image never asks again", async () => {
  const store = imageStore()
  const fetch = serve(png("one", FIRST_TAG))
  await readImage(STORED, {}, undefined, store)

  await readImage(STORED, {}, undefined, store)
  await settle()
  expect(fetch).toHaveBeenCalledTimes(1)
})

test.each([undefined, NODE])("a stored image on %s names its root session and routes to its linked owner", async (node) => {
  const fetch = serve(png("one", FIRST_TAG))

  await readImage(STORED, { node, session: SESSION }, undefined, imageStore())
  const url = new URL(String(fetch.mock.calls[0][0]), location.origin)
  expect(url.searchParams.get(SESSION_FIELD)).toBe(SESSION)
  expect(url.searchParams.get("session")).toBe(node ? SESSION : null)
})

test("inline bytes are keyed by a hash, never by the bytes themselves", () => {
  const data = btoa("x".repeat(4096))
  const key = imageKey({ type: "base64", data, media_type: PNG })

  expect(key).not.toContain(data)
  expect(key).not.toBe(imageKey({ type: "base64", data: btoa("y".repeat(4096)), media_type: PNG }))
})

test("clearing drops every image and tells its views", async () => {
  const store = imageStore()
  await store.read("a", loaded(bytes(1)))
  const told = mock(() => undefined)
  store.subscribe("a", told)

  store.clear()
  expect(store.peek("a")).toBeUndefined()
  expect(told).toHaveBeenCalledTimes(1)
})
