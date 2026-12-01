import { afterEach, expect, mock, spyOn, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { appRouter } from "#web/router"
import type { HtmlMedia } from "@/media/model"
import { UNAVAILABLE } from "./client"
import HtmlPreview from "./html-preview"

const HASH = "a".repeat(64)
const FRAME_URL = `/f/self/media/${HASH}/frame?ticket=${"t".repeat(43)}`
const NOT_FOUND = 404
const mounted: Root[] = []

globalThis.IS_REACT_ACT_ENVIRONMENT = true

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  mock.restore()
})

function page(): HtmlMedia {
  return { kind: "html", title: "Release dashboard", source: { type: "media", sha256: HASH, bytes: 1 } }
}

async function mount(item: HtmlMedia) {
  const router = appRouter(createMemoryHistory({ initialEntries: ["/"] }))
  await router.load()
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  const show = (next: HtmlMedia) =>
    act(async () =>
      root.render(
        <RouterContextProvider router={router}>
          <HtmlPreview item={next} />
        </RouterContextProvider>
      )
    )
  await show(item)
  return show
}

test.each<[string, number, string | null]>([
  ["a page refused as gone is asked for again when its call settles", NOT_FOUND, FRAME_URL],
  ["a page that loaded is not asked for again", 200, FRAME_URL]
])("%s", async (_, firstStatus, shown) => {
  const fetch = spyOn(globalThis, "fetch")
    .mockResolvedValueOnce(firstStatus === NOT_FOUND ? new Response(null, { status: NOT_FOUND }) : Response.json({ url: FRAME_URL }))
    .mockResolvedValueOnce(Response.json({ url: FRAME_URL }))
  const show = await mount(page())
  if (firstStatus === NOT_FOUND) expect(document.body.textContent).toContain(UNAVAILABLE)
  await show(page())
  expect(document.querySelector("iframe")?.getAttribute("src") ?? null).toBe(shown)
  expect(fetch).toHaveBeenCalledTimes(firstStatus === NOT_FOUND ? 2 : 1)
})
