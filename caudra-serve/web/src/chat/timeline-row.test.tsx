import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { OutputPage } from "@/acp/structured"
import type { TimelineRow } from "@/chat/timeline"
import { EVENT_DETAILS, TimelineItem } from "#web/chat/timeline-row"
import { ServicesContext, TranscriptContext } from "@/chat/transcript"
import type { ChatItem } from "@/chat/types"
import { sourceOf } from "@/test/transcript"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const EVENT_KEY = "event:1"
const EVENT_ID = "e1"
const HANDLE = "event-output"
const PREVIEW = '{"kind":"note"}'

let root: Root | null = null

afterEach(() => {
  act(() => root?.unmount())
  root = null
  document.body.replaceChildren()
})

test("an event too large to send loads its details only once the row is opened", async () => {
  const asked: string[] = []
  const outputPage = (_id: string, handle: string): Promise<OutputPage> => {
    asked.push(handle)
    return Promise.resolve({ handle, bytes: PREVIEW.length, offset: 0, nextOffset: null, text: PREVIEW })
  }
  const item: ChatItem = {
    type: "deferred-event",
    key: EVENT_KEY,
    notification: { sessionId: "s", runId: null, eventId: EVENT_ID, event: { deferred: true, bytes: PREVIEW.length, handle: HANDLE } },
  }
  const row: TimelineRow = { kind: "deferred-event", id: EVENT_KEY, key: EVENT_KEY, turn: "", size: "", footer: null }
  const host = document.body.appendChild(document.createElement("div"))
  root = createRoot(host)
  act(() =>
    root!.render(
      <ServicesContext value={{ outputPage }}>
        <TranscriptContext value={sourceOf([item])}>
          <TimelineItem row={row} />
        </TranscriptContext>
      </ServicesContext>
    )
  )
  const details = host.querySelector("details")!
  const closed = [details.querySelector("summary")?.textContent, [...asked], host.querySelectorAll("button").length]

  await act(async () => {
    details.open = true
    details.dispatchEvent(new Event("toggle"))
  })

  expect(closed).toEqual([EVENT_DETAILS, [], 0])
  expect(asked).toEqual([HANDLE])
})
