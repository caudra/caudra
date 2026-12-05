import { afterEach, expect, spyOn, test } from "bun:test"

import { MAX_IMAGES_IN_FLIGHT, MAX_QUEUED_IMAGES, NOT_AN_IMAGE, QUEUE_FULL, REMOTE_IMAGES_ROUTE, fetchable, remoteImage } from "./remote-image"

const PNG = "image/png"
const HTML = "text/html"
const spies: { mockRestore: () => void }[] = []

afterEach(() => {
  for (const spy of spies.splice(0)) spy.mockRestore()
})

/** A hub that holds each remote image until the test answers it, recording the addresses asked for. */
function hub(type = PNG) {
  const asked: string[] = []
  const answers: (() => void)[] = []
  const signals: AbortSignal[] = []
  spies.push(spyOn(globalThis, "fetch").mockImplementation((async (input: RequestInfo | URL, init?: RequestInit) => {
    expect(String(input)).toBe(REMOTE_IMAGES_ROUTE)
    asked.push(JSON.parse(String(init?.body)).url)
    const signal = init!.signal!
    signals.push(signal)
    await new Promise<void>((resolve, reject) => {
      answers.push(resolve)
      signal.addEventListener("abort", () => reject(signal.reason), { once: true })
    })
    return new Response(new Blob([new Uint8Array([1])], { type }), { headers: { "Content-Type": type } })
  }) as typeof fetch))
  return { asked, signals, answerNext: () => answers.shift()?.() }
}

const settle = () => new Promise((resolve) => setTimeout(resolve, 0))

test("the browser asks the hub for a few remote images at a time, the next once one lands", async () => {
  const { asked, answerNext } = hub()
  const urls = Array.from({ length: MAX_IMAGES_IN_FLIGHT + 2 }, (_, index) => `https://slots.test/${index}.png`)

  const images = urls.map(url => remoteImage(url))
  await settle()
  expect(asked).toEqual(urls.slice(0, MAX_IMAGES_IN_FLIGHT))

  answerNext()
  await settle()
  expect(asked).toEqual(urls.slice(0, MAX_IMAGES_IN_FLIGHT + 1))

  for (let index = 0; index < urls.length; index++) {
    answerNext()
    await settle()
  }
  expect((await Promise.all(images)).map((blob) => blob.type)).toEqual(urls.map(() => PNG))
})

test("an image asked for again is fetched once", async () => {
  const { asked, answerNext } = hub()
  const url = "https://cache.test/a.png"

  const first = remoteImage(url)
  const again = remoteImage(url)
  await settle()
  answerNext()

  expect(await first).toBe(await again)
  expect(asked).toEqual([url])
})

test("an in-flight image is aborted only when its last subscriber leaves", async () => {
  const { asked, signals } = hub()
  const url = "https://shared.test/badge.png"
  const first = new AbortController()
  const last = new AbortController()
  const results = Promise.allSettled([remoteImage(url, first.signal), remoteImage(url, last.signal)])
  first.abort()
  expect(asked).toEqual([url])
  expect(signals[0].aborted).toBe(false)
  last.abort()
  expect(signals[0].aborted).toBe(true)
  expect((await results).map(result => result.status)).toEqual(["rejected", "rejected"])
})

test("a full queue refuses more URLs, and dropping its subscribers starts no requests", async () => {
  const { asked, answerNext } = hub()
  const active = Array.from({ length: MAX_IMAGES_IN_FLIGHT }, (_, index) => `https://bounded.test/${index}.png`)
  const running = active.map(url => remoteImage(url))
  const pending = new AbortController()
  const queued = Promise.allSettled(Array.from({ length: MAX_QUEUED_IMAGES }, (_, index) => remoteImage(`https://queued.test/${index}`, pending.signal)))
  const next = "https://next.test/image.png"
  await expect(remoteImage(next)).rejects.toThrow(QUEUE_FULL)
  pending.abort()
  expect((await queued).every(result => result.status === "rejected")).toBe(true)
  const retry = remoteImage(next)
  for (const _ of active) answerNext()
  await Promise.all(running)
  expect(asked).toEqual([...active, next])
  answerNext()
  expect((await retry).type).toBe(PNG)
})

test("a reply that is no image fails, and is asked for again later", async () => {
  const { asked, answerNext } = hub(HTML)
  const url = "https://page.test/a.png"

  const first = remoteImage(url)
  await settle()
  answerNext()
  await expect(first).rejects.toThrow(NOT_AN_IMAGE)

  void remoteImage(url).catch(() => undefined)
  await settle()
  answerNext()
  expect(asked).toEqual([url, url])
})

test.each([
  ["https://a.test/x.png", true],
  ["http://a.test/x.png", true],
  ["mailto:a@b.test", false],
  ["data:image/png;base64,AA==", false],
])("fetchable(%p) is %p", (url, expected) => {
  expect(fetchable(url)).toBe(expected)
})
