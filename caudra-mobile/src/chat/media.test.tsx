import { expect, jest, test } from "@jest/globals"
import { render, screen } from "@testing-library/react-native"
import { createStore } from "zustand/vanilla"

import { SELF_NODE } from "@/lib/node"
import type { MediaItem } from "@/media/model"
import { MediaScopeContext, MediaView, NOT_REACHED, type MediaScope } from "~/chat/media"
import type { MediaAccess, ReadImage } from "~/servers/connection"

const PAIRED = "http://192.168.1.20:22837"
const IMAGE_URI = "data:image/png;base64,iVBORw0KGgo="
const IMAGE: MediaItem = { kind: "image", title: "screenshot.png", source: { type: "media", sha256: "a".repeat(64), bytes: 1024 } }
const SCOPE: MediaScope = { session: "session", node: SELF_NODE }

const mockMedia = createStore<MediaAccess | null>(() => null)
jest.mock("~/servers/provider", () => ({ useServers: () => ({ active: { media: mockMedia } }) }))

function shown() {
  return render(
    <MediaScopeContext.Provider value={SCOPE}>
      <MediaView item={IMAGE} />
    </MediaScopeContext.Provider>
  )
}

test("a cached chat shows its image as unavailable, reading nothing, while the address has not proved the paired server", async () => {
  mockMedia.setState(null, true)

  await shown()

  expect(screen.queryByTestId("chat-image")).toBeNull()
  expect(screen.getByText(NOT_REACHED)).toBeDefined()
})

test("an image is read through the connection and shown from memory, so the image view never holds the token", async () => {
  const read = jest.fn<ReadImage>(() => Promise.resolve(IMAGE_URI))
  mockMedia.setState({ origin: PAIRED, read }, true)

  await shown()

  const { source } = (await screen.findByTestId("chat-image")).props as { source: { uri: string; headers?: unknown } }
  expect(source).toEqual({ uri: IMAGE_URI })
  expect(read.mock.calls.map(([path]) => new URL(path, PAIRED).origin)).toEqual([PAIRED])
})
