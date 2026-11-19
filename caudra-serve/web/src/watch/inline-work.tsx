import { useCallback, useEffect, useLayoutEffect, useRef } from "react"

import { itemsOf } from "@/chat/reducer"
import { ConversationRunning } from "@/chat/streaming"
import { TranscriptContext, useRows, useWatchedTranscript } from "@/chat/transcript"
import { sessionMedia } from "@/media/model"
import { useApp } from "@/store"
import type { Watch } from "@/watch/machine"
import { AT_END_PX } from "#web/chat/follow"
import { TimelineItem } from "#web/chat/timeline-row"
import { MediaProvider } from "#web/media/context"
import { WatchedSession, WatchStatus, WatchSteering } from "./watch-parts"

/** The rows of the work the card shows, which stay at the latest while the reader is there. */
function WorkRows({ id, watch }: { id: string; watch: Watch }) {
  const transcript = useWatchedTranscript(id)
  const rows = useRows(transcript)
  const box = useRef<HTMLDivElement>(null)
  const atEnd = useRef(true)
  const media = useCallback(() => sessionMedia(itemsOf(transcript.get())), [transcript])
  useLayoutEffect(() => {
    if (atEnd.current && box.current) box.current.scrollTop = box.current.scrollHeight
  }, [rows])
  if (rows.length === 0) return null
  return (
    <TranscriptContext value={transcript}>
      <ConversationRunning value={watch.availability.kind === "live"}>
        <MediaProvider media={media} sessionId={watch.view?.live?.session ?? ""}>
          <div
            ref={box}
            className="flex max-h-96 min-w-0 flex-col gap-2 overflow-y-auto"
            data-testid="inline-transcript"
            onScroll={({ currentTarget }) => {
              atEnd.current = currentTarget.scrollHeight - currentTarget.scrollTop - currentTarget.clientHeight <= AT_END_PX
            }}
          >
            {rows.map((row) => (
              <div key={row.key} data-kind={row.kind}>
                <TimelineItem row={row} />
              </div>
            ))}
          </div>
        </MediaProvider>
      </ConversationRunning>
    </TranscriptContext>
  )
}

/** The work of commission `id` under its card, read-only, on a connection of
 * its own that stays open while the card shows it, with guidance and cancel. */
export default function InlineWork({ id }: { id: string }) {
  const watchInline = useApp((state) => state.watchInline)
  const watch = useApp((state) => state.inlineWatches[id])
  useEffect(() => watchInline(id), [watchInline, id])
  if (watch === undefined) return null
  return (
    <div className="flex min-w-0 flex-col gap-2" data-testid="inline-work">
      <WatchStatus watch={watch} />
      <WatchedSession watch={watch}>
        <WorkRows id={id} watch={watch} />
      </WatchedSession>
      {watch.view && <WatchSteering view={watch.view} />}
    </div>
  )
}
