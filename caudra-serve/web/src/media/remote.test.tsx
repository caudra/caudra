import { afterEach, expect, mock, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"
import { Markdown } from "#web/chat/markdown"
import { createMediaResolver, inspectRemoteMedia, MediaResolver, MEDIA_BUSY, MEDIA_TOO_LARGE, MEDIA_UNAVAILABLE, MEDIA_UNSUPPORTED, TICKET_LIFETIME_MS } from "./remote"

const SOURCE = { kind: "integration", host: "forge.example.test", repo: "team/project" }
const URL = "https://forge.example.test/attachments/image"
const PATH = "/remote-media/signed-ticket"
const nativeObserver = globalThis.IntersectionObserver
const roots: Root[] = []
class Observer {
  static instances: Observer[] = []
  target!: Element
  callback: IntersectionObserverCallback
  constructor(callback: IntersectionObserverCallback) { this.callback = callback; Observer.instances.push(this) }
  observe(target: Element) { this.target = target }
  disconnect() {}
  show() { this.callback([{ target: this.target, isIntersecting: true } as IntersectionObserverEntry], this as unknown as IntersectionObserver) }
}
afterEach(() => {
  for (const root of roots.splice(0)) act(() => root.unmount())
  globalThis.IntersectionObserver = nativeObserver
  Observer.instances = []
  document.body.replaceChildren()
})
const probe = (resolver: MediaResolver, budget = { expired: false, busy: false }, wait = async () => {}) => inspectRemoteMedia(resolver, URL, new AbortController().signal, budget, wait)

test("tickets batch and deduplicate URLs, remain source-scoped, expire and never accept an external path", async () => {
  let now = 0
  const batches: { source: typeof SOURCE; urls: string[] }[] = []
  const fetch = mock(async (_url: string, init?: RequestInit) => {
    expect(new Headers(init?.headers).get("Authorization")).toBe("Bearer device")
    const body = JSON.parse(String(init?.body))
    batches.push(body)
    return Response.json({ tickets: Object.fromEntries(body.urls.map((url: string) => [url, PATH])) })
  })
  const resolver = createMediaResolver(SOURCE, { fetch, token: () => "device", now: () => now })
  const urls = Array.from({ length: 51 }, (_, index) => `${URL}/${index}`)
  await Promise.all([...urls, urls[0]!].map(url => resolver.ticket(url)))
  expect(batches.map(batch => batch.urls.length)).toEqual([50, 1])
  await resolver.ticket(urls[0]!)
  expect(fetch).toHaveBeenCalledTimes(2)
  now = TICKET_LIFETIME_MS
  await resolver.ticket(urls[0]!)
  expect(fetch).toHaveBeenCalledTimes(3)
  await createMediaResolver({ ...SOURCE, repo: "another/project" }, { fetch, token: () => "device" }).ticket(URL)
  expect(batches[3]?.source.repo).toBe("another/project")
  const unsafe = createMediaResolver(SOURCE, { fetch: async () => Response.json({ tickets: { [URL]: "https://elsewhere.test/image" } }) })
  await expect(unsafe.ticket(URL)).rejects.toThrow()
})

test("relative images resolve against the source repository, while unsafe schemes are rejected", () => {
  const resolver = createMediaResolver(SOURCE, { base: `https://${SOURCE.host}/${SOURCE.repo}/` })
  expect(resolver.resolve("uploads/key/image.png")).toBe(`https://${SOURCE.host}/${SOURCE.repo}/uploads/key/image.png`)
  expect(resolver.resolve("/uploads/key/image.png")).toBe(`https://${SOURCE.host}/uploads/key/image.png`)
  expect(resolver.resolve("javascript:alert(1)")).toBeNull()
  expect(resolver.resolve("data:image/png;base64,x")).toBeNull()
})

test("a null ticket never fetches the original URL", async () => {
  const fetch = mock(async () => Response.json({ tickets: { [URL]: null } }))
  expect(await probe(createMediaResolver(SOURCE, { fetch }))).toBeNull()
  expect(fetch).toHaveBeenCalledTimes(1)
})

test.each(["https://elsewhere.test/video", "/remote-media/..", "//elsewhere.test/video"])("a resolver cannot make the renderer fetch %s", async path => {
  const fetch = mock(async () => new Response(null))
  await expect(probe({ source: SOURCE, resolve: url => url, ticket: async () => path, fetch })).rejects.toThrow()
  expect(fetch).not.toHaveBeenCalled()
})

test("a busy media slot can recover after exactly one backoff", async () => {
  let reads = 0
  const wait = mock(async () => {})
  const resolver = createMediaResolver(SOURCE, { fetch: async url => {
    if (url === "/api/remote-media/tickets") return Response.json({ tickets: { [URL]: PATH } })
    return ++reads === 1 ? new Response(null, { status: 503 }) : new Response("x", { headers: { "Content-Type": "image/png" } })
  } })
  expect(await probe(resolver, { expired: false, busy: false }, wait)).toEqual({ path: PATH, type: "image/png" })
  expect(wait).toHaveBeenCalledTimes(1)
  expect(reads).toBe(2)
})

test("a 404 renews a ticket once and every media probe stays same-origin without a bearer", async () => {
  let minted = 0
  let reads = 0
  const resolver = createMediaResolver(SOURCE, { fetch: async (url, init) => {
    if (url === "/api/remote-media/tickets") { minted++; return Response.json({ tickets: { [URL]: `${PATH}-${minted}` } }) }
    expect(url.startsWith("/remote-media/")).toBe(true)
    expect(new Headers(init?.headers).has("Authorization")).toBe(false)
    expect(new Headers(init?.headers).get("Range")).toBe("bytes=0-0")
    return ++reads === 1 ? new Response(null, { status: 404 }) : new Response("x", { status: 206, headers: { "Content-Type": "video/webm" } })
  } })
  expect(await probe(resolver)).toEqual({ path: `${PATH}-2`, type: "video/webm" })
  expect(minted).toBe(2)
})

test.each([413, 415, 502, 503, 404])("status %s has a quiet fallback and retry budgets are bounded", async status => {
  let reads = 0
  const wait = mock(async () => {})
  const resolver = createMediaResolver(SOURCE, { fetch: async url => {
    if (url === "/api/remote-media/tickets") return Response.json({ tickets: { [URL]: PATH } })
    reads++; return new Response(null, { status })
  } })
  const message = status === 413 ? MEDIA_TOO_LARGE : status === 415 ? MEDIA_UNSUPPORTED : status === 503 ? MEDIA_BUSY : MEDIA_UNAVAILABLE
  await expect(probe(resolver, { expired: false, busy: false }, wait)).rejects.toThrow(message)
  expect(reads).toBe(status === 503 || status === 404 ? 2 : 1)
  expect(wait).toHaveBeenCalledTimes(status === 503 ? 1 : 0)
})

test.each([200, 206, 304])("media status %s preserves its canonical type", async status => {
  const resolver = createMediaResolver(SOURCE, { fetch: async url => url === "/api/remote-media/tickets" ? Response.json({ tickets: { [URL]: PATH } }) : new Response(null, { status, headers: { "Content-Type": "image/png" } }) })
  expect(await probe(resolver)).toEqual({ path: PATH, type: "image/png" })
})

test("Markdown stays link-only without a resolver and loads image and bare video lazily through tickets", async () => {
  globalThis.IntersectionObserver = Observer as unknown as typeof IntersectionObserver
  const video = `${URL}/video`
  const text = `![Greeting](${URL})\n\n${video}`
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  roots.push(root)
  await act(async () => root.render(<Markdown text={text} />))
  expect(document.querySelectorAll("img, video")).toHaveLength(0)
  const fetch = mock(async (url: string, init?: RequestInit) => {
    if (url === "/api/remote-media/tickets") return Response.json({ tickets: Object.fromEntries(JSON.parse(String(init?.body)).urls.map((url: string) => [url, url === video ? `${PATH}-video` : PATH])) })
    return new Response("x", { headers: { "Content-Type": url.endsWith("video") ? "video/webm" : "image/png" } })
  })
  const resolver = createMediaResolver(SOURCE, { fetch })
  await act(async () => root.render(<MediaResolver value={resolver}><Markdown text={text} /></MediaResolver>))
  expect(fetch).not.toHaveBeenCalled()
  await act(async () => Observer.instances.forEach(observer => observer.show()))
  expect(document.querySelector("img")?.getAttribute("src")).toBe(PATH)
  expect(document.querySelector("video")?.getAttribute("src")).toBe(`${PATH}-video`)
  expect(document.querySelector("video")?.preload).toBe("metadata")
  expect(fetch.mock.calls.every(([url]) => url.startsWith("/"))).toBe(true)
})
