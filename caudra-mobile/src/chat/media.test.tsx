import { expect, jest, test } from "@jest/globals"
import { fireEvent, render, screen } from "@testing-library/react-native"
import { createStore } from "zustand/vanilla"

import { SELF_NODE } from "@/lib/node"
import type { Send } from "@/lib/api"
import { EMPTY_TRANSCRIPT } from "@/chat/reducer"
import { fixedTranscript, TranscriptContext } from "@/chat/transcript"
import type { ToolItem } from "@/chat/types"
import { ToolRow } from "~/chat/rows"
import { openDocument } from "~/chat/open-document"
import type { MediaItem } from "@/media/model"
import { MediaScopeContext, MediaView, NOT_REACHED, type MediaScope } from "~/chat/media"
import type { MediaAccess, ReadImage } from "~/servers/connection"

const PAIRED = "http://192.168.1.20:22837"
const IMAGE_URI = "data:image/png;base64,iVBORw0KGgo="
const IMAGE: MediaItem = { kind: "image", title: "screenshot.png", source: { type: "media", sha256: "a".repeat(64), bytes: 1024 } }
const SCOPE: MediaScope = { session: "session", node: SELF_NODE }

const mockMedia = createStore<MediaAccess | null>(() => null)
const mockRequest = jest.fn<Send>(async () => new Response("document"))
const mockServer = { id: "server", media: mockMedia, request: mockRequest }
jest.mock("~/servers/provider", () => ({ useServers: () => ({ active: mockServer }) }))
jest.mock("~/chat/open-document", () => ({ openDocument: jest.fn(async () => {}) }))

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

test("a tool with document metadata but no output opens its stored PDF only on tap", async () => {
  const hash = "b".repeat(64)
  const item: ToolItem = { type: "tool", key: "tool:1", id: "1", early: null, call: {
    title: "Read", toolName: "file_read", kind: "read", execution: "succeeded", provenance: "ordinary", wire: { status: "completed", stage: null },
    rawInput: {}, rawOutput: null, subagentId: null, content: [], structured: { documents: [{ filename: "report.pdf", url: "https://external.test/report.pdf", page_count: 2, stored: { sha256: hash, bytes: 8 } }] },
  } }
  mockMedia.setState({ origin: PAIRED, read: async () => IMAGE_URI }, true)
  await render(<MediaScopeContext value={SCOPE}><TranscriptContext value={fixedTranscript({ ...EMPTY_TRANSCRIPT, entities: { [item.key]: item } })}>
    <ToolRow id={item.key} />
  </TranscriptContext></MediaScopeContext>)
  expect(screen.getByText("PDF · 2 pages")).toBeDefined()
  expect(mockRequest).not.toHaveBeenCalled()
  await fireEvent.press(screen.getByText("report.pdf"))
  expect(mockRequest).toHaveBeenCalledWith(`/api/n/self/media/${hash}?in_session=session`, { signal: expect.anything() })
  expect(openDocument).toHaveBeenCalledWith(mockServer.id, expect.anything(), expect.objectContaining({ title: "report.pdf" }), expect.anything())
})
