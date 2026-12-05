import { afterEach, expect, spyOn, test } from "bun:test"

import { MAX_IMAGES_IN_FLIGHT, NOT_AN_IMAGE, REMOTE_IMAGES_ROUTE, fetchable, remoteImage } from "./remote-image"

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
  spies.push(spyOn(globalThis, "fetch").mockImplementation((async (input: RequestInfo | URL, init?: RequestInit) => {
    expect(String(input)).toBe(REMOTE_IMAGES_ROUTE)
    asked.push(JSON.parse(String(init?.body)).url)
    await new Promise<void>((resolve) => answers.push(resolve))
    return new Response(new Blob([new Uint8Array([1])], { type }), { headers: { "Content-Type": type } })
  }) as typeof fetch))
  return { asked, answerNext: () => answers.shift()?.() }
}

const settle = () => new Promise((resolve) => setTimeout(resolve, 0))

test("the browser asks the hub for a few remote images at a time, the next once one lands", async () => {
  const { asked, answerNext } = hub()
  const urls = Array.from({ length: MAX_IMAGES_IN_FLIGHT + 2 }, (_, index) => `https://slots.test/${index}.png`)

  const images = urls.map(remoteImage)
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
